#[path = "native/ass.rs"]
pub(crate) mod ass;

#[path = "native/pulse_realtime.rs"]
mod pulse_realtime;
pub(crate) use pulse_realtime::RealtimeAudioSink;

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
    let fallback = formats;
    while *formats != AVPixelFormat::AV_PIX_FMT_NONE {
        if *formats == wanted {
            return wanted;
        }
        formats = formats.add(1);
    }
    // A decoder may reject hardware for a particular profile or resolution.
    // Select an offered software format rather than failing the stream.
    formats = fallback;
    while *formats != AVPixelFormat::AV_PIX_FMT_NONE {
        let desc = av_pix_fmt_desc_get(*formats);
        if !desc.is_null() && (*desc).flags & AV_PIX_FMT_FLAG_HWACCEL as u64 == 0 {
            return *formats;
        }
        formats = formats.add(1);
    }
    AVPixelFormat::AV_PIX_FMT_NONE
}

fn software_worker_budget(
    format: ffmpeg::codec::Id,
    width: i32,
    height: i32,
    fps: f64,
    available_cpus: usize,
    frame_threading: bool,
    measured_pixel_layout: bool,
) -> usize {
    use ffmpeg::codec::Id;
    // Limit the extra context to the measured workload. Keep tiny, unknown,
    // oversized (e.g. 4K), still, single-core and unverified codecs at one.
    let fps_floor = match format {
        Id::H264 | Id::HEVC => 23.0,
        _ => return 1,
    };
    let area = i64::from(width) * i64::from(height);
    if available_cpus >= 2 && frame_threading && measured_pixel_layout && width > 0 && height > 0
        && (1_500_000..=2_150_000).contains(&area)
        && fps.is_finite() && (fps_floor..=120.0).contains(&fps) {
        2
    } else {
        1
    }
}

fn cpu_ranges(list: &str) -> Option<Vec<(u32, u32)>> {
    let ranges = list.trim().split(',').map(|item| {
        let (first, last) = item.split_once('-').unwrap_or((item, item));
        let (first, last) = (first.parse::<u32>().ok()?, last.parse::<u32>().ok()?);
        (first <= last).then_some((first, last))
    }).collect::<Option<Vec<_>>>()?;
    ranges.windows(2).all(|p| p[0].1 < p[1].0).then_some(ranges)
}

fn has_core_outside_siblings(allowed: &[(u32, u32)], siblings: &[(u32, u32)]) -> bool {
    let Some(&(first, _)) = allowed.first() else { return false };
    if !siblings.iter().any(|&(lo, hi)| (lo..=hi).contains(&first)) {
        return false;
    }
    allowed.iter().any(|&(first, last)| {
        let covered: u64 = siblings.iter().map(|&(lo, hi)| {
            let (lo, hi) = (first.max(lo), last.min(hi));
            if lo <= hi { u64::from(hi) - u64::from(lo) + 1 } else { 0 }
        }).sum();
        covered < u64::from(last) - u64::from(first) + 1
    })
}

/// available_parallelism handles quota and logical affinity. Linux sibling
/// topology additionally refuses two SMT threads on the same physical core.
fn playback_has_two_cores() -> bool {
    let Some(allowed) = std::fs::read_to_string("/proc/thread-self/status").ok()
        .and_then(|status| status.lines().find_map(|line| {
            line.strip_prefix("Cpus_allowed_list:").and_then(cpu_ranges)
        }))
    else { return false };
    let Some(&(first, _)) = allowed.first() else { return false };
    let Some(siblings) = std::fs::read_to_string(format!(
        "/sys/devices/system/cpu/cpu{first}/topology/thread_siblings_list"
    )).ok().and_then(|list| cpu_ranges(&list)) else { return false };
    has_core_outside_siblings(&allowed, &siblings)
}

pub(crate) fn decoder_worker_count(decoder: &ffmpeg::decoder::Video) -> usize {
    unsafe { (*decoder.as_ptr()).thread_count.max(1) as usize }
}

// Experimental exact render-node selection, only for the opt-in importer.
pub(crate) fn vaapi_render_node() -> Option<std::ffi::CString> {
    use std::os::{unix::fs::FileTypeExt,unix::ffi::OsStrExt};
    let path=std::path::PathBuf::from(std::env::var_os("MYVID_VAAPI_RENDER_NODE")?);
    let basename=path.file_name()?.to_str()?.strip_prefix("renderD")?;
    if path.parent()!=Some(std::path::Path::new("/dev/dri"))
        || !basename.parse::<u32>().is_ok_and(|n| (128..=255).contains(&n))
        || !std::fs::metadata(&path).ok()?.file_type().is_char_device() {
        return None;
    }
    std::ffi::CString::new(path.as_os_str().as_bytes()).ok()
}

pub fn open_decoder(
    params: ffmpeg::codec::Parameters,
    mode: &str,
) -> Result<(ffmpeg::decoder::Video, &'static str), ffmpeg::Error> {
    open_decoder_for_rate(params, mode, 0.0)
}

pub fn open_decoder_for_rate(
    params: ffmpeg::codec::Parameters,
    mode: &str,
    fps: f64,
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
            // Retain the CUDA device's primary context instead of making a
            // private driver context per decoder. FFmpeg frames and GL
            // registrations independently retain the exact device reference;
            // no global strong reference keeps CUDA or VAAPI warm after close.
            let cuda = kind == AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA;
            let primary = if cuda {
                AV_CUDA_USE_PRIMARY_CONTEXT as i32
            } else {
                0
            };
            let vaapi_node=if cuda {None} else {vaapi_render_node()};
            if !cuda && std::env::var_os("MYVID_VAAPI_RENDER_NODE").is_some()
                && vaapi_node.is_none()
            {
                eprintln!("Ignoring VAAPI: configured render node is invalid or inaccessible");
                // Respect the explicit device selection without guessing a
                // different render node. Auto still retains software fallback.
                if mode == "auto" {
                    continue;
                }
                return Err(ffmpeg::Error::InvalidData);
            }
            let mut status = av_hwdevice_ctx_create(
                &mut device,
                kind,
                vaapi_node.as_ref().map_or(std::ptr::null(),|path|path.as_ptr()),
                std::ptr::null_mut(),
                primary,
            );
            if status < 0 && cuda {
                // A host can have an active primary context with conflicting
                // flags. Preserve working decoding on such hosts.
                status = av_hwdevice_ctx_create(
                    &mut device,
                    kind,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    0,
                );
            }
            if status < 0 {
                continue;
            }

            let context_ptr = context.as_mut_ptr();
            (*context_ptr).hw_device_ctx = device;
            (*context_ptr).get_format = Some(choose_hardware);
            // Do not add one surface per FFmpeg frame worker to the codec's
            // required reference/reorder pool. A device-backed decoder remains
            // at one worker even if its get_format selects software later.
            (*context_ptr).thread_count = 1;
            (*context_ptr).extra_hw_frames = 0;
            if let Ok(decoder) = context.decoder().open_as(codec).and_then(|d| d.video()) {
                return Ok((decoder, name));
            }
        }
    }
    if mode != "auto" && mode != "software" {
        return Err(ffmpeg::Error::DecoderNotFound);
    }
    let (width, height, pixel_format) = unsafe {
        let p = &*params.as_ptr();
        (p.width, p.height, p.format)
    };
    // Extra software frame storage was measured for 8/10-bit 4:2:0.
    // Avoid extrapolating that memory cost to 4:2:2/4:4:4/alpha or to
    // inputs whose decoder format is not yet known.
    let measured_pixel_layout = [
        AVPixelFormat::AV_PIX_FMT_YUV420P,
        AVPixelFormat::AV_PIX_FMT_YUV420P10LE,
        AVPixelFormat::AV_PIX_FMT_YUV420P10BE,
    ].iter().any(|&format| pixel_format == format as i32);
    let supports_workers =
        unsafe { (*codec.as_ptr()).capabilities & AV_CODEC_CAP_FRAME_THREADS as i32 != 0 };
    let workers = software_worker_budget(
        params.id(), width, height, fps,
        std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get),
        supports_workers,
        measured_pixel_layout,
    );
    if workers > 1 && playback_has_two_cores() {
        let mut context = ffmpeg::codec::context::Context::from_parameters(params.clone())?;
        let mut config = ffmpeg::codec::threading::Config::kind(ffmpeg::codec::threading::Type::Frame);
        config.count = workers;
        context.set_threading(config);
        if let Ok(decoder) = context.decoder().open_as(codec).and_then(|d| d.video()) {
            return Ok((decoder, "software"));
        }
        // Thread creation can fail under process limits. Keep the old
        // software path available on the same input, not a failed playback.
    }
    let mut single = ffmpeg::codec::context::Context::from_parameters(params)?;
    single.set_threading(ffmpeg::codec::threading::Config::count(1));
    Ok((single.decoder().video()?, "software"))
}

