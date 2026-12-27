//! Window interaction policy. The Qt adapter supplies widget geometry and
//! native timer events; one per-window model owns the application state.
//!
//! C ABI safety: a non-null model pointer is a live handle from this
//! module's constructor, called exclusively by the owning Qt window
//! thread. Calls must not alias/reenter the same model or race destruction.
//! The corresponding drop consumes that handle exactly once. Returned
//! state views contain values only and may outlive the call.
use std::ffi::c_void;

const INTENT_NS: u64 = 300_000_000;
const MIN_SPEED: i32 = 3;
const MAX_SPEED: i32 = 40;
const MIN_VOLUME: i32 = 0;
const MAX_VOLUME: i32 = 200;
const DIRTY_SPEED: u8 = 1;
const DIRTY_VOLUME: u8 = 2;
// Fixed point: 120 units/percentage point, 5/detent (120 angle units);
// pixel-only drivers keep a smooth 1% per 20 px. No floating rounding drift.
const WHEEL_SCALE: i64 = 120;
const WHEEL_FACTOR_ONE: i64 = 1_000_000;
const HIDE_MS: i32 = 1000;
const SHOW: u8 = 1;
const HIDE: u8 = 2;
const STOP: u8 = 3;
const ARM: u8 = 4;
const KEEP: u8 = 0;

#[derive(Default)]
struct Intent {
    value: i32,
    at: Option<u64>,
    unsampled: bool,
}
impl Intent {
    fn offer(&mut self, value: i32, now: u64) -> i32 {
        self.value = value;
        self.at = Some(now);
        self.unsampled = true;
        value
    }
    fn immediate(&self, backend: i32, now: u64) -> i32 {
        if self.unsampled {
            self.value(backend, now)
        } else {
            backend
        }
    }
    fn value(&self, backend: i32, now: u64) -> i32 {
        if self
            .at
            .is_some_and(|at| now.saturating_sub(at) <= INTENT_NS)
        {
            self.value
        } else {
            backend
        }
    }
}

