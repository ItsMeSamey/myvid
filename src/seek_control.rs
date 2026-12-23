use std::time::{Duration, Instant};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Mutex, OnceLock,
};

#[derive(Clone, Copy)]
pub enum Target {
    Seconds(f64),
    Fraction(f64),
}
impl Target {
    fn projected(self, duration: f64) -> Option<f64> {
        let at = match self {
            Self::Seconds(v) => v,
            Self::Fraction(v) if duration > 0.0 => v * duration,
            Self::Fraction(_) => return None,
        };
        if !at.is_finite() {
            return None;
        }
        Some(if duration.is_finite() && duration > 0.0 {
            at.clamp(0.0, duration)
        } else {
            at.max(0.0)
        })
    }
}
#[derive(Clone, Copy)]
pub struct Request {
    pub ticket: u64,
    pub source: u64,
    pub target: Target,
    pub preview: bool,
}
impl Request {
    pub fn at(self, duration: f64) -> Option<f64> {
        self.target.projected(duration)
    }
}
#[derive(Clone, Copy)]
enum Outcome {
    Working,
    Presented(Option<f64>, u64),
    Preview(f64, u64),
    Failed,
}
struct Latest {
    request: Request,
    outcome: Outcome,
}
#[derive(Default)]
struct State {
    latest: Option<Latest>,
    wake: bool,
    pause_serial: u64,
}
#[derive(Default)]
pub struct SeekControl {
    state: Mutex<State>,
    submitted: AtomicU64,
    source: AtomicU64,
    admitted: AtomicU64,
    io_enabled: AtomicBool,
    pause_pending: AtomicU64,
    pause_desired: AtomicBool,
    pause_deadline_ns: AtomicU64,
    pause_origin: OnceLock<Instant>,
    pause_read: AtomicBool,
    pause_fired: AtomicBool,
}
impl SeekControl {
    /// The channel contains only a wake, never a per-gesture buffer. Relative
    /// keyboard steps compose on the latest outstanding target.
    pub fn offer(
        &self,
        source: u64,
        amount: f64,
        mode: &str,
        position: f64,
        duration: f64,
        invalidate: impl FnOnce(),
    ) -> Option<(Request, bool)> {
        if source == 0 || !amount.is_finite() {
            return None;
        }
        let mut state = self.state.lock().ok()?;
        let base = state
            .latest
            .as_ref()
            .filter(|latest| {
                latest.request.source == source && matches!(latest.outcome, Outcome::Working)
            })
            .and_then(|latest| latest.request.at(duration))
            .unwrap_or(position);
        let target = if mode.starts_with("absolute-percent") {
            if duration > 0.0 {
                Target::Seconds(duration * (amount / 100.0).clamp(0.0, 1.0))
            } else {
                Target::Fraction((amount / 100.0).clamp(0.0, 1.0))
            }
        } else {
            let at = if mode.starts_with("absolute") {
                amount
            } else {
                base + amount
            };
            Target::Seconds(Target::Seconds(at).projected(duration)?)
        };
        let ticket = self.submitted.load(Ordering::Relaxed).checked_add(1)?;
        let request = Request {
            ticket,
            source,
            target,
            preview: matches!(mode, "absolute+preview" | "absolute-percent+preview"),
        };
        let signal = !state.wake;
        state.wake = true;
        state.latest = Some(Latest {
            request,
            outcome: Outcome::Working,
        });
        self.source.store(source, Ordering::Relaxed);
        invalidate();
        self.submitted.store(ticket, Ordering::Release);
        Some((request, signal))
    }
    pub fn take(&self, source: u64) -> Option<Request> {
        let mut state = self.state.lock().ok()?;
        state.wake = false;
        let request = state
            .latest
            .as_ref()
            .filter(|s| s.request.source == source && matches!(s.outcome, Outcome::Working))?
            .request;
        if request.ticket == self.admitted.load(Ordering::Relaxed) {
            return None;
        }
        self.admitted.store(request.ticket, Ordering::Release);
        Some(request)
    }
    /// Playlist rows have independent timelines even while sharing one
    /// transport/source generation. A click supersedes old-row seek work.
    pub fn cancel_row(&self, source: u64) {
        if let Ok(mut state) = self.state.lock() {
            if state.latest.as_ref().is_some_and(|s|s.request.source==source) {
                state.latest=None;state.wake=false;
                self.source.store(0,Ordering::Release);
                self.admitted.store(self.submitted.load(Ordering::Relaxed),Ordering::Release);
            }
        }
    }
    pub fn take_row_restore(&self, request: Request) -> bool {
        let Ok(mut state)=self.state.lock() else{return false;};
        if !state.latest.as_ref().is_some_and(|s|s.request.source==request.source&&s.request.ticket==request.ticket&&matches!(s.outcome,Outcome::Working)){return false;}
        state.wake=false;self.admitted.store(request.ticket,Ordering::Release);true
    }
    pub fn waiting(&self, source: u64) -> bool {
        let latest = self.submitted.load(Ordering::Acquire);
        self.source.load(Ordering::Acquire) == source
            && latest != self.admitted.load(Ordering::Acquire)
    }
    pub fn newer_than(&self, request: Request) -> bool {
        self.submitted.load(Ordering::Acquire) != request.ticket
            || self.source.load(Ordering::Acquire) != request.source
    }
    pub fn interrupted(&self, source: u64) -> bool {
        self.io_enabled.load(Ordering::Acquire) && self.waiting(source)
    }
    pub fn enable_io(&self) -> Io<'_> {
        self.io_enabled.store(true, Ordering::Release);
        Io(&self.io_enabled)
    }
    pub fn signal_pause(&self, desired: bool, send: impl FnOnce(u64) -> bool) -> bool {
        let Ok(mut state) = self.state.lock() else { return false };
        let Some(ticket) = state.pause_serial.checked_add(1) else { return false };
        state.pause_serial = ticket;
        let now = self.pause_origin.get_or_init(Instant::now).elapsed();
        self.pause_deadline_ns.store(
            (now + Duration::from_millis(24)).as_nanos().min(u64::MAX as u128) as u64,
            Ordering::Relaxed,
        );
        self.pause_desired.store(desired, Ordering::Relaxed);
        self.pause_pending.store(ticket, Ordering::Release);
        if send(ticket) {
            return true;
        }
        self.ack_pause(ticket);
        false
    }

    pub fn is_latest_pause(&self, ticket: u64) -> bool {
        ticket != 0 && self.pause_pending.load(Ordering::Acquire) == ticket
    }

    pub fn ack_pause(&self, ticket: u64) -> bool {
        self.pause_pending.compare_exchange(ticket, 0, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }

    pub fn pause_intent(&self) -> Option<bool> {
        self.pause_waiting().then(|| self.pause_desired.load(Ordering::Relaxed))
    }

    pub fn pause_waiting(&self) -> bool {
        self.pause_pending.load(Ordering::Acquire) != 0
    }

    pub fn begin_pause_read(&self) -> PauseRead<'_> {
        self.pause_fired.store(false, Ordering::Release);
        self.pause_read.store(true, Ordering::Release);
        PauseRead(self)
    }

    pub fn interrupt_pause_read(&self) -> bool {
        if self.pause_read.load(Ordering::Acquire)
            && self.pause_intent() == Some(true)
            && self.pause_origin.get().is_some_and(|start| {
                start.elapsed().as_nanos() >= u128::from(self.pause_deadline_ns.load(Ordering::Relaxed))
            })
        {
            self.pause_fired.store(true, Ordering::Release);
            true
        } else {
            false
        }
    }

    pub fn settle(&self, request: Request, actual: Result<(Option<f64>, u64), ()>) {
        if let Ok(mut state) = self.state.lock() {
            if let Some(latest) = state.latest.as_mut().filter(|s| {
                s.request.ticket == request.ticket && s.request.source == request.source
            }) {
                latest.outcome = match actual {
                    Ok((Some(pts), epoch)) if request.preview => Outcome::Preview(pts, epoch),
                    Ok(_) if request.preview => Outcome::Failed,
                    Ok((pts, epoch)) => Outcome::Presented(pts, epoch),
                    Err(()) => Outcome::Failed,
                };
            }
        }
    }
    pub fn project(&self, source: u64, props: &mut std::collections::HashMap<String, String>) {
        let Ok(state) = self.state.lock() else {
            return;
        };
        let Some(latest) = state.latest.as_ref().filter(|s| s.request.source == source) else {
            return;
        };
        props.insert("seek-ticket".into(), latest.request.ticket.to_string());
        let duration = props
            .get("duration")
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(0.0);
        if let Some(at) = latest.request.at(duration) {
            props.insert("seek-target".into(), at.to_string());
        }
        let (pending, outcome) = match latest.outcome {
            Outcome::Working => ("yes", "working"),
            Outcome::Presented(pts, epoch) => {
                props.insert("seek-frame-epoch".into(), epoch.to_string());
                if let Some(pts) = pts {
                    props.insert("seek-frame-pts".into(), pts.to_string());
                }
                ("no", "presented")
            }
            Outcome::Preview(pts, epoch) => {
                props.insert("seek-frame-epoch".into(), epoch.to_string());
                props.insert("seek-frame-pts".into(), pts.to_string());
                ("no", "preview")
            }
            Outcome::Failed => ("no", "failed"),
        };
        props.insert("seek-pending".into(), pending.into());
        props.insert("seek-outcome".into(), outcome.into());
    }
}
pub struct Io<'a>(&'a AtomicBool);
impl Drop for Io<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub struct PauseRead<'a>(&'a SeekControl);
impl PauseRead<'_> {
    pub fn fired(&self) -> bool {
        self.0.pause_fired.load(Ordering::Acquire)
    }
}
impl Drop for PauseRead<'_> {
    fn drop(&mut self) {
        self.0.pause_read.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod row_restore_tests {
    use super::*;
    #[test]
    fn cancelling_previous_row_invalidates_admitted_and_preserves_newer_seek(){
        let control=SeekControl::default();let (old,_)=control.offer(7,1.0,"absolute+exact",0.0,10.0,||{}).unwrap();assert!(control.take_row_restore(old));
        control.cancel_row(7);assert!(control.newer_than(old));assert!(!control.waiting(7));assert!(control.take(7).is_none());
        let (resume,_)=control.offer(7,4.0,"absolute+exact",0.0,10.0,||{}).unwrap();let (new,_)=control.offer(7,8.0,"absolute+exact",0.0,10.0,||{}).unwrap();
        assert!(!control.take_row_restore(resume));assert_eq!(control.take(7).unwrap().ticket,new.ticket);
    }
}
