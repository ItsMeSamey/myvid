//! Bounded application presentation state. Qt handles geometry, text,
//! translations, native preference I/O and painting only.
//!
//! C ABI safety: a non-null model pointer is a live handle from this
//! module's constructor, called exclusively by the owning Qt window
//! thread. Calls must not alias/reenter the same model or race destruction.
//! The corresponding drop consumes that handle exactly once. Returned
//! state views contain values only and may outlive the call.
use std::ffi::c_void;

const EFFECT_COUNT: usize = 5;
#[derive(Clone, Copy, PartialEq, Eq)]
struct TimeKey {
    value: u64,
    ms: bool,
    negative: bool,
}
#[repr(C)]
#[derive(Default, Debug)]
pub struct TimeView {
    pub left: f64,
    pub right: f64,
    pub dirty: u8,
    pub negative: u8,
    pub millis: u8,
    pub reserved: [u8; 5],
}
#[repr(C)]
#[derive(Default, Debug)]
pub struct CacheView {
    pub left: f64,
    pub right: f64,
    pub kind: u8,
    pub known: u8,
    pub reserved: [u8; 6],
}
#[repr(C)]
#[derive(Default)]
pub struct EffectBatch {
    pub values: [i32; EFFECT_COUNT],
    pub mask: u32,
}
#[repr(C)]
#[derive(Default, Debug)]
pub struct StatusView {
    pub kind: u8,
    pub can_restart: u8,
}