struct Controls {
    hover: bool,
    alt_tap: bool,
    wheel_units: i64,
    wheel_factor: i64,
    wheel_fraction: i64,
    wheel_physical: Option<bool>,
    pause: Intent,
    mute: Intent,
    rate: i32,
    volume: i32,
    saved_rate: i32,
    saved_volume: i32,
    audio_only: bool,
    source_serial: u64,
    speed_retries: u8,
}
impl Default for Controls {
    fn default() -> Self {
        Self {
            hover: false,
            alt_tap: false,
            wheel_units: 0,
            wheel_factor: 120,
            wheel_fraction: 0,
            wheel_physical: None,
            pause: Intent::default(),
            mute: Intent::default(),
            rate: 10,
            volume: 100,
            saved_rate: 10,
            saved_volume: 100,
            audio_only: false,
            source_serial: 0,
            speed_retries: 0,
        }
    }
}
impl Controls {
    fn held(&self, interacting: bool) -> bool {
        self.hover || interacting
    }
    fn can_hide(&self, facts: u8) -> bool {
        // Renderer, video dimensions, selected video, loaded source,
        // non-idle, healthy cache, no restart. Audio-only remains visible.
        !self.audio_only && facts & 0x7f == 0x7f
    }
    fn visibility(&self, event: u8, can_hide: bool, hidden: bool, held: bool, timer: bool) -> u8 {
        match event {
            0 => {
                if !can_hide && hidden {
                    SHOW
                } else if !can_hide || hidden || held {
                    STOP
                } else if !timer {
                    ARM
                } else {
                    KEEP
                }
            }
            1 => {
                if can_hide && !hidden && !held {
                    ARM
                } else {
                    STOP
                }
            }
            2 => {
                if !can_hide && hidden {
                    SHOW
                } else if !can_hide || hidden || held {
                    STOP
                } else {
                    HIDE
                }
            }
            _ => KEEP,
        }
    }
    fn hover(&mut self, hovered: bool) -> bool {
        let changed = self.hover != hovered;
        self.hover = hovered;
        changed
    }
    fn pointer_reveals(
        known: bool,
        over_bar: bool,
        lower: bool,
        moved: bool,
        movement: bool,
        activation: bool,
    ) -> bool {
        known && !over_bar && lower && ((movement && moved) || activation)
    }
    fn reset_wheel(&mut self) {
        self.wheel_units = 0;
        self.wheel_fraction = 0;
        self.wheel_physical = None;
    }
    fn wheel_from(&mut self, angle_y: i32, pixel_y: i32, angle_null: bool, factor: i32, physical: bool) -> i32 {
        // A horizontal packet is not a new vertical input stream. Within one
        // smooth gesture angle and pixel packets may legitimately alternate.
        if angle_y != 0 || (angle_null && pixel_y != 0) {
            if self.wheel_physical != Some(physical) {
                self.reset_wheel();
                self.wheel_physical = Some(physical);
            }
        }
        self.wheel(angle_y, pixel_y, angle_null, factor)
    }
    fn wheel(&mut self, angle_y: i32, pixel_y: i32, angle_null: bool, factor: i32) -> i32 {
        // Prefer actual vertical angle events to pixel estimates. A
        // horizontal-only angle event must not consume a vertical wheel
        // fallback; angle_null describes the whole native angle vector.
        let units = if angle_y != 0 {
            // Some compositors scale physical v120 before sending it to
            // clients. The Qt adapter identifies the current source; divide
            // only that angle stream, preserving its sub-unit remainder.
            let factor = if (8_333..=20_000_000).contains(&factor) {
                i64::from(factor)
            } else {
                WHEEL_FACTOR_ONE
            };
            // MyWM rounds each native full-detent v120 to an integer.
            // Normalize against that same wire scalar, not the underlying
            // floating factor (e.g. 1.337 * 120 is sent as 160).
            let wire = ((factor * 120 + WHEEL_FACTOR_ONE / 2) / WHEEL_FACTOR_ONE).max(1);
            if wire != self.wheel_factor {
                self.wheel_factor = wire;
                self.wheel_fraction = 0;
            }
            let numerator = i64::from(angle_y) * 5 * 120 + self.wheel_fraction;
            self.wheel_fraction = numerator % wire;
            numerator / wire
        } else if angle_null {
            i64::from(pixel_y) * 6
        } else {
            0
        };
        if units == 0 {
            if (self.volume == MAX_VOLUME && angle_y > 0) || (self.volume == MIN_VOLUME && angle_y < 0) {
                self.wheel_fraction = 0;
            }
            return 0;
        }
        let total = self.wheel_units + units;
        let whole = total / WHEEL_SCALE;
        let delta = whole.clamp(
            i64::from(MIN_VOLUME - self.volume),
            i64::from(MAX_VOLUME - self.volume),
        ) as i32;
        self.wheel_units = total % WHEEL_SCALE;
        // Discard unapplied outward motion at either endpoint: reversing
        // direction must immediately respond, not repay hidden overscroll.
        let next = self.volume + delta;
        if (next == MAX_VOLUME && total > 0) || (next == MIN_VOLUME && total < 0) {
            self.wheel_units = 0;
            self.wheel_fraction = 0;
        }
        delta
    }
    fn alt(&mut self, alt: bool, press: bool, repeat: bool) -> u8 {
        if alt && !repeat {
            if press {
                self.alt_tap = true;
                1
            } else if std::mem::take(&mut self.alt_tap) {
                2
            } else {
                1
            }
        } else {
            if press {
                self.alt_tap = false;
            }
            0
        }
    }
    fn intent(&mut self, which: u8) -> Option<&mut Intent> {
        match which {
            0 => Some(&mut self.pause),
            1 => Some(&mut self.mute),
            _ => None,
        }
    }
    fn project(&self, which: u8, backend: i32, now: u64) -> i32 {
        match which {
            0 => self.pause.value(backend, now),
            1 => self.mute.value(backend, now),
            2 => self.volume,
            _ => backend,
        }
    }
    fn immediate(&self, which: u8, backend: i32, now: u64) -> i32 {
        match which {
            0 => self.pause.immediate(backend, now),
            1 => self.mute.immediate(backend, now),
            2 => self.volume,
            _ => backend,
        }
    }
    fn snapshot(&mut self) {
        self.pause.unsampled = false;
        self.mute.unsampled = false;
    }
    fn toggle(&mut self, which: u8, backend: bool, now: u64) -> i32 {
        let value = i32::from(self.project(which, i32::from(backend), now) == 0);
        self.intent(which)
            .map_or(i32::from(backend), |intent| intent.offer(value, now))
    }
    fn speed(&self, _audio: bool) -> i32 {
        self.rate
    }
    fn set_speed(&mut self, _audio: bool, rate: i32) -> bool {
        let rate = rate.clamp(MIN_SPEED, MAX_SPEED);
        let changed = self.rate != rate;
        self.rate = rate;
        changed
    }
    fn set_volume(&mut self, volume: i32) -> i32 {
        self.volume = volume.clamp(MIN_VOLUME, MAX_VOLUME);
        if (self.volume == MAX_VOLUME && self.wheel_units > 0)
            || (self.volume == MIN_VOLUME && self.wheel_units < 0)
        {
            self.wheel_units = 0;
        }
        self.volume
    }
    fn set_volume_from(&mut self, value: i32, from_wheel: bool) -> i32 {
        // Keyboard, slider and external explicit volume changes start a new
        // transaction; only a wheel result retains its own fractional motion.
        if !from_wheel {
            self.reset_wheel();
        }
        self.set_volume(value)
    }
    fn init_prefs(&mut self, rate: i32, volume: i32) {
        self.set_speed(false, rate);
        self.set_volume(volume);
        self.saved_rate = self.rate;
        self.saved_volume = self.volume;
        self.reset_wheel();
    }
    fn prefs(&self) -> ControlPrefs {
        ControlPrefs {
            speed: self.rate,
            volume: self.volume,
            dirty: u8::from(self.rate != self.saved_rate) * DIRTY_SPEED
                | u8::from(self.volume != self.saved_volume) * DIRTY_VOLUME,
            reserved: [0; 3],
        }
    }
    fn committed(&mut self, speed: i32, volume: i32, mask: u8) {
        // The caller acknowledges the exact values successfully persisted,
        // not whichever newer values happen to exist when completion lands.
        if mask & DIRTY_SPEED != 0 {
            self.saved_rate = speed.clamp(MIN_SPEED, MAX_SPEED);
        }
        if mask & DIRTY_VOLUME != 0 {
            self.saved_volume = volume.clamp(MIN_VOLUME, MAX_VOLUME);
        }
    }
    fn media(&mut self, serial: u64, moving: bool) -> bool {
        if serial == 0 {
            return false;
        }
        let changed = self.source_serial != serial || self.audio_only == moving;
        if changed {
            self.source_serial = serial;
            self.audio_only = !moving;
            self.speed_retries = 0;
        }
        changed
    }
    fn retry(&mut self, backend: f64) -> u8 {
        if self.speed_retries == 0 {
            return 0;
        }
        if backend.is_finite()
            && (backend - f64::from(self.speed(self.audio_only)) / 10.).abs() <= 0.01
        {
            self.speed_retries = 0;
            return 0;
        }
        self.speed_retries -= 1;
        if self.speed_retries > 0 {
            2
        } else {
            1
        }
    }
}
unsafe fn state<'a>(p: *mut c_void) -> Option<&'a mut Controls> {
    unsafe { p.cast::<Controls>().as_mut() }
}
#[no_mangle]
pub extern "C" fn my_ui_controls_new() -> *mut c_void {
    Box::into_raw(Box::new(Controls::default())).cast()
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_controls_drop(p: *mut c_void) {
    if !p.is_null() {
        unsafe {
            drop(Box::from_raw(p.cast::<Controls>()));
        }
    }
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_controls_can_hide(p: *mut c_void, facts: u8) -> u8 {
    u8::from(unsafe { state(p) }.is_some_and(|s| s.can_hide(facts)))
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_controls_held(p: *mut c_void, interacting: u8) -> u8 {
    u8::from(unsafe { state(p) }.is_some_and(|s| s.held(interacting != 0)))
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_controls_visibility(
    p: *mut c_void,
    event: u8,
    can_hide: u8,
    hidden: u8,
    held: u8,
    timer: u8,
) -> u8 {
    unsafe { state(p) }.map_or(KEEP, |s| {
        s.visibility(event, can_hide != 0, hidden != 0, held != 0, timer != 0)
    })
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_controls_hover(p: *mut c_void, hovered: u8) -> u8 {
    u8::from(unsafe { state(p) }.is_some_and(|s| s.hover(hovered != 0)))
}
#[no_mangle]
pub extern "C" fn my_ui_controls_pointer(
    known: u8,
    over: u8,
    lower: u8,
    moved: u8,
    movement: u8,
    activation: u8,
) -> u8 {
    u8::from(Controls::pointer_reveals(
        known != 0,
        over != 0,
        lower != 0,
        moved != 0,
        movement != 0,
        activation != 0,
    ))
}
#[no_mangle]
pub extern "C" fn my_ui_controls_hide_ms() -> i32 {
    HIDE_MS
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_controls_wheel(
    p: *mut c_void,
    angle: i32,
    pixel: i32,
    angle_null: u8,
    factor: i32,
    physical: u8,
) -> i32 {
    unsafe { state(p) }.map_or(0, |s| s.wheel_from(angle, pixel, angle_null != 0, factor, physical != 0))
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_controls_reset_wheel(p: *mut c_void) {
    if let Some(s) = unsafe { state(p) } {
        s.reset_wheel();
    }
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_controls_alt(p: *mut c_void, alt: u8, press: u8, repeat: u8) -> u8 {
    unsafe { state(p) }.map_or(0, |s| s.alt(alt != 0, press != 0, repeat != 0))
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_controls_project(
    p: *mut c_void,
    which: u8,
    backend: i32,
    now: u64,
) -> i32 {
    unsafe { state(p) }.map_or(backend, |s| s.project(which, backend, now))
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_controls_immediate(
    p: *mut c_void,
    which: u8,
    backend: i32,
    now: u64,
) -> i32 {
    unsafe { state(p) }.map_or(backend, |s| s.immediate(which, backend, now))
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_controls_snapshot(p: *mut c_void) {
    if let Some(s) = unsafe { state(p) } {
        s.snapshot();
    }
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_controls_toggle(
    p: *mut c_void,
    which: u8,
    backend: u8,
    now: u64,
) -> i32 {
    unsafe { state(p) }.map_or(i32::from(backend != 0), |s| {
        if which < 2 {
            s.toggle(which, backend != 0, now)
        } else {
            i32::from(backend != 0)
        }
    })
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_controls_volume(p: *mut c_void, value: i32, _now: u64, from_wheel: u8) -> i32 {
    let value = value.clamp(MIN_VOLUME, MAX_VOLUME);
    unsafe { state(p) }.map_or(value, |s| s.set_volume_from(value, from_wheel != 0))
}
/// Values only, no borrowed pointers; Qt is responsible for the physical
/// settings write and acknowledges only successfully persisted dirty fields.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ControlPrefs {
    pub speed: i32,
    pub volume: i32,
    pub dirty: u8,
    pub reserved: [u8; 3],
}
const _: () = assert!(std::mem::size_of::<ControlPrefs>() == 12);
#[no_mangle]
pub unsafe extern "C" fn my_ui_controls_prefs_init(p: *mut c_void, speed: i32, volume: i32) {
    if let Some(s) = unsafe { state(p) } {
        s.init_prefs(speed, volume);
    }
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_controls_prefs(p: *mut c_void) -> ControlPrefs {
    unsafe { state(p) }.map_or(
        ControlPrefs {
            speed: 10,
            volume: 100,
            dirty: 0,
            reserved: [0; 3],
        },
        |s| s.prefs(),
    )
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_controls_prefs_committed(
    p: *mut c_void,
    speed: i32,
    volume: i32,
    mask: u8,
) {
    if let Some(s) = unsafe { state(p) } {
        s.committed(speed, volume, mask);
    }
}
#[repr(C)]
pub struct ControlView {
    audio_speed: i32,
    video_speed: i32,
    current_speed: i32,
    audio_only: u8,
    hovered: u8,
    reserved: [u8; 2],
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_controls_view(p: *mut c_void) -> ControlView {
    let default = ControlView {
        audio_speed: 10,
        video_speed: 10,
        current_speed: 10,
        audio_only: 0,
        hovered: 0,
        reserved: [0; 2],
    };
    unsafe { state(p) }.map_or(default, |s| ControlView {
        audio_speed: s.rate,
        video_speed: s.rate,
        current_speed: s.speed(s.audio_only),
        audio_only: u8::from(s.audio_only),
        hovered: u8::from(s.hover),
        reserved: [0; 2],
    })
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_controls_set_speed(p: *mut c_void, audio: u8, rate: i32) -> u8 {
    u8::from(unsafe { state(p) }.is_some_and(|s| s.set_speed(audio != 0, rate)))
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_controls_media(p: *mut c_void, serial: u64, moving: u8) -> u8 {
    u8::from(unsafe { state(p) }.is_some_and(|s| s.media(serial, moving != 0)))
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_controls_retry_start(p: *mut c_void, n: u8) {
    if let Some(s) = unsafe { state(p) } {
        s.speed_retries = n.min(10);
    }
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_controls_retry(p: *mut c_void, backend: f64) -> u8 {
    unsafe { state(p) }.map_or(0, |s| s.retry(backend))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ffi_view_is_coherent_and_null_is_default() {
        unsafe {
            let p = my_ui_controls_new();
            assert_eq!(my_ui_controls_view(p).current_speed, 10);
            assert_eq!(my_ui_controls_set_speed(p, 1, 22), 1);
            assert_eq!(my_ui_controls_media(p, 1, 0), 1);
            assert_eq!(my_ui_controls_hover(p, 1), 1);
            let v = my_ui_controls_view(p);
            assert_eq!(
                (
                    v.audio_speed,
                    v.video_speed,
                    v.current_speed,
                    v.audio_only,
                    v.hovered
                ),
                (22, 22, 22, 1, 1)
            );
            my_ui_controls_drop(p);
            assert_eq!(my_ui_controls_view(std::ptr::null_mut()).current_speed, 10);
        }
    }
    #[test]
    fn exhaustive_visibility() {
        let s = Controls::default();
        for can in [false, true] {
            for hidden in [false, true] {
                for held in [false, true] {
                    for timer in [false, true] {
                        let a = s.visibility(0, can, hidden, held, timer);
                        assert_eq!(
                            a,
                            if !can && hidden {
                                SHOW
                            } else if !can || hidden || held {
                                STOP
                            } else if !timer {
                                ARM
                            } else {
                                KEEP
                            }
                        );
                        assert_eq!(
                            s.visibility(1, can, hidden, held, timer),
                            if can && !hidden && !held { ARM } else { STOP }
                        );
                        assert_eq!(
                            s.visibility(2, can, hidden, held, timer),
                            if !can && hidden {
                                SHOW
                            } else if can && !hidden && !held {
                                HIDE
                            } else {
                                STOP
                            }
                        );
                    }
                }
            }
        }
    }
    #[test]
    fn hover_bottom_and_dead_zone() {
        let mut s = Controls::default();
        assert!(s.can_hide(127));
        for bit in 0..7 {
            assert!(!s.can_hide(127 ^ (1 << bit)));
        }
        assert!(s.hover(true));
        assert!(!s.hover(true));
        assert!(s.held(false));
        assert!(s.hover(false));
        assert!(s.held(true));
        for i in 0..64 {
            let a = |n| i & (1 << n) != 0;
            assert_eq!(
                Controls::pointer_reveals(a(0), a(1), a(2), a(3), a(4), a(5)),
                a(0) && !a(1) && a(2) && ((a(3) && a(4)) || a(5))
            );
        }
        s.media(1, false);
        assert!(!s.can_hide(127));
    }
    #[test]
    fn optimistic_intents_are_independent_and_stale_snapshots_cannot_flip_taps() {
        let mut s = Controls::default();
        assert_eq!(s.toggle(0, false, 10), 1);
        assert_eq!(s.toggle(0, false, 20), 0);
        assert_eq!(s.project(0, 1, 21), 0);
        assert_eq!(s.immediate(0, 1, 21), 0);
        s.snapshot();
        assert_eq!(s.immediate(0, 1, 21), 1);
        assert_eq!(s.project(0, 1, 21), 0);
        assert_eq!(s.toggle(1, false, 30), 1);
        assert_eq!(s.project(0, 1, 30), 0);
        assert_eq!(s.project(1, 0, 30), 1);
        s.set_volume(200);
        assert_eq!(s.project(2, 5, 40 + INTENT_NS), 200);
        assert_eq!(s.project(2, 5, 41 + INTENT_NS), 200);
        assert_eq!(s.immediate(2, 5, u64::MAX), 200);
        assert_eq!(s.prefs().dirty, DIRTY_VOLUME);
        assert_eq!(s.project(1, 0, 31 + INTENT_NS), 0);
    }
    #[test]
    fn scaled_physical_wheel_preserves_notches_and_fractional_deltas() {
        let mut s = Controls::default();
        s.set_volume(0);
        for _ in 0..20 {
            let delta = s.wheel(300, 40, false, 2_500_000);
            assert_eq!(delta, 5);
            s.set_volume(s.volume + delta);
        }
        assert_eq!(s.volume, 100);
        for _ in 0..20 {
            let delta = s.wheel(-300, -40, false, 2_500_000);
            assert_eq!(delta, -5);
            s.set_volume(s.volume + delta);
        }
        assert_eq!(s.volume, 0);
        let mut partial = 0;
        // 3.3x * 120 is 396. Irregular native packet boundaries must
        // produce exactly 5 points, not five independent rounded deltas.
        for angle in [1, 8, 41, 95, 251] {
            partial += s.wheel(angle, 0, false, 3_300_000);
        }
        assert_eq!(partial, 5);
        assert_eq!(s.wheel(120, 0, false, 1_000_000), 5);
        assert_eq!(s.wheel(0, 20, true, 2_500_000), 1); // touchpad unchanged
        assert_eq!(s.wheel(120, 0, false, 0), 5); // generic fallback
        for (factor, wire) in [(1_337_000,160),(13_000,2),(1_234_000,148),(8_333,1),(1_333_333,160)] {
            let mut s=Controls::default();
            s.set_volume(0);
            for sign in [1,-1] {
                for _ in 0..20 {
                    let delta=s.wheel(sign*wire,0,false,factor);
                    assert_eq!(delta,sign*5);
                    s.set_volume(s.volume+delta);
                }
                assert_eq!(s.volume,if sign>0 {100}else{0});
            }
        }
    }
    #[test]
    fn wheel_stream_boundaries_preserve_notches_and_manual_resets() {
        let mut s = Controls::default();
        s.set_volume_from(50, false);
        // A negative smooth subpixel cannot turn the next physical 5% notch
        // into 4%. The opposite transition must likewise be exactly -5%.
        assert_eq!(s.wheel_from(0, -1, true, 1_000_000, false), 0);
        assert_eq!(s.wheel_from(300, 0, false, 2_500_000, true), 5);
        s.set_volume_from(55, true);
        assert_eq!(s.wheel_from(0, 1, true, 1_000_000, false), 0);
        assert_eq!(s.wheel_from(-300, 0, false, 2_500_000, true), -5);
        s.set_volume_from(50, true);
        // An explicit volume assignment discards the old stream's remainder.
        assert_eq!(s.wheel_from(-30, 0, false, 2_500_000, true), 0);
        s.set_volume_from(51, false);
        assert_eq!(s.wheel_from(300, 0, false, 2_500_000, true), 5);
        s.set_volume_from(56, true);
        // Horizontal-only input cannot consume the pending smooth remainder.
        assert_eq!(s.wheel_from(12, 0, false, 1_000_000, false), 0);
        assert_eq!(s.wheel_from(0, 99, false, 2_500_000, true), 0);
        assert_eq!(s.wheel_from(0, 10, true, 1_000_000, false), 1);
        s.set_volume_from(57, true);
        // Gesture begin/end resets leave the next gesture independent.
        assert_eq!(s.wheel_from(0, -19, true, 1_000_000, false), 0);
        s.reset_wheel();
        assert_eq!(s.wheel_from(0, 20, true, 1_000_000, false), 1);
        // Preserve 20 physical detents exactly at a compositor's 2.5x scale.
        s.set_volume_from(0, false);
        for _ in 0..20 {
            let delta=s.wheel_from(300, 0, false, 2_500_000, true);
            assert_eq!(delta,5);
            s.set_volume_from(s.volume+delta,true);
        }
        assert_eq!(s.volume,100);
    }
    #[test]
    fn wheel_and_alt_are_bounded() {
        let mut s = Controls::default();
        // Unknown/malformed factor values use the ordinary native angle.
        for factor in [0, 1, 3, 5, 7, 1_000_000, i32::MAX] {
            assert_eq!(s.wheel(120, 0, false, factor), 5);
            assert_eq!(s.wheel(-120, 0, false, factor), -5);
        }
        assert_eq!(s.wheel(240, 1000, false, 7), 10); // no double count
        assert_eq!(s.wheel(0, 100, false, 7), 0); // horizontal angle only
        for _ in 0..6 {
            assert_eq!(s.wheel(0, 3, true, 3), 0);
        }
        assert_eq!(s.wheel(0, 3, true, 3), 1);
        assert_eq!(s.wheel(0, -1, true, 3), 0); // cancel residual
        assert_eq!(s.wheel(12, 0, false, 3), 0);
        assert_eq!(s.wheel(0, 10, true, 3), 1); // mixed half-percent events
        assert_eq!(s.wheel(-6, 0, false, 3), 0);
        assert_eq!(s.wheel(-18, 0, false, 3), -1);
        assert_eq!(s.wheel(i32::MAX, 0, false, 0), 100);
        s.set_volume(200);
        assert_eq!(s.wheel(12, 0, false, 0), 0);
        assert_eq!(s.wheel(i32::MAX, 0, false, 0), 0);
        assert_eq!(s.wheel(-24, 0, false, 0), -1);
        assert_eq!(s.wheel(i32::MIN, 0, false, 0), -200);
        s.set_volume(0);
        assert_eq!(s.wheel(-12, 0, false, 0), 0);
        assert_eq!(s.wheel(24, 0, false, 0), 1);
        assert_eq!(s.alt(true, true, false), 1);
        assert_eq!(s.alt(false, true, false), 0);
        assert_eq!(s.alt(true, false, false), 1);
        assert_eq!(s.alt(true, true, false), 1);
        assert_eq!(s.alt(true, false, false), 2);
        assert_eq!(s.alt(true, false, false), 1);
    }
    #[test]
    fn profile_stable_and_bounded_retries() {
        let mut s = Controls::default();
        assert!(s.set_speed(false, 100));
        assert_eq!(s.speed(false), 40);
        assert!(!s.set_speed(false, 40));
        assert!(s.set_speed(true, 1));
        assert_eq!(s.speed(true), 3);
        assert_eq!(s.speed(false), 3);
        assert!(s.media(1, true));
        assert!(!s.media(1, true));
        assert!(s.media(2, true));
        assert!(s.media(2, false));
        assert!(s.audio_only);
        s.speed_retries = 2;
        assert_eq!(s.retry(1.), 2);
        assert_eq!(s.retry(1.), 1);
        assert_eq!(s.retry(1.), 0);
        s.speed_retries = 2;
        assert_eq!(s.retry(0.3), 0);
        assert_eq!(s.retry(1.), 0);
    }
    #[test]
    fn persisted_controls_change_only_at_explicit_user_intent() {
        let mut s = Controls::default();
        s.init_prefs(22, 73);
        assert_eq!(
            s.prefs(),
            ControlPrefs {
                speed: 22,
                volume: 73,
                dirty: 0,
                reserved: [0; 3]
            }
        );
        for (serial, moving) in [(1, true), (1, false), (2, false), (3, true), (0, false)] {
            s.media(serial, moving);
            assert_eq!(s.speed(moving), 22);
            assert_eq!(s.project(2, 0, u64::MAX), 73);
            assert_eq!(s.prefs().dirty, 0);
        }
        assert_eq!(s.toggle(1, false, 10), 1); // mute does not rewrite volume
        assert_eq!(s.prefs().dirty, 0);
        assert!(!s.set_speed(false, 22));
        s.set_volume(73);
        assert_eq!(s.prefs().dirty, 0);
        s.set_speed(true, 23);
        s.set_volume(75);
        assert_eq!(s.prefs().dirty, DIRTY_SPEED | DIRTY_VOLUME);
        s.set_speed(false, 22);
        s.set_volume(73);
        assert_eq!(s.prefs().dirty, 0); // A->B->A before debounce: no write
        s.set_speed(false, 25);
        s.set_volume(80);
        let queued = s.prefs();
        s.set_speed(true, 26);
        s.committed(queued.speed, queued.volume, queued.dirty);
        assert_eq!(s.prefs().dirty, DIRTY_SPEED); // stale write receipt
        let final_state = s.prefs();
        s.committed(final_state.speed, final_state.volume, final_state.dirty);
        assert_eq!(s.prefs().dirty, 0);
        let mut reopened = Controls::default();
        reopened.init_prefs(final_state.speed, final_state.volume);
        assert_eq!(reopened.prefs(), s.prefs());
        reopened.init_prefs(i32::MAX, i32::MIN);
        assert_eq!(
            (
                reopened.speed(true),
                reopened.volume,
                reopened.prefs().dirty
            ),
            (MAX_SPEED, MIN_VOLUME, 0)
        );
        reopened.set_volume(i32::MAX);
        assert_eq!(reopened.volume, MAX_VOLUME);
        assert_eq!(reopened.prefs().dirty, DIRTY_VOLUME);
    }
    #[test]
    fn prefs_ffi_stable_and_null_safe() {
        unsafe {
            let p = my_ui_controls_new();
            my_ui_controls_prefs_init(p, 18, 42);
            assert_eq!(
                my_ui_controls_prefs(p),
                ControlPrefs {
                    speed: 18,
                    volume: 42,
                    dirty: 0,
                    reserved: [0; 3]
                }
            );
            assert_eq!(my_ui_controls_volume(p, 99, 0, 0), 99);
            assert_eq!(my_ui_controls_set_speed(p, 1, 20), 1);
            let v = my_ui_controls_prefs(p);
            assert_eq!(v.dirty, 3);
            my_ui_controls_prefs_committed(p, v.speed, v.volume, DIRTY_SPEED);
            assert_eq!(my_ui_controls_prefs(p).dirty, DIRTY_VOLUME);
            my_ui_controls_prefs_committed(p, v.speed, v.volume, DIRTY_VOLUME);
            assert_eq!(my_ui_controls_prefs(p).dirty, 0);
            my_ui_controls_drop(p);
            let null = std::ptr::null_mut();
            my_ui_controls_prefs_init(null, 20, 50);
            my_ui_controls_prefs_committed(null, 20, 50, 3);
            assert_eq!(
                my_ui_controls_prefs(null),
                ControlPrefs {
                    speed: 10,
                    volume: 100,
                    dirty: 0,
                    reserved: [0; 3]
                }
            );
        }
    }
}
