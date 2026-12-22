use ffmpeg_next as ffmpeg;

use ffmpeg::ffi::*;

unsafe extern "C" fn choose_hardware(
    ctx: *mut AVCodecContext,
    mut formats: *const AVPixelFormat,
) -> AVPixelFormat {
    let device = (*(*ctx).hw_device_ctx).data.cast::<AVHWDeviceContext>();
    let wanted = match (*device).type_ {
        AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA => AVPixelFormat::AV_PIX_FMT_CUDA,
        AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI => AVPixelFormat::AV_PIX_FMT_VAAPI,
        _ => return AVPixelFormat::AV_PIX_FMT_NONE,
    };
    while *formats != AVPixelFormat::AV_PIX_FMT_NONE {
        if *formats == wanted {
            return wanted;
        }
        formats = formats.add(1);
    }
    AVPixelFormat::AV_PIX_FMT_NONE
}

pub fn open_decoder(
    params: ffmpeg::codec::Parameters,
    mode: &str,
) -> Result<(ffmpeg::decoder::Video, &'static str), ffmpeg::Error> {
    let codec = ffmpeg::decoder::find(params.id()).ok_or(ffmpeg::Error::DecoderNotFound)?;
    for (kind, name) in [
        (AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA, "cuda"),
        (AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI, "vaapi"),
    ] {
        if mode != "auto" && mode != name {
            continue;
        }
        unsafe {
            let mut i = 0;
            let supported = loop {
                let config = avcodec_get_hw_config(codec.as_ptr(), i);
                if config.is_null() {
                    break false;
                }
                if (*config).device_type == kind
                    && (*config).methods & AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX as i32 != 0
                {
                    break true;
                }
                i += 1;
            };
            if !supported {
                continue;
            }
            let mut context = ffmpeg::codec::context::Context::from_parameters(params.clone())?;
            let mut device = std::ptr::null_mut();
            if av_hwdevice_ctx_create(&mut device, kind, std::ptr::null(), std::ptr::null_mut(), 0)
                < 0
            {
                continue;
            }

            (*context.as_mut_ptr()).hw_device_ctx = device;
            (*context.as_mut_ptr()).get_format = Some(choose_hardware);
            (*context.as_mut_ptr()).extra_hw_frames = 0;
            if let Ok(decoder) = context.decoder().open_as(codec).and_then(|d| d.video()) {
                return Ok((decoder, name));
            }
        }
    }
    if mode != "auto" && mode != "software" {
        return Err(ffmpeg::Error::DecoderNotFound);
    }
    Ok((
        ffmpeg::codec::context::Context::from_parameters(params)?
            .decoder()
            .video()?,
        "software",
    ))
}

/// Convert decoded audio to packed stereo float PCM at the output sample rate.
/// The resampler is retained across frames and the output allocation is reused.
pub struct AudioPcm {
    resampler: ffmpeg::software::resampling::Context,
    output: Vec<u8>,
}

impl AudioPcm {
    pub fn new(decoder: &ffmpeg::decoder::Audio) -> Result<Self, ffmpeg::Error> {
        let mut layout = decoder.channel_layout();
        if layout.is_empty() {
            layout = ffmpeg::ChannelLayout::default(i32::from(decoder.channels()));
        }
        Ok(Self {
            resampler: ffmpeg::software::resampling::Context::get(
                decoder.format(),
                layout,
                decoder.rate(),
                ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Packed),
                ffmpeg::ChannelLayout::STEREO,
                48000,
            )?,
            output: Vec::new(),
        })
    }

    pub fn convert(&mut self, frame: &ffmpeg::frame::Audio) -> Result<&[u8], ffmpeg::Error> {
        unsafe {
            self.convert_raw(
                (*frame.as_ptr()).extended_data.cast(),
                frame.samples() as i32,
            )
        }
    }

    pub fn drain(&mut self) -> Result<&[u8], ffmpeg::Error> {
        unsafe { self.convert_raw(std::ptr::null_mut(), 0) }
    }

    unsafe fn convert_raw(
        &mut self,
        input: *mut *const u8,
        samples: i32,
    ) -> Result<&[u8], ffmpeg::Error> {
        let context = self.resampler.as_mut_ptr();
        let required = ffmpeg::ffi::swr_get_out_samples(context, samples);
        if required < 0 {
            return Err(ffmpeg::Error::from(required));
        }
        self.output.resize(required as usize * 8, 0);
        let mut output = self.output.as_mut_ptr();
        let count = ffmpeg::ffi::swr_convert(context, &mut output, required, input, samples);
        if count < 0 {
            return Err(ffmpeg::Error::from(count));
        }
        Ok(&self.output[..count as usize * 8])
    }
}