/// Opt-in first-frame/format-change snapshot. The private decoder pool and
/// the consumer's exported frame pool are separate on NVDEC.
#[cfg(any(test, feature = "qa"))]
pub struct HwMemoryProfile {
    previous: Option<HwMemorySignature>,
}

#[cfg(any(test, feature = "qa"))]
#[derive(PartialEq, Eq)]
struct HwMemorySignature {
    device: usize,
    decode: [i32; 3],
    output: [i32; 3],
    format: AVPixelFormat,
    strides: [i32; 2],
}

#[cfg(any(test, feature = "qa"))]
impl HwMemoryProfile {
    pub fn from_env() -> Option<Self> {
        (std::env::var("MYVID_HW_MEMORY_PROFILE").as_deref() == Ok("1"))
            .then_some(Self { previous: None })
    }

    pub fn observe(&mut self, decoder: &ffmpeg::decoder::Video, frame: &ffmpeg::frame::Video) {
        unsafe {
            fn shape(frames: Option<&AVHWFramesContext>) -> [i32; 3] {
                frames.map_or([0; 3], |f| [f.width, f.height, f.initial_pool_size])
            }
            unsafe fn pool(buffer: &AVBufferRef) -> Option<&AVHWFramesContext> {
                buffer.data.cast::<AVHWFramesContext>().as_ref()
            }
            let f = &*frame.as_ptr();
            let Some(output) = f.hw_frames_ctx.as_ref().and_then(|b| pool(b)) else {
                return;
            };
            let codec = &*decoder.as_ptr();
            let Some(device) = output.device_ctx.as_ref() else {
                return;
            };
            let cuda = device.type_ == AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA;
            let device_handle = if cuda && !device.hwctx.is_null() {
                // AVCUDADeviceContext's first public field is cuda_ctx,
                // the same handle used by the CUDA/GL push/pop guard.
                *device.hwctx.cast::<usize>()
            } else {
                output.device_ctx as usize
            };
            let signature = HwMemorySignature {
                device: device_handle,
                decode: shape(codec.hw_frames_ctx.as_ref().and_then(|b| pool(b))),
                output: shape(Some(output)),
                format: output.sw_format,
                strides: [f.linesize[0], f.linesize[1]],
            };
            if self.previous.as_ref() == Some(&signature) {
                return;
            }
            use std::hash::{BuildHasher, RandomState};
            static IDS: std::sync::OnceLock<RandomState> = std::sync::OnceLock::new();
            let token = IDS.get_or_init(RandomState::new).hash_one(device_handle);
            let fmt = av_get_pix_fmt_name(output.sw_format);
            let fmt = if fmt.is_null() {
                "unknown".into()
            } else {
                std::ffi::CStr::from_ptr(fmt).to_string_lossy()
            };
            let refs = if f.buf[0].is_null() {
                0
            } else {
                av_buffer_get_ref_count(f.buf[0])
            };
            let kind = if cuda { "cuda" } else { "vaapi" };
            // Pitch times visible rows is a raster lower bound, not a
            // driver allocation size. VAAPI frame lines may not be exposed.
            let raster_floor = if signature.strides[0] > 0
                && signature.strides[1] > 0
                && matches!(
                    output.sw_format,
                    AVPixelFormat::AV_PIX_FMT_NV12 | AVPixelFormat::AV_PIX_FMT_P010LE
                ) {
                signature.strides[0] as u64 * u64::from(frame.height())
                    + signature.strides[1] as u64 * u64::from(frame.height().div_ceil(2))
            } else {
                0
            };
            eprintln!(
                "Hardware memory: backend={kind} device={token:016x} coded={}x{} visible={}x{} format={fmt} decoder_pool_w_h_surfaces={:?} export_pool_w_h_surfaces={:?} pitch={:?} raster_floor_bytes={raster_floor} codec_refs_hint={} reorder_hint={} threads={} thread_type={} extra_hw_frames={} output_buffer_refs={refs} decoder_next_frames=1",
                codec.coded_width, codec.coded_height, frame.width(), frame.height(),
                signature.decode, signature.output, signature.strides, codec.refs,
                codec.has_b_frames, codec.thread_count, codec.active_thread_type, codec.extra_hw_frames,
            );
            self.previous = Some(signature);
        }
    }
}

pub const AUDIO_OUTPUT_RATE: u32 = 48_000;
const AUDIO_FRAME_BYTES: usize = 2 * std::mem::size_of::<f32>();
const MAX_AUDIO_FRAME_BYTES: usize = 16 * 1024 * 1024;

fn speed_rate(speed: f64) -> Result<u32, ffmpeg::Error> {
    if !(0.25..=4.0).contains(&speed) {
        return Err(ffmpeg::Error::InvalidData);
    }
    Ok((f64::from(AUDIO_OUTPUT_RATE) / speed).round() as u32)
}

/// Convert decoded audio to packed stereo float PCM at the device's rate.
/// Playback speed changes the number of emitted samples; this changes pitch
/// as well as tempo. The output is reused, and gain is applied in place.
pub struct AudioPcm {
    resampler: ffmpeg::software::resampling::Context,
    output: Vec<u8>,
    virtual_rate: u32,
    gain: f32,
}

impl AudioPcm {
    pub fn new(decoder: &ffmpeg::decoder::Audio) -> Result<Self, ffmpeg::Error> {
        Self::with_rate(decoder, 1.0)
    }

    pub fn with_rate(decoder: &ffmpeg::decoder::Audio, speed: f64) -> Result<Self, ffmpeg::Error> {
        Self::configure(
            decoder.format(),
            decoder.channel_layout(),
            decoder.channels(),
            decoder.rate(),
            speed,
        )
    }

    /// Use decoded frame metadata when the codec reveals its layout/rate
    /// late or switches them midstream.
    pub fn from_frame(frame: &ffmpeg::frame::Audio, speed: f64) -> Result<Self, ffmpeg::Error> {
        Self::configure(
            frame.format(),
            frame.channel_layout(),
            frame.channels(),
            frame.rate(),
            speed,
        )
    }

