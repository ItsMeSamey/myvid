use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Mutex,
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
}
#[derive(Default)]
pub struct SeekControl {
    state: Mutex<State>,
    submitted: AtomicU64,
    source: AtomicU64,
    admitted: AtomicU64,
    io_enabled: AtomicBool,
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
            preview: mode == "absolute-percent+preview",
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
    pub fn waiting(&self, source: u64) -> bool {
        let latest = self.submitted.load(Ordering::Acquire);
        self.source.load(Ordering::Relaxed) == source
            && latest != self.admitted.load(Ordering::Acquire)
    }
    pub fn newer_than(&self, request: Request) -> bool {
        self.submitted.load(Ordering::Acquire) != request.ticket
            || self.source.load(Ordering::Relaxed) != request.source
    }
    pub fn interrupted(&self, source: u64) -> bool {
        self.io_enabled.load(Ordering::Acquire) && self.waiting(source)
    }
    pub fn enable_io(&self) -> Io<'_> {
        self.io_enabled.store(true, Ordering::Release);
        Io(&self.io_enabled)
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
