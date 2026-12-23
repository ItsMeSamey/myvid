//! Nonblocking Pulse stream owned by the playback actor. No second PCM queue.
use super::{PulseBufferAttr, PulseSampleSpec, AUDIO_FRAME_BYTES, AUDIO_OUTPUT_RATE};
use std::{ffi::{c_char, c_void}, ptr::{null, null_mut, NonNull}};

type Pulse = c_void;
const CONTEXT_READY: i32 = 4;
const CONTEXT_FAILED: i32 = 5;
const STREAM_READY: i32 = 2;
const STREAM_FAILED: i32 = 3;
const CONTEXT_NOAUTOSPAWN: u32 = 1;
const STREAM_INTERPOLATE_TIMING: u32 = 0x2;
const STREAM_AUTO_TIMING_UPDATE: u32 = 0x8;
const STREAM_ADJUST_LATENCY: u32 = 0x2000;
const SEEK_RELATIVE: i32 = 0;
const MAX_TRANSFER_BYTES: usize = AUDIO_OUTPUT_RATE as usize * AUDIO_FRAME_BYTES / 25;

#[link(name = "pulse")]
extern "C" {
    fn pa_mainloop_new() -> *mut Pulse;
    fn pa_mainloop_get_api(mainloop: *mut Pulse) -> *mut Pulse;
    fn pa_mainloop_iterate(mainloop: *mut Pulse, block: i32, retval: *mut i32) -> i32;
    fn pa_mainloop_free(mainloop: *mut Pulse);
    fn pa_context_new(api: *mut Pulse, name: *const c_char) -> *mut Pulse;
    fn pa_context_connect(ctx: *mut Pulse, server: *const c_char, flags: u32, spawn: *const Pulse) -> i32;
    fn pa_context_get_state(ctx: *const Pulse) -> i32;
    fn pa_context_disconnect(ctx: *mut Pulse);
    fn pa_context_unref(ctx: *mut Pulse);
    fn pa_stream_new(ctx: *mut Pulse, name: *const c_char, spec: *const PulseSampleSpec, map: *const Pulse) -> *mut Pulse;
    fn pa_stream_connect_playback(stream: *mut Pulse, device: *const c_char, attr: *const PulseBufferAttr, flags: u32, volume: *const Pulse, sync: *mut Pulse) -> i32;
    fn pa_stream_get_state(stream: *const Pulse) -> i32;
    fn pa_stream_writable_size(stream: *const Pulse) -> usize;
    fn pa_stream_write(stream: *mut Pulse, data: *const c_void, len: usize, free: Option<unsafe extern "C" fn(*mut c_void)>, offset: i64, seek_mode: i32) -> i32;
    fn pa_stream_get_latency(stream: *mut Pulse, latency: *mut u64, negative: *mut i32) -> i32;
    fn pa_stream_get_underflow_index(stream: *const Pulse) -> i64;
    fn pa_stream_get_time(stream: *mut Pulse, time: *mut u64) -> i32;
    fn pa_stream_cork(stream: *mut Pulse, paused: i32,
        callback: Option<unsafe extern "C" fn(*mut Pulse, i32, *mut c_void)>,
        userdata: *mut c_void) -> *mut Pulse;
    fn pa_operation_unref(op: *mut Pulse);
    fn pa_stream_unref(stream: *mut Pulse);
}

pub(crate) struct RealtimeAudioSink {
    mainloop: NonNull<Pulse>,
    context: Option<NonNull<Pulse>>,
    stream: Option<NonNull<Pulse>>,
}

impl RealtimeAudioSink {
    pub(crate) fn new() -> Result<Self, ()> {
        unsafe {
            let mainloop = NonNull::new(pa_mainloop_new()).ok_or(())?;
            let mut sink = Self { mainloop, context: None, stream: None };
            let ctx = NonNull::new(pa_context_new(pa_mainloop_get_api(mainloop.as_ptr()), c"myvid".as_ptr())).ok_or(())?;
            sink.context = Some(ctx);
            if pa_context_connect(ctx.as_ptr(), null(), CONTEXT_NOAUTOSPAWN, null()) < 0 {
                return Err(());
            }
            Ok(sink)
        }
    }