    fn configure(
        format: ffmpeg::format::Sample,
        mut layout: ffmpeg::ChannelLayout,
        channels: u16,
        rate: u32,
        speed: f64,
    ) -> Result<Self, ffmpeg::Error> {
        if channels == 0 || rate == 0 {
            return Err(ffmpeg::Error::InvalidData);
        }
        if layout.is_empty() {
            layout = ffmpeg::ChannelLayout::default(i32::from(channels));
        }
        let virtual_rate = speed_rate(speed)?;
        Ok(Self {
            resampler: ffmpeg::software::resampling::Context::get(
                format,
                layout,
                rate,
                ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Packed),
                ffmpeg::ChannelLayout::STEREO,
                virtual_rate,
            )?,
            output: Vec::new(),
            virtual_rate,
            gain: 1.0,
        })
    }

    /// Software output volume, in units where 1 is 100%.
    pub fn set_gain(&mut self, gain: f32) {
        self.gain = bounded_gain(gain);
    }

    pub fn media_seconds(&self, pcm_bytes: usize) -> f64 {
        (pcm_bytes / AUDIO_FRAME_BYTES) as f64 / f64::from(self.virtual_rate)
    }

    pub fn convert(&mut self, frame: &ffmpeg::frame::Audio) -> Result<&[u8], ffmpeg::Error> {
        let samples = i32::try_from(frame.samples()).map_err(|_| ffmpeg::Error::InvalidData)?;
        unsafe {
            let data = (*frame.as_ptr()).extended_data;
            if samples > 0 && data.is_null() {
                return Err(ffmpeg::Error::InvalidData);
            }
            self.convert_raw(data.cast(), samples)
        }
    }

    pub fn drain(&mut self) -> Result<&[u8], ffmpeg::Error> {
        unsafe { self.convert_raw(std::ptr::null_mut(), 0) }
    }

    pub(crate) fn buffered(&self, range: std::ops::Range<usize>) -> Option<&[u8]> {
        self.output.get(range)
    }

    pub(crate) fn buffer_capacity(&self) -> usize {
        self.output.capacity()
    }

    unsafe fn convert_raw(
        &mut self,
        input: *mut *const u8,
        samples: i32,
    ) -> Result<&[u8], ffmpeg::Error> {
        let context = self.resampler.as_mut_ptr();
        let required = swr_get_out_samples(context, samples);
        if required < 0 {
            return Err(ffmpeg::Error::from(required));
        }
        let bytes = (required as usize)
            .checked_mul(AUDIO_FRAME_BYTES)
            .filter(|&n| n <= MAX_AUDIO_FRAME_BYTES)
            .ok_or(ffmpeg::Error::InvalidData)?;
        self.output.resize(bytes, 0);
        let mut output = self.output.as_mut_ptr();
        let count = swr_convert(context, &mut output, required, input, samples);
        if count < 0 {
            return Err(ffmpeg::Error::from(count));
        }
        let output = &mut self.output[..count as usize * AUDIO_FRAME_BYTES];
        apply_gain(output, self.gain);
        Ok(output)
    }
}

fn bounded_gain(gain: f32) -> f32 {
    if gain.is_finite() {
        gain.clamp(0.0, 2.0)
    } else {
        0.0
    }
}

fn apply_gain(samples: &mut [u8], gain: f32) {
    if gain == 0.0 {
        samples.fill(0);
    } else if gain != 1.0 {
        for sample in samples.chunks_exact_mut(4) {
            let value = f32::from_ne_bytes([sample[0], sample[1], sample[2], sample[3]]);
            let value = if value.is_finite() {
                (gain * value).clamp(-1.0, 1.0)
            } else {
                0.0
            };
            sample.copy_from_slice(&value.to_ne_bytes());
        }
    }
}

/// Pitch-preserving PCM pipeline. The graph and two AVFrame wrappers are
/// retained across decoded packets; the output is borrowed from FFmpeg.
/// Drop this exact stream graph instead of draining it during seek/restart.
pub struct AtempoPcm {
    _graph: ffmpeg::filter::Graph,
    source: std::ptr::NonNull<AVFilterContext>,
    sink: std::ptr::NonNull<AVFilterContext>,
    feed: ffmpeg::frame::Audio,
    output: ffmpeg::frame::Audio,
    // One filtered output block can be borrowed directly while the actor
    // paces it; the spare wrapper lets us probe for a second block.
    held: ffmpeg::frame::Audio,
    held_bytes: usize,
    #[cfg(test)]
    first_block_ptr: usize,
    input_format: ffmpeg::format::Sample,
    input_layout: ffmpeg::ChannelLayout,
    input_rate: u32,
    next_sample: i64,
    speed: f64,
    gain: f32,
    finished: bool,
}

fn actual_audio_layout(frame: &ffmpeg::frame::Audio) -> ffmpeg::ChannelLayout {
    let layout = frame.channel_layout();
    if layout.is_empty() {
        ffmpeg::ChannelLayout::default(i32::from(frame.channels()))
    } else {
        layout
    }
}

impl AtempoPcm {
    pub fn from_frame(frame: &ffmpeg::frame::Audio, speed: f64) -> Result<Self, ffmpeg::Error> {
        speed_rate(speed)?;
        let rate = frame.rate();
        let layout = actual_audio_layout(frame);
        let format = frame.format();
        if rate == 0
            || frame.channels() == 0
            || layout.is_empty()
            || format == ffmpeg::format::Sample::None
        {
            return Err(ffmpeg::Error::InvalidData);
        }
        let mut graph = ffmpeg::filter::Graph::new();
        unsafe {
            (*graph.as_mut_ptr()).nb_threads = 1;
        }
        let args = format!(
            "time_base=1/{rate}:sample_rate={rate}:sample_fmt={}:channel_layout=0x{:x}",
            format.name(),
            layout.bits()
        );
        graph.add(
            &ffmpeg::filter::find("abuffer").ok_or(ffmpeg::Error::FilterNotFound)?,
            "in",
            &args,
        )?;
        graph.add(
            &ffmpeg::filter::find("abuffersink").ok_or(ffmpeg::Error::FilterNotFound)?,
            "out",
            "",
        )?;
        // Each stage stays inside [0.5, 2.0]; atempo can otherwise skip samples
        // at high rates. Resample the audio to the negotiated 48 kHz first.
        let tempo = if speed < 0.5 {
            format!("atempo=0.5,atempo={:.9}", speed * 2.0)
        } else if speed > 2.0 {
            format!("atempo=2,atempo={:.9}", speed / 2.0)
        } else {
            format!("atempo={speed:.9}")
        };
        let plan = format!("aformat=sample_fmts=flt:sample_rates={AUDIO_OUTPUT_RATE}:channel_layouts=stereo,{tempo}");
        graph.output("in", 0)?.input("out", 0)?.parse(&plan)?;
        graph.validate()?;
        let context = |graph: &mut ffmpeg::filter::Graph, name| -> Result<_, ffmpeg::Error> {
            let mut filter = graph.get(name).ok_or(ffmpeg::Error::FilterNotFound)?;
            std::ptr::NonNull::new(unsafe { filter.as_mut_ptr() })
                .ok_or(ffmpeg::Error::FilterNotFound)
        };
        let source = context(&mut graph, "in")?;
        let sink = context(&mut graph, "out")?;
        Ok(Self {
            _graph: graph,
            source,
            sink,
            feed: ffmpeg::frame::Audio::empty(),
            output: ffmpeg::frame::Audio::empty(),
            held: ffmpeg::frame::Audio::empty(),
            held_bytes: 0,
            #[cfg(test)]
            first_block_ptr: 0,
            input_format: format,
            input_layout: layout,
            input_rate: rate,
            next_sample: 0,
            speed,
            gain: 1.0,
            finished: false,
        })
    }

    pub fn accepts(&self, frame: &ffmpeg::frame::Audio) -> bool {
        self.input_format == frame.format()
            && self.input_rate == frame.rate()
            && self.input_layout == actual_audio_layout(frame)
    }

    pub fn set_gain(&mut self, gain: f32) {
        self.gain = bounded_gain(gain);
    }

    pub fn media_seconds(&self, pcm_bytes: usize) -> f64 {
        (pcm_bytes / AUDIO_FRAME_BYTES) as f64 * self.speed / f64::from(AUDIO_OUTPUT_RATE)
    }