/// Blocking audio sink for the playback worker, never the UI thread.
/// PipeWire's PulseAudio compatibility server provides the actual device.
pub struct AudioSink {
    stream: std::ptr::NonNull<std::ffi::c_void>,
}

#[repr(C)]
struct PulseSampleSpec {
    format: i32,
    rate: u32,
    channels: u8,
}

#[repr(C)]
struct PulseBufferAttr {
    maxlength: u32,
    tlength: u32,
    prebuf: u32,
    minreq: u32,
    fragsize: u32,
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
    fn pa_simple_drain(s: *mut std::ffi::c_void, error: *mut i32) -> i32;
    fn pa_simple_get_latency(s: *mut std::ffi::c_void, error: *mut i32) -> u64;
    fn pa_simple_free(s: *mut std::ffi::c_void);
}

impl AudioSink {
    pub fn new(device: Option<&std::ffi::CStr>) -> Result<Self, i32> {
        let spec = PulseSampleSpec {
            format: if cfg!(target_endian = "little") { 5 } else { 6 },
            rate: 48000,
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

/// Audio-master clock. Audio end timestamps are in media seconds; device latency
/// is subtracted to estimate the sample currently being played.
#[derive(Default)]
pub struct PlaybackClock {
    audio_end: Option<f64>,
    origin: Option<(std::time::Instant, f64)>,
}

impl PlaybackClock {
    pub fn reset(&mut self) {
        *self = Self::default();
    }
    pub fn audio_written(&mut self, end: f64) {
        if end.is_finite() {
            self.audio_end = Some(end);
        }
    }
    pub fn position(&mut self, video_pts: f64, latency_us: Option<u64>) -> f64 {
        if let (Some(end), Some(latency)) = (self.audio_end, latency_us) {
            return end - latency as f64 / 1_000_000.0;
        }
        let (start, pts) = self
            .origin
            .get_or_insert_with(|| (std::time::Instant::now(), video_pts));
        *pts + start.elapsed().as_secs_f64()
    }
    pub fn delay(&mut self, pts: f64, latency_us: Option<u64>) -> f64 {
        pts - self.position(pts, latency_us)
    }
}

#[cfg(test)]
mod clock_tests {
    use super::PlaybackClock;
    #[test]
    fn audio_master_and_seek_reset() {
        let mut clock = PlaybackClock::default();
        clock.audio_written(10.0);
        assert!((clock.delay(9.98, Some(80_000)) - 0.06).abs() < 1e-9);
        assert!(clock.delay(9.8, Some(80_000)) < 0.0);
        clock.reset();
        assert!(clock.delay(30.0, None).abs() < 0.01);
    }
}

/// Borrow a decoded CUDA frame's device planes for GPU interop. The borrow
/// prevents releasing the FFmpeg surface before the consumer finishes.
pub struct CudaPlanes<'a> {
    pub context: *mut std::ffi::c_void,
    pub y: u64,
    pub uv: u64,
    pub y_pitch: usize,
    pub uv_pitch: usize,
    pub width: u32,
    pub height: u32,
    pub ten_bit: bool,
    _frame: &'a ffmpeg::frame::Video,
}
impl<'a> CudaPlanes<'a> {
    pub fn from_frame(frame: &'a ffmpeg::frame::Video) -> Option<Self> {
        if frame.format() != ffmpeg::format::Pixel::CUDA {
            return None;
        }
        unsafe {
            let f = &*frame.as_ptr();
            if f.hw_frames_ctx.is_null() {
                return None;
            }
            let hw = &*((*f.hw_frames_ctx).data.cast::<AVHWFramesContext>());
            let ten_bit = match hw.sw_format {
                AVPixelFormat::AV_PIX_FMT_NV12 => false,
                AVPixelFormat::AV_PIX_FMT_P010LE => true,
                _ => return None,
            };
            if f.data[0].is_null()
                || f.data[1].is_null()
                || f.linesize[0] <= 0
                || f.linesize[1] <= 0
            {
                return None;
            }
            let device = &*hw.device_ctx;
            let context = *device.hwctx.cast::<*mut std::ffi::c_void>();
            if context.is_null() {
                return None;
            }
            Some(Self {
                context,
                y: f.data[0] as usize as u64,
                uv: f.data[1] as usize as u64,
                y_pitch: f.linesize[0] as usize,
                uv_pitch: f.linesize[1] as usize,
                width: frame.width(),
                height: frame.height(),
                ten_bit,
                _frame: frame,
            })
        }
    }
}
