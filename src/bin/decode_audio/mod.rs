use crate::native::{PulseBufferAttr, PulseSampleSpec, AUDIO_OUTPUT_RATE};

/// Blocking sink for the standalone decode diagnostic only.
/// PipeWire's PulseAudio compatibility server provides the actual device.
pub struct AudioSink {
    stream: std::ptr::NonNull<std::ffi::c_void>,
}

#[link(name = "pulse-simple")]
extern "C" {
    fn pa_simple_new(
        server: *const std::ffi::c_char,
        name: *const std::ffi::c_char,
        direction: i32,
        device: *const std::ffi::c_char,
        stream_name: *const std::ffi::c_char,
        spec: *const PulseSampleSpec,
        map: *const std::ffi::c_void,
        attr: *const PulseBufferAttr,
        error: *mut i32,
    ) -> *mut std::ffi::c_void;
    fn pa_simple_write(
        s: *mut std::ffi::c_void,
        data: *const std::ffi::c_void,
        bytes: usize,
        error: *mut i32,
    ) -> i32;
    fn pa_simple_flush(s: *mut std::ffi::c_void, error: *mut i32) -> i32;
    fn pa_simple_drain(s: *mut std::ffi::c_void, error: *mut i32) -> i32;
    fn pa_simple_get_latency(s: *mut std::ffi::c_void, error: *mut i32) -> u64;
    fn pa_simple_free(s: *mut std::ffi::c_void);
}

impl AudioSink {
    pub fn new(device: Option<&std::ffi::CStr>) -> Result<Self, i32> {
        let spec = PulseSampleSpec {
            format: if cfg!(target_endian = "little") { 5 } else { 6 },
            rate: AUDIO_OUTPUT_RATE,
            channels: 2,
        };
        // 80 ms target, 160 ms maximum, 10 ms request at 48 kHz stereo float.
        let attr = PulseBufferAttr {
            maxlength: 61440,
            tlength: 30720,
            prebuf: u32::MAX,
            minreq: 3840,
            fragsize: u32::MAX,
        };
        let mut error = 0;
        let stream = unsafe {
            pa_simple_new(
                std::ptr::null(),
                c"myvid".as_ptr(),
                1,
                device.map_or(std::ptr::null(), |d| d.as_ptr()),
                c"Playback".as_ptr(),
                &spec,
                std::ptr::null(),
                &attr,
                &mut error,
            )
        };
        Ok(Self {
            stream: std::ptr::NonNull::new(stream).ok_or(error)?,
        })
    }
    pub fn write(&mut self, pcm: &[u8]) -> Result<(), i32> {
        if pcm.is_empty() {
            return Ok(());
        }
        let mut error = 0;
        if unsafe {
            pa_simple_write(
                self.stream.as_ptr(),
                pcm.as_ptr().cast(),
                pcm.len(),
                &mut error,
            )
        } < 0
        {
            Err(error)
        } else {
            Ok(())
        }
    }
    pub fn latency_us(&self) -> Result<u64, i32> {
        let mut error = 0;
        let latency = unsafe { pa_simple_get_latency(self.stream.as_ptr(), &mut error) };
        if latency == u64::MAX {
            Err(error)
        } else {
            Ok(latency)
        }
    }
    /// Drop queued device samples on seek/track/rate changes, never drain old
    /// audio into a new timeline. Call on the playback worker.
    pub fn flush(&mut self) -> Result<(), i32> {
        let mut error = 0;
        if unsafe { pa_simple_flush(self.stream.as_ptr(), &mut error) } < 0 {
            Err(error)
        } else {
            Ok(())
        }
    }

    pub fn drain(&mut self) -> Result<(), i32> {
        let mut error = 0;
        if unsafe { pa_simple_drain(self.stream.as_ptr(), &mut error) } < 0 {
            Err(error)
        } else {
            Ok(())
        }
    }
}
impl Drop for AudioSink {
    fn drop(&mut self) {
        unsafe { pa_simple_free(self.stream.as_ptr()) }
    }
}