    /// Feed a decoded frame by reference. The wrapper has normalized filter
    /// sample timestamps and does not mutate the decoder's original frame.
    pub fn push(&mut self, frame: &ffmpeg::frame::Audio) -> Result<(), ffmpeg::Error> {
        if self.finished || !self.accepts(frame) {
            return Err(ffmpeg::Error::InvalidData);
        }
        if frame.samples() == 0 {
            return Ok(());
        }
        let end = self
            .next_sample
            .checked_add(i64::try_from(frame.samples()).map_err(|_| ffmpeg::Error::InvalidData)?)
            .ok_or(ffmpeg::Error::InvalidData)?;
        unsafe {
            let feed = self.feed.as_mut_ptr();
            av_frame_unref(feed);
            let result = av_frame_ref(feed, frame.as_ptr());
            if result < 0 {
                return Err(ffmpeg::Error::from(result));
            }
            (*feed).pts = self.next_sample;
            (*feed).time_base = AVRational {
                num: 1,
                den: self.input_rate as i32,
            };
            if frame.channel_layout().is_empty() {
                let input_layout: AVChannelLayout = self.input_layout.into();
                av_channel_layout_uninit(&mut (*feed).ch_layout);
                let result = av_channel_layout_copy(&mut (*feed).ch_layout, &input_layout);
                if result < 0 {
                    return Err(ffmpeg::Error::from(result));
                }
            }
            let result = av_buffersrc_add_frame_flags(self.source.as_ptr(), feed, 0);
            if result < 0 {
                return Err(ffmpeg::Error::from(result));
            }
        }
        self.next_sample = end;
        Ok(())
    }

    /// EOF or an orderly rate transition; seek/track replacement discards stale graphs.
    pub fn finish(&mut self) -> Result<(), ffmpeg::Error> {
        if self.finished {
            return Ok(());
        }
        let result = unsafe { av_buffersrc_close(self.source.as_ptr(), self.next_sample, 0) };
        if result < 0 {
            return Err(ffmpeg::Error::from(result));
        }
        self.finished = true;
        Ok(())
    }

    // Keep the aggregate batch boundary used by the actor. Only actual
    // multi-block output needs concatenation; a single frame stays owned
    // by FFmpeg and is borrowed through the actor's partial-write range.
    pub(crate) fn collect_available(&mut self, fallback:&mut Vec<u8>)->Result<usize,ffmpeg::Error>{
        if self.held_bytes!=0{return Err(ffmpeg::Error::InvalidData);}
        fallback.clear();
        let result=self.collect_available_inner(fallback);
        if result.is_err(){
            self.clear_held();
            unsafe{av_frame_unref(self.output.as_mut_ptr());}
            fallback.clear();
        }
        result
    }
    fn collect_available_inner(&mut self,fallback:&mut Vec<u8>)->Result<usize,ffmpeg::Error>{
        let Some(first)=self.pull()?.map(<[u8]>::len)else{return Ok(0)};
        #[cfg(test)]
        {self.first_block_ptr=unsafe{(*self.output.as_ptr()).data[0] as usize};}
        std::mem::swap(&mut self.held,&mut self.output);
        self.held_bytes=first;
        let Some(second)=self.pull()?.map(<[u8]>::len)else{return Ok(first)};
        // A second block proves concatenation is necessary. Check the
        // existing aggregate cap before either copy; never retain a
        // second owner after copying the first block into fallback.
        checked_pcm_batch(first,second)?;
        fallback.extend_from_slice(self.held_slice().ok_or(ffmpeg::Error::InvalidData)?);
        self.clear_held();
        fallback.extend_from_slice(unsafe{std::slice::from_raw_parts((*self.output.as_ptr()).data[0],second)});
        while let Some(bytes)=self.pull()?{
            checked_pcm_batch(fallback.len(),bytes.len())?;
            fallback.extend_from_slice(bytes);
        }
        Ok(fallback.len())
    }
    fn held_slice(&self)->Option<&[u8]>{
        if self.held_bytes==0{return None}
        unsafe{
            let data=(*self.held.as_ptr()).data[0];
            if data.is_null(){return None}
            Some(std::slice::from_raw_parts(data,self.held_bytes))
        }
    }
    pub(crate) fn buffered<'a>(&'a self,fallback:&'a [u8],range:std::ops::Range<usize>)->Option<&'a [u8]>{
        if self.held_bytes!=0 {self.held_slice()?.get(range)} else {fallback.get(range)}
    }
    pub(crate) fn clear_held(&mut self){
        if self.held_bytes!=0{
            unsafe{av_frame_unref(self.held.as_mut_ptr());}
            self.held_bytes=0;
        }
    }
    /// Pull all available blocks after each push before receiving another packet.
    pub fn pull(&mut self) -> Result<Option<&[u8]>, ffmpeg::Error> {
        unsafe {
            let output = self.output.as_mut_ptr();
            av_frame_unref(output);
            let result = av_buffersink_get_frame(self.sink.as_ptr(), output);
            if result < 0 {
                return match ffmpeg::Error::from(result) {
                    ffmpeg::Error::Eof => Ok(None),
                    ffmpeg::Error::Other { errno } if errno == ffmpeg::error::EAGAIN => Ok(None),
                    error => Err(error),
                };
            }
            let bytes = self
                .output
                .samples()
                .checked_mul(AUDIO_FRAME_BYTES)
                .filter(|&n| n != 0 && n <= MAX_AUDIO_FRAME_BYTES)
                .ok_or(ffmpeg::Error::InvalidData)?;
            if self.output.format()
                != ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Packed)
                || self.output.channels() != 2
                || self.output.rate() != AUDIO_OUTPUT_RATE
                || (*output).linesize[0] < 0
                || bytes > (*output).linesize[0] as usize
                || (*output).data[0].is_null()
            {
                return Err(ffmpeg::Error::InvalidData);
            }
            if self.gain != 1.0 {
                let result = av_frame_make_writable(output);
                if result < 0 {
                    return Err(ffmpeg::Error::from(result));
                }
                apply_gain(
                    std::slice::from_raw_parts_mut((*output).data[0], bytes),
                    self.gain,
                );
            }
            Ok(Some(std::slice::from_raw_parts((*output).data[0], bytes)))
        }
    }
}

fn checked_pcm_batch(current:usize,next:usize)->Result<(),ffmpeg::Error>{
    if current.checked_add(next).is_some_and(|n|n<=MAX_AUDIO_FRAME_BYTES){Ok(())}
    else{Err(ffmpeg::Error::InvalidData)}
}

#[repr(C)]
pub(crate) struct PulseSampleSpec {
    pub(crate) format: i32,
    pub(crate) rate: u32,
    pub(crate) channels: u8,
}

#[repr(C)]
pub(crate) struct PulseBufferAttr {
    pub(crate) maxlength: u32,
    pub(crate) tlength: u32,
    pub(crate) prebuf: u32,
    pub(crate) minreq: u32,
    pub(crate) fragsize: u32,
}

/// Audio-master clock. Device latency is wall time, so scale it by the
/// active media rate. A paused anchor never advances or observes new latency.
pub struct PlaybackClock {
    audio_end: Option<f64>,
    origin: Option<(std::time::Instant, f64)>,
    rate: f64,
    paused: Option<f64>,
}

impl Default for PlaybackClock {
    fn default() -> Self {
        Self {
            audio_end: None,
            origin: None,
            rate: 1.0,
            paused: None,
        }
    }
}

impl PlaybackClock {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn start_at(&mut self, position: f64) {
        let position = if position.is_finite() { position } else { 0.0 };
        self.audio_end = None;
        self.origin = Some((std::time::Instant::now(), position));
        if self.paused.is_some() {
            self.paused = Some(position);
        }
    }

