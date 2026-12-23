//! Application presentation policy. Qt adapters own widgets, timers and paint;
//! this module owns time-dependent state and is independent of Qt.
//! FFI safety: each model handle is exclusively owned by one GUI thread;
//! all calls must use the allocation returned by the matching constructor,
//! with no simultaneous borrows, and no calls after its destructor.
use std::ffi::c_void;

const FINE_RANGE: f64 = 1_000_000_000.;
const HORIZON_NS: u64 = 250_000_000;

#[derive(Debug)]
struct Timeline {
    duration: f64,
    frame_rate: f64,
    time_base: f64,
    anchor: f64,
    rate: f64,
    sample_ns: Option<u64>,
}
impl Default for Timeline {
    fn default() -> Self {
        Self {
            duration: 0.,
            frame_rate: 0.,
            time_base: 0.,
            anchor: 0.,
            rate: 1.,
            sample_ns: None,
        }
    }
}
impl Timeline {
    fn bounded(&self, seconds: f64) -> f64 {
        if seconds.is_finite() {
            seconds.clamp(0., self.duration)
        } else {
            0.
        }
    }
    fn set_duration(&mut self, seconds: f64) -> bool {
        let n = if seconds.is_finite() {
            seconds.max(0.)
        } else {
            0.
        };
        if self.duration == n {
            return false;
        }
        self.duration = n;
        self.anchor = self.bounded(self.anchor);
        if n == 0. {
            self.sample_ns = None;
        }
        true
    }
    fn set_frame_rate(&mut self, fps: f64, base: f64) -> i32 {
        self.frame_rate = if fps.is_finite() && fps > 0. && fps <= 1000. {
            fps
        } else {
            0.
        };
        self.time_base = if base.is_finite() && base > 0. {
            base
        } else {
            0.
        };
        let step = if self.frame_rate > 0. && self.duration > 0. {
            FINE_RANGE / (self.duration * self.frame_rate)
        } else {
            FINE_RANGE / self.duration.max(1.)
        };
        step.min(FINE_RANGE).round().clamp(1., FINE_RANGE) as i32
    }
    fn snap(&self, seconds: f64) -> f64 {
        if self.frame_rate <= 0. || self.duration <= 0. {
            return self.bounded(seconds);
        }
        let last = ((self.duration * self.frame_rate).ceil() - 1.).max(0.);
        self.bounded((self.bounded(seconds) * self.frame_rate).round().min(last) / self.frame_rate)
    }
    fn slider_for_seconds(&self, seconds: f64) -> i32 {
        if self.duration > 0. {
            (self.bounded(seconds) * FINE_RANGE / self.duration).round() as i32
        } else {
            0
        }
    }
    fn seconds_for_slider(&self, n: i32) -> f64 {
        self.snap(self.duration * f64::from(n.clamp(0, FINE_RANGE as i32)) / FINE_RANGE)
    }
    fn seek_seconds_for_slider(&self, n: i32) -> f64 {
        let s = self.seconds_for_slider(n);
        if self.frame_rate > 0. {
            (s - (0.25 / self.frame_rate).min(self.time_base + 0.000001)).max(0.)
        } else {
            s
        }
    }
    fn position(&self, now: u64) -> f64 {
        self.bounded(
            self.anchor
                + self.sample_ns.map_or(0., |t| {
                    self.rate * now.saturating_sub(t).min(HORIZON_NS) as f64 / 1e9
                }),
        )
    }
    fn set_sample(&mut self, seconds: f64, playing: bool, speed: f64, now: u64) -> bool {
        let seconds = self.bounded(seconds);
        let playing = playing && self.duration > 0. && speed.is_finite() && speed > 0.;
        if !playing {
            let changed = self.sample_ns.is_some() || self.anchor != seconds;
            self.anchor = seconds;
            self.sample_ns = None;
            return changed;
        }
        if self.sample_ns.is_some() && self.anchor == seconds && self.rate == speed {
            return false;
        }
        self.anchor = seconds;
        self.rate = speed;
        self.sample_ns = Some(now);
        true
    }
    fn interval(&self, now: u64, physical_width: f64, blocked: bool) -> i32 {
        if blocked
            || self.duration <= 0.
            || self
                .sample_ns
                .is_none_or(|t| now.saturating_sub(t) >= HORIZON_NS)
            || self.position(now) >= self.duration
        {
            return 0;
        }
        let pixels_per_ms = physical_width.max(0.) * self.rate / (1000. * self.duration);
        if pixels_per_ms * 250. < 0.25 {
            return 0;
        }
        (0.25 / pixels_per_ms).min(100.).ceil().clamp(16., 100.) as i32
    }
}
// Each handle is exclusive to the Qt GUI thread. No Rust callbacks, no locks.
// Borrowed handle is validated for null; caller owns lifetime.
unsafe fn timeline<'a>(p: *mut c_void) -> Option<&'a mut Timeline> {
    unsafe { p.cast::<Timeline>().as_mut() }
}
#[no_mangle]
pub extern "C" fn my_ui_timeline_new() -> *mut c_void {
    Box::into_raw(Box::new(Timeline::default())).cast()
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_timeline_drop(p: *mut c_void) {
    if !p.is_null() {
        unsafe { drop(Box::from_raw(p.cast::<Timeline>())) }
    }
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_timeline_duration(p: *mut c_void, n: f64) -> u8 {
    (unsafe { timeline(p) }).is_some_and(|t| t.set_duration(n)) as u8
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_timeline_rate(p: *mut c_void, fps: f64, base: f64) -> i32 {
    (unsafe { timeline(p) }).map_or(1, |t| t.set_frame_rate(fps, base))
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_timeline_slider(p: *mut c_void, n: f64, pointer: u8) -> i32 {
    (unsafe { timeline(p) }).map_or(0, |t| {
        let seconds = if pointer != 0 && n.is_finite() {
            t.snap(t.duration * n.clamp(0., 1.))
        } else {
            n
        };
        t.slider_for_seconds(seconds)
    })
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_timeline_seconds(p: *mut c_void, n: i32, seek: u8) -> f64 {
    (unsafe { timeline(p) }).map_or(0., |t| {
        if seek != 0 {
            t.seek_seconds_for_slider(n)
        } else {
            t.seconds_for_slider(n)
        }
    })
}
#[repr(C)]
#[derive(Default)]
pub struct TimelineSample {
    tick: i32,
    changed: u8,
    running: u8,
    reserved: [u8; 2],
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_timeline_sample(
    p: *mut c_void,
    n: f64,
    playing: u8,
    speed: f64,
    now: u64,
) -> TimelineSample {
    (unsafe { timeline(p) }).map_or_else(TimelineSample::default, |t| {
        let changed = t.set_sample(n, playing != 0, speed, now);
        TimelineSample {
            tick: t.slider_for_seconds(t.anchor),
            changed: changed as u8,
            running: t.sample_ns.is_some() as u8,
            reserved: [0; 2],
        }
    })
}
#[repr(C)]
#[derive(Default)]
pub struct TimelineView {
    duration: f64,
    position: f64,
    interval: i32,
    reserved: i32,
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_timeline_view(
    p: *mut c_void,
    now: u64,
    width: f64,
    blocked: u8,
) -> TimelineView {
    (unsafe { timeline(p) }).map_or_else(TimelineView::default, |t| TimelineView {
        duration: t.duration,
        position: t.position(now),
        interval: t.interval(now, width, blocked != 0),
        reserved: 0,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn timeline_preserves_frame_boundary_and_vfr() {
        let mut t = Timeline::default();
        t.set_duration(10.);
        t.set_frame_rate(24., 0.001);
        let s = t.slider_for_seconds(5.25);
        assert_eq!(t.seconds_for_slider(s), 5.25);
        assert!((t.seek_seconds_for_slider(s) - 5.248999).abs() < 1e-9);
        assert_eq!(t.seconds_for_slider(FINE_RANGE as i32), 239. / 24.);
        t.set_frame_rate(0., 0.);
        assert_eq!(t.seconds_for_slider(FINE_RANGE as i32), 10.);
    }
    #[test]
    fn timeline_does_not_extrapolate_stale_or_paint_idle() {
        let mut t = Timeline::default();
        t.set_duration(10.);
        assert!(t.set_sample(2., true, 2., 0));
        assert_eq!(t.position(500_000_000), 2.5);
        assert_eq!(t.interval(500_000_000, 1000., false), 0);
        assert_eq!(t.interval(10_000_000, 1000., true), 0);
        assert_eq!(t.interval(10_000_000, 1000., false), 16);
        assert!(!t.set_sample(2., true, 2., 100_000_000));
        assert_eq!(t.position(100_000_000), 2.2);
        assert!(t.set_sample(2.25, false, 1., 100_000_000));
        assert_eq!(t.interval(100_000_000, 1000., false), 0);
        assert_eq!(t.position(500_000_000), 2.25);
    }
}

/// A seek is a request for an exact presented frame. Scrub previews are
/// separate: they must not clear or restore a request from a different source.
#[derive(Default)]
struct SeekUi {
    serial: u64,
    requested: Option<(u64, f64, u64)>, // ticket, requested position, monotonic ns
    scrub: Option<Scrub>,
    last_ms: f64,
    explicit_stop: bool,
    last_outcome: u8, // 0=none,1=backend,2=superseded,3=unobserved swap
}
struct Scrub {
    serial: u64,
    origin: f64,
    position: i32,
    last_position: Option<i32>,
    ticket: u64,
    offered_ns: Option<u64>,
}
impl SeekUi {
    fn begin(&mut self, serial: u64, origin: f64) -> bool {
        if serial == 0 {
            return false;
        }
        self.scrub = Some(Scrub {
            serial,
            origin,
            position: 0,
            last_position: None,
            ticket: 0,
            offered_ns: None,
        });
        true
    }
    fn cancel(&mut self, restore: bool) -> Option<f64> {
        let scrub = self.scrub.take()?;
        (restore && scrub.ticket != 0 && scrub.serial == self.serial).then_some(scrub.origin)
    }
    fn new_source(&mut self, serial: u64) {
        self.serial = serial;
        self.scrub = None;
        self.requested = None;
        self.last_ms = 0.;
        self.last_outcome = 0;
    }
    fn preview(&mut self, position: i32, now: u64, remote: bool, warm: bool) -> i32 {
        let Some(s) = self.scrub.as_mut() else {
            return -1;
        };
        s.position = position;
        if remote && !warm {
            return 140;
        }
        let Some(t) = s.offered_ns else { return 0 };
        let elapsed = now.saturating_sub(t) / 1_000_000;
        if elapsed >= 33 {
            0
        } else {
            (34 - elapsed) as i32
        }
    }
    fn offered(&mut self, ticket: u64, now: u64) {
        if let Some(s) = self.scrub.as_mut() {
            if ticket != 0 {
                s.ticket = ticket;
                s.last_position = Some(s.position);
                s.offered_ns = Some(now);
                self.requested = None;
            }
        }
    }
    fn target(
        &self,
        amount: f64,
        relative: bool,
        percent: bool,
        duration: f64,
        current: f64,
    ) -> Option<f64> {
        if !amount.is_finite() || percent && duration <= 0. {
            return None;
        }
        let mut target = if relative {
            amount + self.requested.map_or(current, |x| x.1)
        } else if percent {
            amount * duration / 100.
        } else {
            amount
        };
        if duration > 0. {
            target = target.min(duration)
        }
        Some(target.max(0.))
    }
    fn settle(
        &mut self,
        ticket: u64,
        pending: bool,
        needs_swap: bool,
        swap_matches: bool,
        now: u64,
    ) -> u8 {
        let Some((requested, _, started)) = self.requested else {
            return 0;
        };
        let backend_settled = ticket == requested && !pending;
        let settled = backend_settled && (!needs_swap || swap_matches);
        let outcome = if settled {
            1
        } else if ticket > requested {
            2
        } else if backend_settled && now.saturating_sub(started) >= 2_200_000_000 {
            3
        } else {
            0
        };
        if outcome != 0 {
            self.last_ms = now.saturating_sub(started) as f64 / 1e6;
            self.last_outcome = outcome;
            self.requested = None;
        }
        outcome
    }
}
#[cfg(test)]
mod seek_tests {
    use super::*;
    #[test]
    fn pending_network_seek_never_released_by_unobserved_swap_timeout() {
        let mut s = SeekUi::default();
        s.requested = Some((1, 12., 0));
        assert_eq!(s.settle(1, true, true, false, 3_000_000_000), 0);
        assert_eq!(s.settle(1, false, true, false, 3_000_000_001), 3);
        assert!(s.requested.is_none());
    }
    #[test]
    fn exact_targets_compose_and_scrubs_respect_source() {
        let mut s = SeekUi::default();
        s.new_source(1);
        s.requested = Some((1, 12., 0));
        assert_eq!(s.target(5., true, false, 60., 1.), Some(17.));
        assert!(s.begin(1, 2.));
        assert_eq!(s.preview(123, 0, true, false), 140);
        assert_eq!(s.preview(123, 0, true, true), 0);
        s.offered(3, 0);
        assert!(s.requested.is_none());
        assert_eq!(s.preview(124, 10_000_000, true, true), 24);
        assert_eq!(s.cancel(true), Some(2.));
        s.begin(1, 2.);
        s.offered(4, 0);
        s.new_source(2);
        assert_eq!(s.cancel(true), None);
    }
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct SeekUiView {
    pub serial: u64,
    pub requested_ticket: u64,
    pub requested_position: f64,
    pub scrub_ticket: u64,
    pub scrub_serial: u64,
    pub scrub_origin: f64,
    pub scrub_position: i32,
    pub can_offer: u8,
    pub scrubbing: u8,
    pub explicit_stop: u8,
    pub _reserved: u8,
    pub last_ms: f64,
}
impl SeekUi {
    fn view(&self) -> SeekUiView {
        let mut v = SeekUiView {
            serial: self.serial,
            last_ms: self.last_ms,
            explicit_stop: self.explicit_stop as u8,
            ..Default::default()
        };
        if let Some((ticket, position, _)) = self.requested {
            v.requested_ticket = ticket;
            v.requested_position = position;
        }
        if let Some(s) = &self.scrub {
            v.scrub_ticket = s.ticket;
            v.scrub_serial = s.serial;
            v.scrub_origin = s.origin;
            v.scrub_position = s.position;
            v.scrubbing = 1;
            v.can_offer = (s.serial == self.serial && s.last_position != Some(s.position)) as u8;
        }
        v
    }
}
unsafe fn seek_ui<'a>(p: *mut c_void) -> Option<&'a mut SeekUi> {
    unsafe { p.cast::<SeekUi>().as_mut() }
}
#[no_mangle]
pub extern "C" fn my_ui_seek_new() -> *mut c_void {
    Box::into_raw(Box::new(SeekUi::default())).cast()
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_seek_drop(p: *mut c_void) {
    if !p.is_null() {
        unsafe { drop(Box::from_raw(p.cast::<SeekUi>())) }
    }
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_seek_view(p: *mut c_void) -> SeekUiView {
    (unsafe { seek_ui(p) }).map_or_else(SeekUiView::default, |s| s.view())
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_seek_source(p: *mut c_void, serial: u64) {
    if let Some(s) = unsafe { seek_ui(p) } {
        s.new_source(serial)
    }
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_seek_begin(p: *mut c_void, serial: u64, origin: f64) -> u8 {
    (unsafe { seek_ui(p) }).is_some_and(|s| s.begin(serial, origin)) as u8
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_seek_cancel(p: *mut c_void, restore: u8) -> f64 {
    seek_ui(p)
        .and_then(|s| s.cancel(restore != 0))
        .unwrap_or(f64::NAN)
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_seek_preview(
    p: *mut c_void,
    position: i32,
    now: u64,
    remote: u8,
    warm: u8,
) -> i32 {
    (unsafe { seek_ui(p) }).map_or(-1, |s| s.preview(position, now, remote != 0, warm != 0))
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_seek_offered(p: *mut c_void, ticket: u64, now: u64) {
    if let Some(s) = unsafe { seek_ui(p) } {
        s.offered(ticket, now)
    }
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_seek_target(
    p: *mut c_void,
    amount: f64,
    mode: u8,
    duration: f64,
    current: f64,
) -> f64 {
    seek_ui(p)
        .and_then(|s| s.target(amount, mode == 1, mode == 2, duration, current))
        .unwrap_or(f64::NAN)
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_seek_requested(p: *mut c_void, ticket: u64, target: f64, now: u64) {
    if let Some(s) = unsafe { seek_ui(p) } {
        s.requested = (ticket != 0).then_some((ticket, target, now));
    }
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_seek_settle(
    p: *mut c_void,
    ticket: u64,
    pending: u8,
    needs_swap: u8,
    swap_matches: u8,
    now: u64,
) -> u8 {
    (unsafe { seek_ui(p) }).map_or(0, |s| {
        s.settle(
            ticket,
            pending != 0,
            needs_swap != 0,
            swap_matches != 0,
            now,
        )
    })
}

/// Stable Qt key values are translated into app actions here. Qt alone
/// resolves platform-standard sequences (Open/Paste/Quit) and focus facts.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct KeyAction {
    pub action: i32,
    pub amount: i32,
}
fn key_action(
    key: i32,
    mods: u8,
    repeat: bool,
    standard: u8,
    popup_focus: bool,
    popup_open: bool,
    fullscreen: bool,
) -> KeyAction {
    let mk = |action, amount| KeyAction { action, amount };
    let shift = mods & 1 != 0;
    let ctrl = mods & 2 != 0;
    let other = mods & 12 != 0;
    if popup_focus {
        return mk(if key == 0x01000000 { 1 } else { 0 }, 0);
    }
    // Explicit Ctrl+Shift+V is the edit/forward-only dialog. A normal
    // paste appends validated clipboard URLs without interrupting playback.
    if key == 0x56 && mods == 3 {
        return mk(if repeat { 99 } else { 2 }, 0);
    }
    if key == 0x56 && mods == 2 {
        return mk(if repeat { 99 } else { 20 }, 0);
    }
    match standard {
        1 => return mk(if repeat { 99 } else { 20 }, 0),
        2 => return mk(3, 0),
        3 => return mk(4, 0),
        _ => (),
    }
    if mods == 2 {
        if key == 0x4c {
            return mk(2, 0);
        }
        if key == 0x50 {
            return mk(5, 0);
        }
    }
    if ctrl || other {
        return mk(0, 0);
    }
    match key {
        0x01000014 => mk(6, if shift { 30 } else { 5 }),
        0x01000012 => mk(6, if shift { -30 } else { -5 }),
        0x01000013 | 0x01000072 | 0x30 => mk(7, 5),
        0x01000015 | 0x01000070 | 0x39 => mk(7, -5),
        0x5b => mk(8, -100),
        0x5d => mk(8, 100),
        0x53 | 0x2d => mk(9, -1),
        0x44 | 0x2b | 0x3d => mk(9, 1),
        0x4a => mk(10, 0),
        0x4b => mk(10, 1),
        0x4c => mk(10, 2),
        0x4d | 0x01000071 => mk(if repeat { 99 } else { 11 }, 0),
        0x20 | 0x50 | 0x01000086 => mk(if repeat { 99 } else { 12 }, 0),
        0x01000080 => mk(13, 0),
        0x01000085 => mk(13, 1),
        0x01000081 => mk(14, 0),
        0x01000083 | 0x3e => mk(15, 1),
        0x01000082 | 0x3c => mk(15, -1),
        0x01000010 => mk(16, 0),
        0x01000011 => mk(16, 100),
        0x01000003 => mk(17, 10),
        0x51 => mk(4, 0),
        0x46 | 0x0100003a => mk(if repeat { 99 } else { 18 }, 0),
        0x01000000 => mk(
            if popup_open {
                19
            } else if fullscreen {
                18
            } else {
                99
            },
            0,
        ),
        _ => mk(0, 0),
    }
}
#[no_mangle]
pub extern "C" fn my_ui_key(
    key: i32,
    mods: u8,
    repeat: u8,
    standard: u8,
    popup_focus: u8,
    popup_open: u8,
    fullscreen: u8,
) -> KeyAction {
    key_action(
        key,
        mods,
        repeat != 0,
        standard,
        popup_focus != 0,
        popup_open != 0,
        fullscreen != 0,
    )
}
#[cfg(test)]
mod key_tests {
    use super::*;
    #[test]
    fn shortcuts_respect_focus_modifiers_and_repeat() {
        let f = |key, mods, repeat, standard, focus| {
            key_action(key, mods, repeat, standard, focus, true, false)
        };
        assert_eq!(
            f(0x01000014, 1, false, 0, false),
            KeyAction {
                action: 6,
                amount: 30
            }
        );
        assert_eq!(f(0x20, 0, true, 0, false).action, 99);
        assert_eq!(f(0x4c, 2, false, 0, false).action, 2);
        assert_eq!(f(0x4c, 3, false, 0, false).action, 0);
        assert_eq!(f(0x56, 2, false, 1, false).action, 20);
        assert_eq!(f(0x56, 3, false, 1, false).action, 2);
        assert_eq!(f(0x56, 3, false, 0, false).action, 2);
        assert_eq!(f(0x56, 2, true, 1, false).action, 99);
        assert_eq!(f(0x56, 2, false, 1, true).action, 0);
        assert_eq!(f(0x56, 3, false, 1, true).action, 0);
        assert_eq!(f(0x51, 0, false, 1, true).action, 0);
        assert_eq!(f(0x01000000, 0, false, 0, true).action, 1);
        assert_eq!(f(0x01000000, 0, false, 0, false).action, 19);
    }
}

#[no_mangle]
pub unsafe extern "C" fn my_ui_seek_stop_state(p: *mut c_void, stop: u8) {
    if let Some(s) = unsafe { seek_ui(p) } {
        s.explicit_stop = stop != 0;
        if stop != 0 {
            s.requested = None
        }
    }
}
