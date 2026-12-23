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
    pub serial: u64,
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
    row: Option<(u64,u64)>,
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
        serial: u64,
        amount: f64,
        mode: &str,
        position: f64,
        duration: f64,
        invalidate: impl FnOnce(),
    ) -> Option<(Request, bool)> {
        if source == 0 || serial == 0 || !amount.is_finite() {
            return None;
        }
        let mut state = self.state.lock().ok()?;
        // The actor chooses the upcoming row before blocking in open.
        // A command derived from the old published row cannot supersede
        // the upcoming row's internal position restore or interrupt open.
        if state.row.is_some_and(|row| row != (source,serial)) { return None; }
        let base = state
            .latest
            .as_ref()
            .filter(|latest| {
                latest.request.source == source && latest.request.serial == serial && matches!(latest.outcome, Outcome::Working)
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
            serial,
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
    pub fn take(&self, source: u64, serial: u64) -> Option<Request> {
        let mut state = self.state.lock().ok()?;
        state.wake = false;
        let latest = state.latest.as_mut()
            .filter(|s| s.request.source == source && matches!(s.outcome, Outcome::Working))?;
        let request = latest.request;
        if request.serial != serial {
            // Defensive rejection, even if admission occurred before the
            // row scope was installed. Clear the wake rather than parking
            // forever on an unadmitted old-row request.
            latest.outcome=Outcome::Failed;
            self.admitted.store(request.ticket, Ordering::Release);
            return None;
        }
        if request.ticket == self.admitted.load(Ordering::Relaxed) { return None; }
        self.admitted.store(request.ticket, Ordering::Release);
        Some(request)
    }
    /// Playlist rows share a transport epoch but never a seek timeline.
    /// Install the next serial and cancel old work in one state lock,
    /// before the actor performs any blocking source open.
    pub fn begin_row(&self, source: u64, serial: u64) {
        if let Ok(mut state) = self.state.lock() {
            state.row=Some((source,serial));
            state.latest=None;state.wake=false;
            self.source.store(0,Ordering::Release);
            self.admitted.store(self.submitted.load(Ordering::Relaxed),Ordering::Release);
        }
    }
    pub fn take_row_restore(&self, request: Request) -> bool {
        let Ok(mut state)=self.state.lock() else{return false;};
        if !state.latest.as_ref().is_some_and(|s|s.request.source==request.source&&s.request.serial==request.serial&&s.request.ticket==request.ticket&&matches!(s.outcome,Outcome::Working)){return false;}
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
                s.request.ticket == request.ticket && s.request.source == request.source && s.request.serial == request.serial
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
    pub fn project(&self, source: u64, serial: u64, props: &mut std::collections::HashMap<String, String>) {
        let duration=props.get("duration").and_then(|s|s.parse::<f64>().ok()).unwrap_or(0.);
        self.project_fields(source,serial,duration,|key,value|{props.insert(key.into(),value.into());});
    }
    /// Preserve the diagnostic JSON projection and the GUI projection from a
    /// single seek state. The caller may copy these temporary values immediately.
    pub fn project_fields(&self,source:u64,serial:u64,duration:f64,mut emit:impl FnMut(&'static str,&str)){
        let Ok(state)=self.state.lock()else{return};
        let Some(latest)=state.latest.as_ref().filter(|s|s.request.source==source && s.request.serial==serial)else{return};
        // Numeric receipt fields are small and immediately copied by the
        // caller. Keep formatting off the heap even after a settled seek.
        let mut text=StackNumber::new();
        if let Some(v)=text.render(format_args!("{}",latest.request.ticket)){emit("seek-ticket",v);}
        if let Some(at)=latest.request.at(duration){
            if let Some(v)=text.render(format_args!("{at}")){emit("seek-target",v);}
        }
        let (pending,outcome)=match latest.outcome{
            Outcome::Working=>("yes","working"),
            Outcome::Presented(pts,epoch)=>{
                if let Some(v)=text.render(format_args!("{epoch}")){emit("seek-frame-epoch",v);}
                if let Some(pts)=pts{if let Some(v)=text.render(format_args!("{pts}")){emit("seek-frame-pts",v);}}
                ("no","presented")
            }
            Outcome::Preview(pts,epoch)=>{
                if let Some(v)=text.render(format_args!("{epoch}")){emit("seek-frame-epoch",v);}
                if let Some(v)=text.render(format_args!("{pts}")){emit("seek-frame-pts",v);}
                ("no","preview")
            }
            Outcome::Failed=>("no","failed"),
        };
        emit("seek-pending",pending);
        emit("seek-outcome",outcome);
    }

}
// f64 Display's full non-exponential decimal (including a subnormal
// and sign) fits in 384 bytes; u64 needs only 20. A checked writer
// still rejects overflow rather than returning a partial field.
struct StackNumber {bytes:[u8;384],len:usize}
impl StackNumber {
    fn new()->Self{Self{bytes:[0;384],len:0}}
    fn render(&mut self,args:std::fmt::Arguments<'_>)->Option<&str>{
        use std::fmt::Write;
        self.len=0;
        self.write_fmt(args).ok()?;
        std::str::from_utf8(&self.bytes[..self.len]).ok()
    }
}
impl std::fmt::Write for StackNumber {
    fn write_str(&mut self,s:&str)->std::fmt::Result{
        let end=self.len.checked_add(s.len()).ok_or(std::fmt::Error)?;
        self.bytes.get_mut(self.len..end).ok_or(std::fmt::Error)?.copy_from_slice(s.as_bytes());
        self.len=end;Ok(())
    }
}

#[cfg(test)]
#[test]
fn stack_receipt_format_matches_display_at_extremes(){
    let mut s=StackNumber::new();
    for n in [0.,-0.,1.,-1.,f64::MAX,f64::MIN,f64::MIN_POSITIVE,-f64::MIN_POSITIVE,
        f64::from_bits(1),-f64::from_bits(1),f64::INFINITY,f64::NEG_INFINITY,f64::NAN]{
        assert_eq!(s.render(format_args!("{n}")).unwrap(),n.to_string());
    }
    assert_eq!(s.render(format_args!("{}",u64::MAX)).unwrap(),u64::MAX.to_string());
    let oversized="x".repeat(385);
    assert!(s.render(format_args!("{oversized}")).is_none());
    assert_eq!(s.render(format_args!("{}",42)).unwrap(),"42");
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
        let control=SeekControl::default();let (old,_)=control.offer(7,1,1.0,"absolute+exact",0.0,10.0,||{}).unwrap();assert!(control.take_row_restore(old));
        control.begin_row(7,2);assert!(control.newer_than(old));assert!(!control.waiting(7));assert!(control.take(7,2).is_none());
        let (resume,_)=control.offer(7,2,4.0,"absolute+exact",0.0,10.0,||{}).unwrap();let (new,_)=control.offer(7,2,8.0,"absolute+exact",0.0,10.0,||{}).unwrap();
        assert!(!control.take_row_restore(resume));assert_eq!(control.take(7,2).unwrap().ticket,new.ticket);
    }
}