    pub fn set_paused(&mut self, paused: bool, pts: f64, latency_us: Option<u64>) -> f64 {
        let position = self.position(pts, latency_us);
        if paused != self.paused.is_some() {
            self.paused = paused.then_some(position);
            self.start_at(position);
        }
        position
    }

    pub fn set_rate(
        &mut self,
        rate: f64,
        pts: f64,
        latency_us: Option<u64>,
    ) -> Result<(), ffmpeg::Error> {
        speed_rate(rate)?;
        if rate != self.rate {
            let position = self.position(pts, latency_us);
            self.rate = rate;
            self.start_at(position);
        }
        Ok(())
    }

    pub fn clear_audio(&mut self) {
        self.audio_end = None;
    }

    pub fn audio_written(&mut self, end: f64) {
        if self.paused.is_none() && end.is_finite() {
            self.audio_end = Some(end);
        }
    }

    pub fn position(&mut self, video_pts: f64, latency_us: Option<u64>) -> f64 {
        if let Some(paused) = self.paused {
            return paused;
        }
        let now = std::time::Instant::now();
        if let (Some(end), Some(latency)) = (self.audio_end, latency_us) {
            let position = end - latency as f64 * self.rate / 1_000_000.0;
            self.origin = Some((now, position));
            return position;
        }
        let (start, pts) = self.origin.get_or_insert_with(|| {
            (
                now,
                if video_pts.is_finite() {
                    video_pts
                } else {
                    0.0
                },
            )
        });
        *pts + now.saturating_duration_since(*start).as_secs_f64() * self.rate
    }