    /// Makes at most four nonblocking daemon dispatches. An unresponsive
    /// server never monopolizes video decode or a seek/stop command.
    pub(crate) fn try_write(&mut self, pcm: &[u8]) -> Result<usize, ()> {
        unsafe {
            for _ in 0..4 {
                match pa_mainloop_iterate(self.mainloop.as_ptr(), 0, null_mut()) {
                    n if n < 0 => return Err(()),
                    0 => break,
                    _ => {}
                }
            }
            let ctx = self.context.ok_or(())?.as_ptr();
            match pa_context_get_state(ctx) {
                CONTEXT_READY => {}
                state if state >= CONTEXT_FAILED => return Err(()),
                _ => return Ok(0),
            }
            if self.stream.is_none() {
                let spec = PulseSampleSpec {
                    format: if cfg!(target_endian = "little") { 5 } else { 6 },
                    rate: AUDIO_OUTPUT_RATE,
                    channels: 2,
                };
                let stream = NonNull::new(pa_stream_new(ctx, c"Playback".as_ptr(), &spec, null())).ok_or(())?;
                self.stream = Some(stream);
                // Preserve the previous 80ms target, 160ms hard server
                // buffer, 10ms request; no PCM queue outside libpulse.
                let attr = PulseBufferAttr {
                    maxlength: 61_440, tlength: 30_720, minreq: 3_840,
                    prebuf: u32::MAX, fragsize: u32::MAX,
                };
                let flags = STREAM_INTERPOLATE_TIMING | STREAM_AUTO_TIMING_UPDATE | STREAM_ADJUST_LATENCY;
                if pa_stream_connect_playback(stream.as_ptr(), null(), &attr, flags, null(), null_mut()) < 0 {
                    return Err(());
                }
                return Ok(0);
            }
            let stream = self.stream.ok_or(())?.as_ptr();
            match pa_stream_get_state(stream) {
                STREAM_READY => {}
                state if state >= STREAM_FAILED => return Err(()),
                _ => return Ok(0),
            }
            let writable = pa_stream_writable_size(stream);
            if writable == usize::MAX {
                return Err(());
            }
            let count = (writable.min(pcm.len()).min(MAX_TRANSFER_BYTES) / AUDIO_FRAME_BYTES) * AUDIO_FRAME_BYTES;
            if count > 0 && pa_stream_write(stream, pcm.as_ptr().cast(), count, None, 0, SEEK_RELATIVE) < 0 {
                return Err(());
            }
            if count > 0 {
                // Dispatch the final write too, even when this is the last
                // decoded chunk and the actor enters its idle/EOF state.
                if pa_mainloop_iterate(self.mainloop.as_ptr(), 0, null_mut()) < 0 {
                    return Err(());
                }
            }
            Ok(count)
        }
    }

    /// Preserve the exact queued PCM across a normal Pause/Play without a
    /// demux seek. Never wait for the daemon's cork acknowledgement.
    pub(crate) fn cork(&mut self, paused: bool) -> Result<(), ()> {
        let Some(stream) = self.stream else { return Ok(()) };
        unsafe {
            let stream = stream.as_ptr();
            match pa_stream_get_state(stream) {
                STREAM_READY => {
                    let op = NonNull::new(pa_stream_cork(stream, i32::from(paused), None, null_mut())).ok_or(())?;
                    pa_operation_unref(op.as_ptr());
                    if pa_mainloop_iterate(self.mainloop.as_ptr(), 0, null_mut()) < 0 {
                        return Err(());
                    }
                    Ok(())
                }
                state if state >= STREAM_FAILED => Err(()),
                _ => Ok(()),
            }
        }
    }

    /// Passive test diagnostic, no round trip or callback allocation.
    pub(crate) fn underflow_index(&self) -> Option<i64> {
        let stream=self.stream?.as_ptr();
        Some(unsafe { pa_stream_get_underflow_index(stream) })
    }

    pub(crate) fn playback_time_us(&self) -> Option<u64> {
        let stream=self.stream?.as_ptr();let mut time=0;
        (unsafe { pa_stream_get_time(stream,&mut time) } >= 0).then_some(time)
    }

    pub(crate) fn latency_us(&self) -> Result<u64, ()> {
        let stream = self.stream.ok_or(())?.as_ptr();
        let mut latency = 0;
        let mut negative = 0;
        if unsafe { pa_stream_get_latency(stream, &mut latency, &mut negative) } < 0 {
            Err(())
        } else {
            Ok(if negative == 0 { latency } else { 0 })
        }
    }
}

impl Drop for RealtimeAudioSink {
    fn drop(&mut self) {
        unsafe {
            // Closing the connection revokes all generation-owned queued
            // PCM. Unlike a flush/drain request no daemon reply is needed.
            if let Some(ctx) = self.context.take() {
                pa_context_disconnect(ctx.as_ptr());
                if let Some(stream) = self.stream.take() {
                    pa_stream_unref(stream.as_ptr());
                }
                pa_context_unref(ctx.as_ptr());
            }
            pa_mainloop_free(self.mainloop.as_ptr());
        }
    }
}