struct Presentation {
    sub_scale: f64,
    sub_pos: i32,
    sub_delay: i32,
    audio_delay: i32,
    applied_sub_pos: i32,
    remaining: bool,
    last_left: Option<TimeKey>,
    last_right: Option<TimeKey>,
    effects: EffectBatch,
}
impl Default for Presentation {
    fn default() -> Self {
        Self {
            sub_scale: 0.85,
            sub_pos: 100,
            sub_delay: 0,
            audio_delay: 0,
            applied_sub_pos: -1,
            remaining: false,
            last_left: None,
            last_right: None,
            effects: EffectBatch::default(),
        }
    }
}
fn positive(n: f64) -> f64 {
    if n.is_finite() {
        n.max(0.)
    } else {
        0.
    }
}
fn delay(n: i32) -> i32 {
    n.clamp(-3_600_000, 3_600_000)
}
fn key(n: f64, ms: bool, negative: bool) -> TimeKey {
    TimeKey {
        value: if ms {
            (positive(n) * 1000.).round() as u64
        } else {
            positive(n) as u64
        },
        ms,
        negative,
    }
}
impl Presentation {
    fn set_scale(&mut self, n: f64) -> f64 {
        if n.is_finite() {
            self.sub_scale = n.clamp(0.25, 4.);
        }
        self.sub_scale
    }
    fn set_position(&mut self, n: i32) -> i32 {
        self.sub_pos = n.clamp(0, 100);
        self.sub_pos
    }
    fn set_sub_delay(&mut self, n: i32) -> i32 {
        self.sub_delay = delay(n);
        self.sub_delay
    }
    fn set_audio_delay(&mut self, n: i32) -> i32 {
        self.audio_delay = delay(n);
        self.audio_delay
    }
    fn effective_position(&mut self, bar_visible: bool, bar_height: i32, host_height: i32) -> i32 {
        let cap = if bar_visible {
            (100 - (100. * f64::from(bar_height.max(0)) / f64::from(host_height.max(1))).ceil()
                as i32)
                .saturating_sub(2)
                .clamp(50, 100)
        } else {
            100
        };
        let pos = self.sub_pos.min(cap);
        if self.applied_sub_pos == pos {
            return -1;
        }
        self.applied_sub_pos = pos;
        pos
    }
    fn times(&mut self, at: f64, duration: f64, rate_tenths: i32) -> TimeView {
        let duration = positive(duration);
        let at = positive(at);
        let ms = duration > 0. && duration < 60.;
        let negative = self.remaining && duration > 0.;
        let rate = (f64::from(rate_tenths) / 10.).max(0.01);
        let right = if negative {
            (duration - at).max(0.) / rate
        } else {
            duration
        };
        let l = key(at, ms, false);
        let r = key(right, ms, negative);
        let dirty = u8::from(self.last_left != Some(l)) | u8::from(self.last_right != Some(r)) << 1;
        self.last_left = Some(l);
        self.last_right = Some(r);
        TimeView {
            left: at,
            right,
            dirty,
            negative: u8::from(negative),
            millis: u8::from(ms),
            reserved: [0; 5],
        }
    }
    fn effect_set(&mut self, i: u8, n: i32) -> bool {
        let i = usize::from(i);
        if i >= EFFECT_COUNT {
            return false;
        }
        let first = self.effects.mask == 0;
        self.effects.values[i] = n.clamp(-100, 100);
        self.effects.mask |= 1 << i;
        first
    }
    fn effect_value(&self, i: u8, backend: i32) -> i32 {
        let i = usize::from(i);
        if i < EFFECT_COUNT && self.effects.mask & (1 << i) != 0 {
            self.effects.values[i]
        } else {
            backend
        }
    }
}
// Cache enum: none=0, ram=1, unknown ram=2, adaptive=3, zip=4, direct=5,
// retry=6, restart-required=7, restoring=8.
fn cache(
    mode: u8,
    health: u8,
    restart: u8,
    http: bool,
    duration: f64,
    len: u64,
    start: u64,
    end: u64,
) -> CacheView {
    let known =
        mode == 1 && duration.is_finite() && duration > 0. && len > 0 && start < end && end <= len;
    let kind = if restart == 1 {
        8
    } else if health == 2 {
        7
    } else if health == 1 {
        6
    } else {
        match mode {
            1 => {
                if known {
                    1
                } else {
                    2
                }
            }
            2 => 3,
            3 => 4,
            4 if http => 5,
            _ => 0,
        }
    };
    CacheView {
        left: if known {
            duration * (start as f64 / len as f64)
        } else {
            0.
        },
        right: if known {
            duration * (end as f64 / len as f64)
        } else {
            0.
        },
        kind,
        known: u8::from(known),
        reserved: [0; 6],
    }
}
// Status enum: empty=0, restoring=1, restart=2, retry=3, backend message=4,
// ZIP CRC=5, preview=6, seeking=7, color warning=8.
fn status(health: u8, restart: u8, facts: u8) -> StatusView {
    let can_restart = restart == 2 || (restart != 1 && health == 2);
    let kind = if restart == 1 {
        1
    } else if can_restart {
        2
    } else if health == 1 {
        3
    } else if facts & 1 != 0 {
        4
    } else if facts & 2 != 0 {
        5
    } else if facts & 4 != 0 {
        6
    } else if facts & 8 != 0 {
        7
    } else if facts & 16 != 0 {
        8
    } else {
        0
    };
    StatusView {
        kind,
        can_restart: u8::from(can_restart),
    }
}
unsafe fn state<'a>(p: *mut c_void) -> Option<&'a mut Presentation> {
    unsafe { p.cast::<Presentation>().as_mut() }
}
#[no_mangle]
pub extern "C" fn my_ui_presentation_new() -> *mut c_void {
    Box::into_raw(Box::new(Presentation::default())).cast()
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_presentation_drop(p: *mut c_void) {
    if !p.is_null() {
        unsafe {
            drop(Box::from_raw(p.cast::<Presentation>()));
        }
    }
}
#[repr(C)]
pub struct PrefsView {
    scale: f64,
    position: i32,
    sub_delay: i32,
    audio_delay: i32,
    remaining: u8,
    reserved: [u8; 3],
}
impl Default for PrefsView {
    fn default() -> Self {
        Self {
            scale: 0.85,
            position: 100,
            sub_delay: 0,
            audio_delay: 0,
            remaining: 0,
            reserved: [0; 3],
        }
    }
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_presentation_prefs(
    p: *mut c_void,
    event: u8,
    integer: i32,
    real: f64,
) -> PrefsView {
    let Some(s) = (unsafe { state(p) }) else {
        return PrefsView::default();
    };
    match event {
        1 => {
            s.set_scale(real);
        }
        2 => {
            s.set_position(integer);
        }
        3 => {
            s.set_sub_delay(integer);
        }
        4 => {
            s.set_audio_delay(integer);
        }
        5 => s.remaining = integer != 0,
        _ => {}
    }
    PrefsView {
        scale: s.sub_scale,
        position: s.sub_pos,
        sub_delay: s.sub_delay,
        audio_delay: s.audio_delay,
        remaining: u8::from(s.remaining),
        reserved: [0; 3],
    }
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_presentation_effective_pos(
    p: *mut c_void,
    visible: u8,
    bar: i32,
    host: i32,
) -> i32 {
    unsafe { state(p) }.map_or(-1, |s| s.effective_position(visible != 0, bar, host))
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_presentation_reset_pos(p: *mut c_void) {
    if let Some(s) = unsafe { state(p) } {
        s.applied_sub_pos = -1;
    }
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_presentation_times(
    p: *mut c_void,
    at: f64,
    duration: f64,
    speed: i32,
) -> TimeView {
    unsafe { state(p) }.map_or_else(TimeView::default, |s| s.times(at, duration, speed))
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_presentation_effect_set(p: *mut c_void, i: u8, n: i32) -> u8 {
    u8::from(unsafe { state(p) }.is_some_and(|s| s.effect_set(i, n)))
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_presentation_effect_value(p: *mut c_void, i: u8, n: i32) -> i32 {
    unsafe { state(p) }.map_or(n, |s| s.effect_value(i, n))
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_presentation_effect_drain(p: *mut c_void) -> EffectBatch {
    unsafe { state(p) }.map_or_else(EffectBatch::default, |s| std::mem::take(&mut s.effects))
}
#[no_mangle]
pub extern "C" fn my_ui_presentation_cache(
    mode: u8,
    health: u8,
    restart: u8,
    http: u8,
    duration: f64,
    len: u64,
    start: u64,
    end: u64,
) -> CacheView {
    cache(mode, health, restart, http != 0, duration, len, start, end)
}
#[no_mangle]
pub extern "C" fn my_ui_presentation_status(health: u8, restart: u8, facts: u8) -> StatusView {
    status(health, restart, facts)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ffi_prefs_event_returns_one_snapshot() {
        unsafe {
            let p = my_ui_presentation_new();
            assert_eq!(my_ui_presentation_prefs(p, 1, 0, 9.).scale, 4.);
            assert_eq!(my_ui_presentation_prefs(p, 2, -20, 0.).position, 0);
            assert_eq!(
                my_ui_presentation_prefs(p, 3, i32::MAX, 0.).sub_delay,
                3_600_000
            );
            assert_eq!(my_ui_presentation_prefs(p, 4, -5, 0.).audio_delay, -5);
            assert_eq!(my_ui_presentation_prefs(p, 5, 1, 0.).remaining, 1);
            let view = my_ui_presentation_prefs(p, 0, 0, 0.);
            assert_eq!(
                (
                    view.scale,
                    view.position,
                    view.sub_delay,
                    view.audio_delay,
                    view.remaining
                ),
                (4., 0, 3_600_000, -5, 1)
            );
            my_ui_presentation_drop(p);
            let fallback = my_ui_presentation_prefs(std::ptr::null_mut(), 5, 1, 0.);
            assert_eq!(
                (fallback.scale, fallback.position, fallback.remaining),
                (0.85, 100, 0)
            );
        }
    }
    #[test]
    fn limits_and_effective_position() {
        let mut s = Presentation::default();
        assert_eq!(s.set_scale(f64::NAN), 0.85);
        assert_eq!(s.set_scale(5.), 4.);
        assert_eq!(s.set_scale(0.), 0.25);
        assert_eq!(s.set_sub_delay(i32::MIN), -3_600_000);
        assert_eq!(s.set_audio_delay(i32::MAX), 3_600_000);
        assert_eq!(s.set_position(-1), 0);
        assert_eq!(s.set_position(101), 100);
        assert_eq!(s.effective_position(true, 100, 500), 78);
        assert_eq!(s.effective_position(true, 100, 500), -1);
        assert_eq!(s.effective_position(true, i32::MAX, 0), 50);
        assert_eq!(s.effective_position(false, 100, 500), 100);
    }
    #[test]
    fn time_projection_has_dirty_bits() {
        let mut s = Presentation::default();
        let t = s.times(2.0004, 10., 20);
        assert_eq!(t.dirty, 3);
        assert_eq!(t.millis, 1);
        assert_eq!(s.times(2.00049, 10., 20).dirty, 0);
        assert_eq!(s.times(2.0006, 10., 20).dirty, 1);
        s.remaining = true;
        let t = s.times(2., 10., 20);
        assert_eq!(t.right, 4.);
        assert_eq!(t.negative, 1);
        assert_eq!(t.dirty, 3);
        let t = s.times(f64::NAN, f64::INFINITY, 0);
        assert_eq!(t.left, 0.);
        assert_eq!(t.right, 0.);
    }
    #[test]
    fn bounded_effect_batch() {
        let mut s = Presentation::default();
        assert!(s.effect_set(0, 10));
        assert!(!s.effect_set(0, 20));
        assert!(!s.effect_set(4, 200));
        assert!(!s.effect_set(8, 10));
        assert_eq!(s.effect_value(0, 1), 20);
        assert_eq!(s.effect_value(1, 2), 2);
        let b = std::mem::take(&mut s.effects);
        assert_eq!(b.mask, 17);
        assert_eq!(b.values[4], 100);
        assert!(s.effect_set(1, -101));
    }
    #[test]
    fn cache_and_status_priority() {
        let c = cache(1, 0, 0, true, 100., 200, 20, 100);
        assert_eq!((c.left, c.right, c.kind, c.known), (10., 50., 1, 1));
        assert_eq!(cache(1, 0, 0, true, 100., 200, 100, 300).kind, 2);
        assert_eq!(cache(1, 2, 1, true, 100., 200, 20, 100).kind, 8);
        assert_eq!(cache(1, 2, 0, true, 100., 200, 20, 100).kind, 7);
        assert_eq!(cache(0, 1, 0, false, 0., 0, 0, 0).kind, 6);
        for health in 0..3 {
            for restart in 0..3 {
                for facts in 0..32 {
                    let s = status(health, restart, facts);
                    let restartable = restart == 2 || (health == 2 && restart != 1);
                    assert_eq!(s.can_restart, u8::from(restartable));
                    assert_eq!(
                        s.kind,
                        if restart == 1 {
                            1
                        } else if restartable {
                            2
                        } else if health == 1 {
                            3
                        } else if facts > 0 {
                            4 + facts.trailing_zeros() as u8
                        } else {
                            0
                        }
                    );
                }
            }
        }
    }
}