    /// Seconds of wall time to present media PTS at the active speed.
    pub fn delay(&mut self, pts: f64, latency_us: Option<u64>) -> f64 {
        (pts - self.position(pts, latency_us)) / self.rate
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
    pub(crate) device_ref: *mut AVBufferRef,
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
            let device = hw.device_ctx.as_ref()?;
            if hw.device_ref.is_null() || device.hwctx.is_null() {
                return None;
            }
            let context = *device.hwctx.cast::<*mut std::ffi::c_void>();
            if context.is_null() {
                return None;
            }
            Some(Self {
                context,
                device_ref: hw.device_ref,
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

/// One FFmpeg subtitle cue. Qt owns text layout. Bitmap codecs provide only
/// the nontransparent source rectangle, never a display-sized overlay.
#[derive(Debug)]
pub struct SubtitleCue {
    pub start: f64,
    pub end: f64,
    pub text: String,
    pub bitmaps: Vec<SubtitleBitmap>,
    pub(crate) ass_events: Vec<String>,
}

#[derive(Debug)]
pub struct SubtitleBitmap {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub source_width: u32,
    pub source_height: u32,
    pub rgba: Vec<u8>,
}

pub struct SubtitleDecoder {
    decoder: ffmpeg::decoder::Subtitle,
    time_base: ffmpeg::Rational,
    native_ass: bool,
    ass_header: Option<Vec<u8>>,
}

struct OwnedSubtitle(ffmpeg::Subtitle);
impl Drop for OwnedSubtitle {
    fn drop(&mut self) {
        unsafe {
            avsubtitle_free(self.0.as_mut_ptr());
        }
    }
}

impl SubtitleDecoder {
    pub fn new(
        parameters: ffmpeg::codec::Parameters,
        time_base: ffmpeg::Rational,
    ) -> Result<Self, ffmpeg::Error> {
        let native_ass = parameters.id() == ffmpeg::codec::Id::ASS;
        let mut context = ffmpeg::codec::context::Context::from_parameters(parameters)?;
        unsafe {
            (*context.as_mut_ptr()).pkt_timebase = time_base.into();
        }
        let decoder = context.decoder().subtitle()?;
        // FFmpeg provides the actual script header (not the generated ASS
        // header from SRT/text decoders). Keep only bounded owned bytes.
        let ass_header = if native_ass {
            unsafe {
                let ctx = &*decoder.as_ptr();
                let copy=|data:*const u8,size:i32|->Option<Vec<u8>>{
                    let size=usize::try_from(size).ok().filter(|n| *n>0 && *n<=256*1024)?;
                    if data.is_null(){return None;}
                    let data=std::slice::from_raw_parts(data,size);
                    let end=data.iter().rposition(|&b|b!=0).map_or(0,|i|i+1);
                    let data=&data[..end];
                    if data.is_empty()||data.contains(&0){return None;}
                    let mut owned=Vec::new();owned.try_reserve_exact(data.len()).ok()?;
                    owned.extend_from_slice(data);Some(owned)
                };
                copy(ctx.subtitle_header,ctx.subtitle_header_size)
                    .or_else(||copy(ctx.extradata,ctx.extradata_size))
            }
        } else { None };
        Ok(Self { decoder, time_base, native_ass: ass_header.is_some(), ass_header })
    }

    pub(crate) fn take_ass_header(&mut self) -> Option<Vec<u8>> { self.ass_header.take() }

    pub fn flush(&mut self) {
        self.decoder.flush();
    }

    pub fn decode(
        &mut self,
        packet: &ffmpeg::Packet,
    ) -> Result<Option<SubtitleCue>, ffmpeg::Error> {
        let mut decoded = OwnedSubtitle(ffmpeg::Subtitle::new());
        decoded.0.set_pts(None);
        if !self.decoder.decode(packet, &mut decoded.0)? {
            return Ok(None);
        }
        let seconds = f64::from(self.time_base);
        let Some(base) = decoded
            .0
            .pts()
            .map(|pts| pts as f64 / f64::from(AV_TIME_BASE))
            .or_else(|| {
                packet
                    .pts()
                    .or_else(|| packet.dts())
                    .map(|stamp| stamp as f64 * seconds)
            })
            .filter(|value| value.is_finite())
        else {
            return Ok(None);
        };
        let start = base + f64::from(decoded.0.start()) / 1000.0;
        let duration = packet.duration() as f64 * seconds;
        let end = if decoded.0.end() > decoded.0.start() && decoded.0.end() != u32::MAX {
            base + f64::from(decoded.0.end()) / 1000.0
        } else if duration.is_finite() && base + duration > start {
            base + duration
        } else {
            // Some embedded text tracks omit duration; don't leave captions stuck.
            start + 5.0
        };
        let (width, height) = unsafe {
            let context = &*self.decoder.as_ptr();
            (context.width.max(0) as u32, context.height.max(0) as u32)
        };
        let cue=decode_subtitle_rects(&decoded.0,start,end,width,height,self.native_ass);
        if cue.text.trim().is_empty() && cue.bitmaps.is_empty() && cue.ass_events.is_empty() {
            Ok(None)
        } else {
            Ok(Some(cue))
        }
    }
}

fn decode_subtitle_rects(decoded:&ffmpeg::Subtitle,start:f64,end:f64,width:u32,height:u32,native_ass:bool)->SubtitleCue {
    let mut cue = SubtitleCue {
        start,
        end,
        text: String::new(),
        bitmaps: Vec::new(),
        ass_events: Vec::new(),
    };
    let mut ass_budget = MAX_CAPTION_BYTES;
    let rects=decoded.rects();
    let truncated=rects.len()>64;
    let mut ass_complete = native_ass && !truncated;
    let mut bitmap_budget = MAX_SUBTITLE_BITMAP_BYTES;
    for rect in rects.take(64) {
        let raw = unsafe { &*rect.as_ptr() };
        match rect {
            ffmpeg::codec::subtitle::Rect::Text(_) if !raw.text.is_null() => {
                ass_complete=false;
                append_caption(
                    &mut cue.text,
                    &unsafe { std::ffi::CStr::from_ptr(raw.text) }.to_string_lossy(),
                );
            }
            ffmpeg::codec::subtitle::Rect::Ass(_) if !raw.ass.is_null() => {
                let raw_ass = unsafe { std::ffi::CStr::from_ptr(raw.ass) };
                let ass = raw_ass.to_string_lossy();
                if let Some(text) = ass_text(&ass) {
                    append_caption(&mut cue.text, &text);
                }
                // Native FFmpeg ASS rectangles use Matroska chunk
                // records with ReadOrder, Layer and Style. Retain exact
                // valid UTF-8 only, never rewrite authored style bytes.
                if ass_complete {
                    let event=raw_ass.to_str().ok().filter(|event|event.len()<=ass_budget
                        && ass::valid_chunk(event));
                    let mut owned=String::new();
                    if let Some(event)=event.filter(|event|owned.try_reserve_exact(event.len()).is_ok()) {
                        owned.push_str(event);ass_budget-=event.len();cue.ass_events.push(owned);
                    }else{ass_complete=false;}
                }
            }
            ffmpeg::codec::subtitle::Rect::Bitmap(_) => {
                ass_complete=false;
                if let Some(bitmap) =
                    unsafe { cropped_subtitle_bitmap(raw, width, height, bitmap_budget) }
                {
                    bitmap_budget -= bitmap.rgba.len();
                    cue.bitmaps.push(bitmap);
                }
            }
            _ => {ass_complete=false;}
        }
    }
    // Never render only part of a mixed or over-budget native cue.
    // The already decoded text is its truthful fallback.
    if !ass_complete {cue.ass_events.clear();}
    if native_ass&&truncated {append_caption(&mut cue.text,"…");}
    cue
}

const MAX_CAPTION_BYTES: usize = 64 * 1024;
const MAX_SUBTITLE_BITMAP_BYTES: usize = 16 * 1024 * 1024;

fn append_caption(dest: &mut String, text: &str) {
    let text = text.trim();
    let separator = usize::from(!dest.is_empty());
    let left = MAX_CAPTION_BYTES.saturating_sub(dest.len() + separator);
    if text.is_empty() || left == 0 {
        return;
    }
    if separator != 0 {
        dest.push('\n');
    }
    let at = text.floor_char_boundary(text.len().min(left));
    dest.push_str(&text[..at]);
}

/// FFmpeg text decoders normally expose plain ASS event records. Keep the
/// text and line breaks, skip style/drawing commands; Qt lays out the result.
fn ass_text(record: &str) -> Option<String> {
    let event = if let Some(dialogue) = record.strip_prefix("Dialogue:") {
        dialogue.trim_start().splitn(10, ',').nth(9)?
    } else {
        record.splitn(9, ',').nth(8)?
    };
    let mut result = String::new();
    let mut rest = &event[..event.floor_char_boundary(event.len().min(MAX_CAPTION_BYTES))];
    let mut drawing = false;
    while let Some(first) = rest.chars().next() {
        if rest.starts_with("{\\") {
            if let Some(end) = rest.find('}') {
                for command in rest[2..end].split('\\') {
                    if let Some(mode) = command.strip_prefix('p') {
                        if let Some(first) = mode.as_bytes().first().filter(|b| b.is_ascii_digit())
                        {
                            drawing = *first != b'0';
                        }
                    }
                }
                rest = &rest[end + 1..];
                continue;
            }
        }
        if first == '\\' {
            if let Some(code) = rest.as_bytes().get(1) {
                let replacement = match code {
                    b'n' | b'N' => Some('\n'),
                    b'h' => Some('\u{00a0}'),
                    _ => None,
                };
                if let Some(replacement) = replacement {
                    if !drawing {
                        result.push(replacement);
                    }
                    rest = &rest[2..];
                    continue;
                }
            }
        }
        if !drawing {
            result.push(first);
        }
        rest = &rest[first.len_utf8()..];
    }
    Some(result)
}

/// FFmpeg palette entries are native-endian ARGB. Copy only the bounding
/// rectangle of nontransparent pixels; retain no FFmpeg pointer after decode.
unsafe fn cropped_subtitle_bitmap(
    rect: &AVSubtitleRect,
    source_width: u32,
    source_height: u32,
    budget: usize,
) -> Option<SubtitleBitmap> {
    let width = usize::try_from(rect.w).ok()?;
    let height = usize::try_from(rect.h).ok()?;
    let stride = usize::try_from(rect.linesize[0]).ok()?;
    let colors = usize::try_from(rect.nb_colors).ok()?;
    if width == 0
        || height == 0
        || stride < width
        || !(1..=256).contains(&colors)
        || rect.data[0].is_null()
        || rect.data[1].is_null()
        || stride.checked_mul(height)? > MAX_SUBTITLE_BITMAP_BYTES
    {
        return None;
    }
    let indexed = std::slice::from_raw_parts(
        rect.data[0],
        (height - 1).checked_mul(stride)?.checked_add(width)?,
    );
    let palette = std::slice::from_raw_parts(rect.data[1], colors * 4);
    let pixel = |index: u8| -> [u8; 4] {
        let p = index as usize * 4;
        match palette.get(p..p + 4) {
            Some(c) => {
                let argb = u32::from_ne_bytes([c[0], c[1], c[2], c[3]]);
                [
                    (argb >> 16) as u8,
                    (argb >> 8) as u8,
                    argb as u8,
                    (argb >> 24) as u8,
                ]
            }
            None => [0; 4],
        }
    };
    let (mut x0, mut y0, mut x1, mut y1) = (width, height, 0, 0);
    for y in 0..height {
        for (x, &index) in indexed[y * stride..y * stride + width].iter().enumerate() {
            if pixel(index)[3] != 0 {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x + 1);
                y1 = y1.max(y + 1);
            }
        }
    }
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let bytes = (x1 - x0).checked_mul(y1 - y0)?.checked_mul(4)?;
    if bytes > budget {
        return None;
    }
    let mut rgba = Vec::with_capacity(bytes);
    for y in y0..y1 {
        for &index in &indexed[y * stride + x0..y * stride + x1] {
            rgba.extend_from_slice(&pixel(index));
        }
    }
    Some(SubtitleBitmap {
        x: rect.x.checked_add(i32::try_from(x0).ok()?)?,
        y: rect.y.checked_add(i32::try_from(y0).ok()?)?,
        width: (x1 - x0) as u32,
        height: (y1 - y0) as u32,
        source_width,
        source_height,
        rgba,
    })
}

#[cfg(test)]
mod native_tests {
    use super::*;

    #[test]
    fn atempo_borrowed_single_and_bounded_multi_match_reference_pcm(){
        ffmpeg::init().unwrap();
        let mut totals=[0usize;3];let mut old_bytes=0usize;let mut copied=0usize;
        let mut alloc_old=[0usize;3];let mut alloc_new=[0usize;3];
        let mut retained_max=0usize;let mut copy_capacity_max=0usize;
        for count in [441usize,2048,8192]{
            for speed in [0.25,0.5,0.75,1.25,2.,4.]{
                let format=ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Packed);
                let mut frame=ffmpeg::frame::Audio::new(format,count,ffmpeg::ChannelLayout::MONO);
                frame.set_rate(44_100);
                let mut old=AtempoPcm::from_frame(&frame,speed).unwrap();
                let mut new=AtempoPcm::from_frame(&frame,speed).unwrap();
                let (mut reference,mut fallback)=(Vec::new(),Vec::new());
                let mut cases=[0usize;3];let mut route_old=0;let mut route_copied=0;
                for block in 0..=24{
                    let gain=[1.,0.4,1.5,0.][block%4];
                    old.set_gain(gain);new.set_gain(gain);
                    if block==24{old.finish().unwrap();new.finish().unwrap();}
                    else{
                        for (i,word) in frame.data_mut(0)[..count*4].chunks_exact_mut(4).enumerate(){
                            let at=(block*count+i) as f64/44_100.;
                            let sample=0.3*(at*440.*std::f64::consts::TAU).sin()
                                +0.1*(at*631.*std::f64::consts::TAU).sin();
                            word.copy_from_slice(&(sample as f32).to_ne_bytes());
                        }
                        old.push(&frame).unwrap();new.push(&frame).unwrap();
                    }
                    reference.clear();let mut blocks=0;
                    let a=crate::test_alloc::measure(||{
                        while let Some(bytes)=old.pull().unwrap(){
                            checked_pcm_batch(reference.len(),bytes.len()).unwrap();
                            reference.extend_from_slice(bytes);blocks+=1;
                        }
                    });
                    let mut len=0;
                    let b=crate::test_alloc::measure(||{len=new.collect_available(&mut fallback).unwrap();});
                    for i in 0..3{alloc_old[i]+=a[i];alloc_new[i]+=b[i];}
                    assert_eq!(len,reference.len(),"count={count} speed={speed} block={block}");
                    assert_eq!(new.buffered(&fallback,0..len),Some(reference.as_slice()),
                        "actual PCM mismatch count={count} speed={speed} block={block}");
                    assert_eq!(len%AUDIO_FRAME_BYTES,0);
                    // A pace-limited actor only advances this byte range; the
                    // remainder keeps the exact pre-gain sample bytes.
                    if len!=0{
                        let first_end=(len/AUDIO_FRAME_BYTES/2)*AUDIO_FRAME_BYTES;
                        assert_eq!(new.buffered(&fallback,0..first_end),Some(&reference[..first_end]));
                        assert_eq!(new.buffered(&fallback,first_end..len),Some(&reference[first_end..]));
                        assert!(new.buffered(&fallback,len..len+1).is_none());
                    }
                    let class=blocks.min(2);cases[class]+=1;totals[class]+=1;
                    old_bytes+=len;route_old+=len;
                    if blocks==1{
                        assert_eq!(new.held_bytes,len);
                        assert_eq!(new.buffered(&fallback,0..len).unwrap().as_ptr() as usize,new.first_block_ptr);
                        assert!(fallback.is_empty());
                        assert_eq!(b,[0,0,0],"single-frame borrow must not allocate in Rust");
                        assert!(new.collect_available(&mut fallback).is_err(),"pending frame must not be overwritten");
                        assert_eq!(new.buffered(&fallback,0..len),Some(reference.as_slice()));
                        retained_max=retained_max.max(len);
                    }else{
                        assert_eq!(new.held_bytes,0);
                        assert_eq!(fallback.len(),len);
                        copied+=len;route_copied+=len;
                    }
                    copy_capacity_max=copy_capacity_max.max(fallback.capacity());
                    // Includes full acceptance and stale/seek discard: once
                    // the actor drops the range, no FFmpeg frame remains held.
                    new.clear_held();
                    assert!(new.held_slice().is_none());
                    assert!(unsafe{(*new.held.as_ptr()).data[0]}.is_null());
                }
                println!("ATEMPO_BORROW_ROUTE count={count} speed={speed} zero={} single={} multi={} old_copy_bytes={route_old} new_copy_bytes={route_copied}",cases[0],cases[1],cases[2]);
            }
        }
        assert!(totals.iter().all(|&n|n>0),"must exercise no-output/single/multi: {totals:?}");
        assert!(copied<old_bytes);
        assert!(checked_pcm_batch(MAX_AUDIO_FRAME_BYTES-8,8).is_ok());
        assert!(checked_pcm_batch(MAX_AUDIO_FRAME_BYTES,8).is_err());
        assert!(checked_pcm_batch(usize::MAX,8).is_err());
        println!("ATEMPO_BORROW_TOTAL cases={totals:?} old_copy_bytes={old_bytes} new_copy_bytes={copied} old_rust_alloc={alloc_old:?} new_rust_alloc={alloc_new:?} max_held_bytes={retained_max} max_fallback_capacity={copy_capacity_max}");
    }

    #[test]
    fn atempo_changes_duration_without_changing_pitch() {
        ffmpeg::init().unwrap();
        let input_rate = 44_100;
        let format = ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Packed);
        let mut frame = ffmpeg::frame::Audio::new(format, 441, ffmpeg::ChannelLayout::MONO);
        frame.set_rate(input_rate);
        for speed in [0.25, 0.5, 2.0, 4.0] {
            let mut pcm = AtempoPcm::from_frame(&frame, speed).unwrap();
            let mut output = Vec::new();
            let mut capture = |pcm: &mut AtempoPcm| {
                while let Some(bytes) = pcm.pull().unwrap() {
                    output.extend(bytes.chunks_exact(AUDIO_FRAME_BYTES).map(|f| {
                        let left = f32::from_ne_bytes(f[..4].try_into().unwrap());
                        let right = f32::from_ne_bytes(f[4..].try_into().unwrap());
                        assert!(left.is_finite() && (left - right).abs() < 0.000_01);
                        left
                    }));
                }
            };
            for block in 0..200 {
                for (i, word) in frame.data_mut(0)[..441 * 4].chunks_exact_mut(4).enumerate() {
                    let phase = (block * 441 + i) as f64 * 440.0 * std::f64::consts::TAU
                        / f64::from(input_rate);
                    word.copy_from_slice(&(0.4 * phase.sin() as f32).to_ne_bytes());
                }
                pcm.push(&frame).unwrap();
                capture(&mut pcm);
            }
            pcm.finish().unwrap();
            capture(&mut pcm);
            let samples = output.len();
            let media_duration = pcm.media_seconds(samples * AUDIO_FRAME_BYTES);
            assert!(
                (media_duration - 2.0).abs() < 0.15,
                "speed={speed}, duration={media_duration}"
            );
            let steady = &output[samples / 8..samples * 7 / 8];
            let crossings = steady
                .windows(2)
                .filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0)
                .count();
            let hz = crossings as f64 * f64::from(AUDIO_OUTPUT_RATE) / (steady.len() - 1) as f64;
            assert!((hz - 440.0).abs() < 6.0, "speed={speed}, pitch={hz}");
            assert!(pcm.push(&frame).is_err());
        }
    }

