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
const HIDE_MS: i32 = 3000;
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
    wheel: f64,
    pause: Intent,
    mute: Intent,
    volume: Intent,
    audio_speed: i32,
    video_speed: i32,
    audio_only: bool,
    source_serial: u64,
    speed_retries: u8,
}
impl Default for Controls {
    fn default() -> Self {
        Self {
            hover: false,
            alt_tap: false,
            wheel: 0.,
            pause: Intent::default(),
            mute: Intent::default(),
            volume: Intent::default(),
            audio_speed: 10,
            video_speed: 10,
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
    fn wheel(&mut self, angle_y: i32, pixel_y: i32, angle_null: bool, scroll_lines: i32) -> i32 {
        let lines = if angle_null {
            f64::from(pixel_y) / 20.
        } else {
            f64::from(angle_y) / 120. * f64::from(scroll_lines.max(0))
        };
        let total = (self.wheel + lines).clamp(-200., 200.);
        let delta = total.trunc() as i32;
        self.wheel = total - f64::from(delta);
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
            2 => Some(&mut self.volume),
            _ => None,
        }
    }
    fn project(&self, which: u8, backend: i32, now: u64) -> i32 {
        match which {
            0 => self.pause.value(backend, now),
            1 => self.mute.value(backend, now),
            2 => self.volume.value(backend, now),
            _ => backend,
        }
    }
    fn immediate(&self, which: u8, backend: i32, now: u64) -> i32 {
        match which {
            0 => self.pause.immediate(backend, now),
            1 => self.mute.immediate(backend, now),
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
    fn speed(&self, audio: bool) -> i32 {
        if audio {
            self.audio_speed
        } else {
            self.video_speed
        }
    }
    fn set_speed(&mut self, audio: bool, rate: i32) -> bool {
        let rate = rate.clamp(MIN_SPEED, MAX_SPEED);
        let value = if audio {
            &mut self.audio_speed
        } else {
            &mut self.video_speed
        };
        let changed = *value != rate;
        *value = rate;
        changed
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
    lines: i32,
) -> i32 {
    unsafe { state(p) }.map_or(0, |s| s.wheel(angle, pixel, angle_null != 0, lines))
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
pub unsafe extern "C" fn my_ui_controls_volume(p: *mut c_void, value: i32, now: u64) -> i32 {
    let value = value.clamp(0, 200);
    unsafe { state(p) }.map_or(value, |s| s.volume.offer(value, now))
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
        audio_speed: s.audio_speed,
        video_speed: s.video_speed,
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
                (22, 10, 22, 1, 1)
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
        s.volume.offer(200, 40);
        assert_eq!(s.project(2, 5, 40 + INTENT_NS), 200);
        assert_eq!(s.project(2, 5, 41 + INTENT_NS), 5);
        assert_eq!(s.project(1, 0, 31 + INTENT_NS), 0);
    }
    #[test]
    fn wheel_and_alt_are_bounded() {
        let mut s = Controls::default();
        for _ in 0..6 {
            assert_eq!(s.wheel(0, 3, true, 3), 0)
        }
        assert_eq!(s.wheel(0, 3, true, 3), 1);
        assert_eq!(s.wheel(240, 0, false, 3), 6);
        assert_eq!(s.wheel(i32::MAX, 0, false, i32::MAX), 200);
        assert_eq!(s.wheel(i32::MIN, 0, false, i32::MAX), -200);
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
}