    #[test]
    #[ignore = "requires MYVID_TEST_NV12 and MYVID_TEST_P010 two-second fixtures"]
    fn software_decode_seek_and_pixels_at_both_depths() {
        ffmpeg::init().unwrap();
        for (var, format) in [
            ("MYVID_TEST_NV12", ffmpeg::format::Pixel::YUV420P),
            ("MYVID_TEST_P010", ffmpeg::format::Pixel::YUV420P10LE),
        ] {
            let mut input = ffmpeg::format::input(&std::env::var(var).unwrap()).unwrap();
            let stream = input.streams().best(ffmpeg::media::Type::Video).unwrap();
            let index = stream.index();
            let time_base = f64::from(stream.time_base());
            let (mut decoder, backend) = open_decoder(stream.parameters(), "software").unwrap();
            assert_eq!(backend, "software");
            let mut frame = ffmpeg::frame::Video::empty();
            let mut rgba = ffmpeg::frame::Video::empty();
            let mut scaler = None;
            let mut next = |input: &mut ffmpeg::format::context::Input,
                            decoder: &mut ffmpeg::decoder::Video| {
                loop {
                    match decoder.receive_frame(&mut frame) {
                        Ok(()) => break,
                        Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::error::EAGAIN => {}
                        Err(err) => panic!("receive {err}"),
                    };
                    let (_, packet) = input
                        .packets()
                        .find(|(stream, _)| stream.index() == index)
                        .unwrap();
                    decoder.send_packet(&packet).unwrap();
                }
                assert_eq!(frame.format(), format);
                let scaler = scaler.get_or_insert_with(|| {
                    ffmpeg::software::scaling::Context::get(
                        format,
                        frame.width(),
                        frame.height(),
                        ffmpeg::format::Pixel::RGBA,
                        frame.width(),
                        frame.height(),
                        ffmpeg::software::scaling::Flags::BILINEAR,
                    )
                    .unwrap()
                });
                scaler.run(&frame, &mut rgba).unwrap();
                let mut rgb =
                    Vec::with_capacity(rgba.width() as usize * rgba.height() as usize * 4);
                for line in rgba
                    .data(0)
                    .chunks_exact(rgba.stride(0))
                    .take(rgba.height() as usize)
                {
                    rgb.extend_from_slice(&line[..rgba.width() as usize * 4]);
                }
                assert!(rgb.chunks_exact(4).all(|p| p[3] == 255));
                assert!(rgb.chunks_exact(4).any(|p| p[0] < 35));
                assert!(rgb.chunks_exact(4).any(|p| p[0] > 200));
                (frame.timestamp().unwrap() as f64 * time_base, rgb)
            };
            let (first_pts, first) = next(&mut input, &mut decoder);
            assert!(first_pts.abs() < 0.001);
            input.seek(1_000_000, ..).unwrap();
            decoder.flush();
            loop {
                let (pts, rgb) = next(&mut input, &mut decoder);
                if pts >= 0.999 {
                    assert!(pts < 1.05);
                    assert_ne!(first, rgb);
                    break;
                }
            }
            input.seek(0, ..).unwrap();
            decoder.flush();
            let (again_pts, again) = next(&mut input, &mut decoder);
            assert!(again_pts.abs() < 0.001);
            assert_eq!(first, again);
        }
    }

    #[test]
    fn subtitle_crop_preserves_palette_and_canvas_coordinates() {
        let mut rect: AVSubtitleRect = unsafe { std::mem::zeroed() };
        let mut indices = [0_u8; 24];
        let mut palette = [0_u32, 0x80402010, 0xff123456];
        indices[7] = 1;
        indices[8] = 2;
        indices[13] = 9; // Outside the palette: transparent.
        indices[14] = 2;
        rect.x = -2;
        rect.y = 20;
        rect.w = 4;
        rect.h = 4;
        rect.linesize[0] = 6;
        rect.nb_colors = palette.len() as i32;
        rect.data[0] = indices.as_mut_ptr();
        rect.data[1] = palette.as_mut_ptr().cast();
        let bitmap = unsafe { cropped_subtitle_bitmap(&rect, 720, 480, 16) }.unwrap();
        assert_eq!(
            (bitmap.x, bitmap.y, bitmap.width, bitmap.height),
            (-1, 21, 2, 2)
        );
        assert_eq!((bitmap.source_width, bitmap.source_height), (720, 480));
        assert_eq!(
            bitmap.rgba,
            [0x40, 0x20, 0x10, 0x80, 0x12, 0x34, 0x56, 0xff, 0, 0, 0, 0, 0x12, 0x34, 0x56, 0xff]
        );
        assert!(unsafe { cropped_subtitle_bitmap(&rect, 720, 480, 15) }.is_none());
        assert_eq!(
            ass_text("0,0,Default,,0,0,0,,{\\i1}Hello\\N{\\p1}discard{\\p0}world").unwrap(),
            "Hello\nworld"
        );
    }
}


#[cfg(test)]
mod software_worker_tests {
    use super::*;
    use ffmpeg::codec::Id;
    #[test]
    fn physical_core_test_refuses_smt_only_and_invalid_topology() {
        let smt = cpu_ranges("4-5").unwrap();
        assert!(!has_core_outside_siblings(&smt, &smt));
        assert!(has_core_outside_siblings(&cpu_ranges("4-7").unwrap(), &smt));
        assert!(has_core_outside_siblings(
            &cpu_ranges("0-8").unwrap(), &cpu_ranges("0,8").unwrap()
        ));
        assert!(!has_core_outside_siblings(&cpu_ranges("2-3").unwrap(), &smt));
        assert!(cpu_ranges("4-6,5-7").is_none());
        assert!(cpu_ranges("4-").is_none());
    }

    #[test]
    fn frame_worker_budget_is_bounded_and_requires_a_measured_pipeline() {
        assert_eq!(software_worker_budget(Id::H264, 1920, 1080, 60.0, 2, true, true), 2);
        assert_eq!(software_worker_budget(Id::H264, 1920, 1080, 24000.0 / 1001.0, 2, true, true), 2);
        assert_eq!(software_worker_budget(Id::H264, 1920, 1080, 24.0, 2, true, true), 2);
        assert_eq!(software_worker_budget(Id::HEVC, 1080, 1920, 24.0, 32, true, true), 2);
        for (codec, w, h, fps, cores, available, layout) in [
            (Id::H264, 1920, 1080, 60.0, 1, true, true),
            (Id::HEVC, 1920, 1080, 60.0, 16, false, true),
            (Id::H264, 1920, 1080, 22.0, 16, true, true),
            (Id::HEVC, 3840, 2160, 60.0, 16, true, true),
            (Id::H264, 1280, 720, 60.0, 16, true, true),
            (Id::HEVC, 1920, 1080, f64::NAN, 16, true, true),
            (Id::HEVC, 1920, 1080, 0.0, 16, true, true),
            (Id::H264, 1920, -1080, 60.0, 16, true, true),
            (Id::VP9, 1920, 1080, 60.0, 16, true, true),
            (Id::H264, 1920, 1080, 60.0, 16, true, false),
        ] {
            assert_eq!(software_worker_budget(codec, w, h, fps, cores, available, layout), 1);
        }
    }
}

#[cfg(test)]
mod authored_ass_rect_admission_tests {
    use super::*;
    use ffmpeg::codec::subtitle::{RectMut,Type};

    fn rects(events:impl IntoIterator<Item=String>)->OwnedSubtitle {
        let mut decoded=OwnedSubtitle(ffmpeg::Subtitle::new());
        for event in events {
            let RectMut::Ass(mut rect)=decoded.0.add_rect(Type::Ass) else {panic!("ASS rectangle")};
            rect.set(&event);
        }
        decoded
    }

    #[test]
    fn malformed_and_overlimit_native_rects_keep_only_truthful_plain_fallback() {
        let mixed=rects(["0,0,Default,,0,0,0,,Valid".into(),
            "1,not-a-layer,Larger,,0,0,0,,Malformed fallback".into()]);
        let cue=decode_subtitle_rects(&mixed.0,0.,2.,640,360,true);
        assert_eq!(cue.text,"Valid\nMalformed fallback");
        assert!(cue.ass_events.is_empty(),"never claim partial authored receipt");
        let make=|n|rects((0..n).map(|i|format!("{i},0,Default,,0,0,0,,Line {i}")));
        let exactly=make(64);
        let cue=decode_subtitle_rects(&exactly.0,0.,2.,640,360,true);
        assert_eq!(cue.ass_events.len(),64);
        assert!(cue.text.ends_with("Line 63"));
        let over=make(65);
        let cue=decode_subtitle_rects(&over.0,0.,2.,640,360,true);
        assert!(cue.ass_events.is_empty(),"65th native rectangle must not be silently lost");
        assert!(cue.text.starts_with("Line 0\n"));assert!(cue.text.ends_with("Line 63\n…"));
        let drawing=rects([r"0,0,Default,,0,0,0,,{\p1}m 0 0 l 10 10".into()]);
        let cue=decode_subtitle_rects(&drawing.0,0.,2.,640,360,true);
        assert!(cue.text.is_empty());assert_eq!(cue.ass_events.len(),1,
            "valid authored drawing is not falsely classified as malformed");
    }
}
