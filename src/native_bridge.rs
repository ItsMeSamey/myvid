#[path = "native_bridge/cpu_planes.rs"]
mod cpu_planes;
#[path = "native_bridge/vaapi_dma.rs"]
mod vaapi_dma;

use crate::cuda_gl::CudaGl;
use crate::native::{open_decoder, CudaPlanes};
use ffmpeg_next as ffmpeg;
use std::ffi::{c_char, c_void, CStr};
pub struct NativeVideo {
    input: ffmpeg::format::context::Input,
    decoder: ffmpeg::decoder::Video,
    frame: ffmpeg::frame::Video,
    stream: usize,
    time_base: ffmpeg::Rational,
    eof: bool,
    registered: Option<crate::cuda_gl::Registered>,
    textures: [u32; 2],
    context: *mut c_void,
}
#[repr(C)]
pub struct NativeFrameInfo {
    pub width: u32,
    pub height: u32,
    pub ten_bit: u32,
    pub pts: f64,
    pub context: *mut c_void,
}
#[no_mangle]
pub unsafe extern "C" fn my_native_open(path: *const c_char) -> *mut NativeVideo {
    let open = || -> Result<NativeVideo, ffmpeg::Error> {
        ffmpeg::init()?;
        let input = ffmpeg::format::input(
            CStr::from_ptr(path)
                .to_str()
                .map_err(|_| ffmpeg::Error::InvalidData)?,
        )?;
        let stream = input
            .streams()
            .best(ffmpeg::media::Type::Video)
            .ok_or(ffmpeg::Error::StreamNotFound)?;
        let index = stream.index();
        let time_base = stream.time_base();
        let (decoder, _) = open_decoder(stream.parameters(), "cuda")?;
        Ok(NativeVideo {
            input,
            decoder,
            frame: ffmpeg::frame::Video::empty(),
            stream: index,
            time_base,
            eof: false,
            registered: None,
            textures: [0; 2],
            context: std::ptr::null_mut(),
        })
    };
    match open() {
        Ok(v) => Box::into_raw(Box::new(v)),
        Err(e) => {
            eprintln!("native open: {e}");
            std::ptr::null_mut()
        }
    }
}
#[no_mangle]
pub unsafe extern "C" fn my_native_next(v: *mut NativeVideo, info: *mut NativeFrameInfo) -> i32 {
    let v = &mut *v;
    loop {
        match v.decoder.receive_frame(&mut v.frame) {
            Ok(()) => {
                let Some(p) = CudaPlanes::from_frame(&v.frame) else {
                    return -1;
                };
                *info = NativeFrameInfo {
                    width: p.width,
                    height: p.height,
                    ten_bit: p.ten_bit as u32,
                    pts: v.frame.timestamp().unwrap_or(0) as f64 * f64::from(v.time_base),
                    context: p.context,
                };
                return 1;
            }
            Err(ffmpeg::Error::Eof) => return 0,
            Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::error::EAGAIN => {}
            Err(_) => return -1,
        }
        if v.eof {
            return 0;
        }
        if let Some((_, packet)) = v.input.packets().find(|(s, _)| s.index() == v.stream) {
            if v.decoder.send_packet(&packet).is_err() {
                return -1;
            }
        } else {
            v.eof = true;
            if v.decoder.send_eof().is_err() {
                return -1;
            }
        }
    }
}
#[no_mangle]
pub unsafe extern "C" fn my_native_seek(v: *mut NativeVideo, seconds: f64) -> i32 {
    let v = &mut *v;
    if !seconds.is_finite() || seconds < 0.0 {
        return -1;
    }
    if v.input.seek((seconds * 1_000_000.0) as i64, ..).is_err() {
        return -1;
    }
    v.decoder.flush();
    ffmpeg::ffi::av_frame_unref(v.frame.as_mut_ptr());
    v.eof = false;
    0
}
#[no_mangle]
pub unsafe extern "C" fn my_native_close(v: *mut NativeVideo) {
    if !v.is_null() {
        let mut v = Box::from_raw(v);
        v.registered = None;
        drop(v);
    }
}
#[no_mangle]
pub unsafe extern "C" fn my_native_upload(v: *mut NativeVideo, y: u32, uv: u32) -> i32 {
    let v = &mut *v;
    let Some(p) = CudaPlanes::from_frame(&v.frame) else {
        return -1;
    };
    if v.textures != [y, uv] || v.context != p.context || v.registered.is_none() {
        v.registered = None;
        let Ok(api) = CudaGl::new() else { return -2 };
        let Ok(registered) = std::rc::Rc::new(api).register_planes(&p, [y, uv]) else {
            return -3;
        };
        v.registered = Some(registered);
        v.textures = [y, uv];
        v.context = p.context;
    }
    v.registered.as_mut().unwrap().upload(&p).err().unwrap_or(0)
}

/// Release registration before the caller reallocates or deletes GL textures.
#[no_mangle]
pub unsafe extern "C" fn my_native_release_textures(v: *mut NativeVideo) {
    if let Some(v) = v.as_mut() {
        v.registered = None;
        v.textures = [0; 2];
        v.context = std::ptr::null_mut();
    }
}

#[repr(C)]
pub struct PlaybackFrameInfo {
    pub width: u32,
    pub height: u32,
    pub ten_bit: u32,
    pub pts: f64,
    pub context: *mut c_void,
    pub software: u32,
    pub full_range: u32,
    pub kr: f32,
    pub kb: f32,
    pub epoch: u64,
    pub layout: u32,
    pub shift: u32,
    pub dma_buf: u32,
    pub sample_aspect: f64,
}

fn frame_matrix(frame: &ffmpeg::frame::Video) -> Option<(f32, f32, i32)> {
    use ffmpeg::color::Space::*;
    use ffmpeg::ffi::*;
    let (kr, kb, sws) = match frame.color_space() {
        BT709 => (0.2126, 0.0722, SWS_CS_ITU709),
        BT470BG | SMPTE170M => (0.299, 0.114, SWS_CS_ITU601),
        FCC => (0.30, 0.11, SWS_CS_FCC),
        SMPTE240M => (0.212, 0.087, SWS_CS_SMPTE240M),
        BT2020NCL => (0.2627, 0.0593, SWS_CS_BT2020),
        Unspecified | Reserved if frame.height() <= 576 => (0.299, 0.114, SWS_CS_ITU601),
        Unspecified | Reserved => (0.2126, 0.0722, SWS_CS_ITU709),
        // Constant-luminance and other nonlinear matrices are not this
        // two-coefficient shader. Leave them to FFmpeg's fallback.
        _ => return None,
    };
    Some((kr, kb, sws as i32))
}

/// Decoder-owned full-range packed RGB can already be the layout-0 GL
/// input. Desktop GL supports RGB24/BGR24/BGRA external order into the existing
/// RGBA8 texture as well. Reject ambiguous metadata or unsafe storage;
/// retain the converter for all other layouts and GLES packed order.
fn direct_full_packed_rgb(source: &ffmpeg::frame::Video, desktop_packed_rgb:bool) -> Option<cpu_planes::Upload> {
    if source.color_space()!=ffmpeg::color::Space::RGB
        || source.color_range()!=ffmpeg::color::Range::JPEG { return None; }
    match source.format() {
        ffmpeg::format::Pixel::RGBA|ffmpeg::format::Pixel::RGBZ=>cpu_planes::Upload::rgba(source),
        ffmpeg::format::Pixel::BGRZ|ffmpeg::format::Pixel::BGRA if desktop_packed_rgb=>cpu_planes::Upload::bgra(source),
        ffmpeg::format::Pixel::RGB24|ffmpeg::format::Pixel::BGR24 if desktop_packed_rgb=>cpu_planes::Upload::rgb24(source),
        _=>None,
    }
}

pub struct PlaybackRenderer {
    frames: crate::playback::Frames,
    present_revision: std::sync::Arc<std::sync::atomic::AtomicU64>,
    bitmaps: crate::playback::Bitmaps,
    subtitle_viewport: std::sync::Arc<crate::native::ass::ViewportDemand>,
    bitmap: Option<std::sync::Arc<crate::playback::BitmapCue>>,
    rgba_fallback: std::sync::Arc<crate::render_fallback::RenderFallback>,
    row_receipt: Option<crate::render_fallback::Receipt>,
    current: Option<crate::playback::PresentedFrame>,
    transferred: ffmpeg::frame::Video,
    rgba: ffmpeg::frame::Video,
    scale: Option<ffmpeg::software::scaling::Context>,
    scale_color: Option<(i32, i32)>,
    reuse_rgba: bool,
    desktop_packed_rgb: bool,
    registered: Option<crate::cuda_gl::Registered>,
    textures: [u32; 2],
    context: *mut c_void,
    cpu_upload: Option<cpu_planes::Upload>,
    retry_transfer: bool,
    gl_retry_used: bool,
    norm16: bool,
    vaapi: Option<vaapi_dma::VaapiDma>,
    vaapi_rejected: Option<crate::render_fallback::RowRejection<(u32, u32, bool)>>,
    importing: u32,
    vaapi_dma_allowed: bool,
    import_busy_at: Option<std::time::Instant>,
}

#[cfg(test)]
impl PlaybackRenderer {
    /// Fingerprint visible 8-bit Y, U, and V samples without row padding.
    pub(crate) fn visible_yuv_fingerprint(&self) -> Option<u64> {
        let frame = &self.current.as_ref()?.frame;
        let bytes_per_sample=match frame.format(){
            ffmpeg::format::Pixel::YUV420P=>1,
            ffmpeg::format::Pixel::YUV420P10LE=>2,
            _=>return None,
        };
        let mut digest = 0xcbf29ce484222325u64;
        for plane in 0..3 {
            let width = (frame.plane_width(plane) as usize).checked_mul(bytes_per_sample)?;
            let height = frame.plane_height(plane) as usize;
            let stride = frame.stride(plane);
            if stride < width || stride == 0 {
                return None;
            }
            let bytes = frame.data(plane).get(..stride.checked_mul(height)?)?;
            for row in bytes.chunks_exact(stride) {
                for &byte in &row[..width] {
                    digest = (digest ^ u64::from(byte)).wrapping_mul(0x100000001b3);
                }
            }
        }
        Some(digest)
    }
}

#[no_mangle]
pub extern "C" fn my_video_renderer_new(
    player: *mut c_void,
    norm16: bool,
) -> *mut PlaybackRenderer {
    let Some(front) = crate::frontend(player) else {
        return std::ptr::null_mut();
    };
    Box::into_raw(Box::new(PlaybackRenderer {
        frames: front.frames.clone(),
        present_revision: front.present_revision.clone(),
        bitmaps: front.bitmaps.clone(),
        subtitle_viewport:front.subtitle_viewport.clone(),
        bitmap: None,
        rgba_fallback: front.force_rgba.clone(),
        row_receipt: None,
        current: None,
        transferred: ffmpeg::frame::Video::empty(),
        rgba: ffmpeg::frame::Video::empty(),
        scale: None,
        scale_color: None,
        reuse_rgba: true,
        desktop_packed_rgb: false,
        registered: None,
        textures: [0; 2],
        context: std::ptr::null_mut(),
        cpu_upload: None,
        retry_transfer: false,
        gl_retry_used: false,
        norm16,
        vaapi: None,
        vaapi_rejected: None,
        importing: 0,
        vaapi_dma_allowed: std::env::var("MYVID_VAAPI_DMABUF").as_deref() == Ok("1"),
        import_busy_at: None,
    }))
}

/// GUI context creation is the sole authority for desktop GL external
/// packed RGB/BGR formats; test/headless callers default to the previous fallback.
#[no_mangle]
pub unsafe extern "C" fn my_video_enable_desktop_packed_rgb(renderer:*mut PlaybackRenderer) {
    if let Some(r)=renderer.as_mut() { r.desktop_packed_rgb=true; }
}

#[no_mangle]
pub unsafe extern "C" fn my_video_enable_dmabuf(renderer: *mut PlaybackRenderer) {
    if let Some(renderer) = renderer.as_mut() {
        renderer.vaapi = vaapi_dma::VaapiDma::probe();
        if renderer.vaapi.is_none() {
            eprintln!("MYVID_DMABUF rejected=render_node_or_egl_capability; copy fallback");
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn my_video_sampled(renderer: *mut PlaybackRenderer) {
    if let Some(vaapi) = renderer.as_mut().and_then(|r| r.vaapi.as_mut()) {
        vaapi.sampled();
    }
}

// A CPU conversion may be needed again after failed native interop.
// Successful native upload, CPU-YUV, hide and idle all end that ownership.
// No allocation, no driver queries and no ref-count change on the normal
// zero-scratch hardware path.
fn retire_rgba_cache(
    rgba: &mut ffmpeg::frame::Video,
    scale: &mut Option<ffmpeg::software::scaling::Context>,
    scale_color: &mut Option<(i32,i32)>,
) {
    let had_scale = scale.take().is_some();
    if had_scale || !unsafe { rgba.is_empty() } {
        unsafe { ffmpeg::ffi::av_frame_unref(rgba.as_mut_ptr()); }
    }
    *scale_color = None;
}
fn settle_native_rgba_cache(
    success: bool,
    retry_owner: bool,
    rgba: &mut ffmpeg::frame::Video,
    scale: &mut Option<ffmpeg::software::scaling::Context>,
    scale_color: &mut Option<(i32,i32)>,
) {
    // Native success doesn't need the CPU conversion; a failed native
    // operation may keep it only for an exact current same-frame retry.
    if success || !retry_owner { retire_rgba_cache(rgba,scale,scale_color); }
}
fn settle_discarded_cpu_rgba(
    published: bool,
    conversion_or_retry: bool,
    reuse: bool,
    rgba: &mut ffmpeg::frame::Video,
    scale: &mut Option<ffmpeg::software::scaling::Context>,
    scale_color: &mut Option<(i32,i32)>,
) {
    // While playing a published conversion is reusable; paused/EOF pixels
    // now live in GL, and the CPU scratch has no owner. A discarded RGB
    // upload/retry has no owner even if no later frame arrives.
    if (!published && conversion_or_retry) || (published && !reuse) {
        retire_rgba_cache(rgba,scale,scale_color);
    }
}
fn rgba_scratch_pitched_bytes(rgba: &ffmpeg::frame::Video) -> u64 {
    // Actual positive row magnitude × visible rows, not allocator/driver
    // padding or the opaque swscale context's own storage.
    unsafe {
        let frame = &*rgba.as_ptr();
        if frame.data[0].is_null() || frame.height <= 0 || frame.linesize[0] == 0 { return 0; }
        u64::from(frame.linesize[0].unsigned_abs()) * frame.height as u64
    }
}

#[no_mangle]
pub unsafe extern "C" fn my_video_cpu_rgba_scratch_pitched_bytes(renderer: *const PlaybackRenderer) -> u64 {
    renderer.as_ref().map_or(0, |r| rgba_scratch_pitched_bytes(&r.rgba))
}

/// Called only from the GUI thread, at an existing playback-demand
/// transition (and context creation). No GL command or new timer is needed.
/// A prepared upload/retry can still borrow this scratch. Retire it only
/// after its synchronous completion or existing terminal failure.
#[no_mangle]
pub unsafe extern "C" fn my_video_set_rgba_reuse(renderer: *mut PlaybackRenderer, reuse: bool) {
    let Some(r) = renderer.as_mut() else { return; };
    if r.reuse_rgba == reuse { return; }
    r.reuse_rgba = reuse;
    if !reuse && r.current.is_none() && r.cpu_upload.is_none() && !r.retry_transfer {
        retire_rgba_cache(&mut r.rgba,&mut r.scale,&mut r.scale_color);
    }
}

impl PlaybackRenderer {
    // A failed GL allocation/upload has at most one retained frame retry.
    // The original AVFrame moves, never copies, and only while still current.
    fn retry_gl_upload(&mut self, frame: crate::playback::PresentedFrame) {
        if !self.gl_retry_used && frame.epoch == self.present_revision.load(std::sync::atomic::Ordering::Acquire) {
            self.gl_retry_used = true;
            self.current = Some(frame);
            self.retry_transfer = true;
        } else {
            // No further attempt owns this conversion. On a paused failed
            // frame there may be no later upload/idle event to retire it.
            retire_rgba_cache(&mut self.rgba,&mut self.scale,&mut self.scale_color);
        }
    }
    fn clear_transfer(&mut self) {
        unsafe { ffmpeg::ffi::av_frame_unref(self.transferred.as_mut_ptr()) }
    }

    fn prepare_cpu(&mut self) -> Result<PlaybackFrameInfo, ffmpeg::Error> {
        let native = self.current.as_ref().ok_or(ffmpeg::Error::InvalidData)?;
        let current = &native.frame;
        let transferred = matches!(
            current.format(),
            ffmpeg::format::Pixel::CUDA | ffmpeg::format::Pixel::VAAPI
        );
        if transferred {
            unsafe {
                ffmpeg::ffi::av_frame_unref(self.transferred.as_mut_ptr());
                let rc = ffmpeg::ffi::av_hwframe_transfer_data(
                    self.transferred.as_mut_ptr(),
                    current.as_ptr(),
                    0,
                );
                if rc < 0 {
                    return Err(ffmpeg::Error::from(rc));
                }
                let rc = ffmpeg::ffi::av_frame_copy_props(
                    self.transferred.as_mut_ptr(),
                    current.as_ptr(),
                );
                if rc < 0 {
                    return Err(ffmpeg::Error::from(rc));
                }
            }
        }
        self.prepare_cpu_upload(transferred)
    }

    // The decoder-to-CPU transfer, if any, is one staging owner. Native
    // plane uploads borrow it until synchronous GL completion; converted
    // RGBA uploads borrow only their independent conversion backing.
    fn prepare_cpu_upload(&mut self, transferred: bool) -> Result<PlaybackFrameInfo, ffmpeg::Error> {
        let native = self.current.as_ref().ok_or(ffmpeg::Error::InvalidData)?;
        let current = &native.frame;
        let source = if transferred { &self.transferred } else { current };
        let (upload, kr, kb, converted) = if let Some(upload) = direct_full_packed_rgb(source,self.desktop_packed_rgb) {
            // The current/native transfer owner pins these exact bytes
            // through synchronous GL upload. No converter or second frame.
            retire_rgba_cache(&mut self.rgba,&mut self.scale,&mut self.scale_color);
            (upload, 0.0, 0.0, false)
        } else if let Some(((kr, kb, _), upload)) =
            frame_matrix(source).zip(cpu_planes::Upload::yuv(source, self.norm16)) {
            // Common software/transfer formats never own a second CPU frame.
            // Release cached RGB fallback backing when switching away from it.
            retire_rgba_cache(&mut self.rgba,&mut self.scale,&mut self.scale_color);
            (upload, kr, kb, false)
        } else {
            Self::prepare_rgba(
                source,
                &mut self.rgba,
                &mut self.scale,
                &mut self.scale_color,
            )?;
            (
                cpu_planes::Upload::rgba(&self.rgba).ok_or(ffmpeg::Error::InvalidData)?,
                0.0,
                0.0,
                true,
            )
        };
        let info = PlaybackFrameInfo {
            width: current.width(),
            height: current.height(),
            ten_bit: u32::from(upload.ten_bit),
            pts: native.pts,
            context: std::ptr::null_mut(),
            software: 1,
            full_range: u32::from(
                upload.jpeg_range || source.color_range() == ffmpeg::color::Range::JPEG,
            ),
            kr,
            kb,
            epoch: native.epoch,
            layout: upload.layout,
            shift: upload.shift,
            dma_buf: 0,
            sample_aspect: native.sample_aspect,
        };
        // Conversion completed synchronously, and the frame info already
        // captured source metadata. Drop the entire transferred YUV backing
        // before texture preparation/upload; upload contains only RGBA pointers.
        // The original native AVFrame still owns any exact same-frame retry.
        if transferred && converted {
            self.clear_transfer();
        }
        self.cpu_upload = Some(upload);
        Ok(info)
    }

    fn prepare_rgba(
        source: &ffmpeg::frame::Video,
        rgba: &mut ffmpeg::frame::Video,
        cached_scale: &mut Option<ffmpeg::software::scaling::Context>,
        scale_color: &mut Option<(i32, i32)>,
    ) -> Result<(), ffmpeg::Error> {
        let mode = ffmpeg::format::Pixel::RGBA;
        let color = frame_matrix(source).map(|(_, _, sws)| {
            (
                sws,
                i32::from(source.color_range() == ffmpeg::color::Range::JPEG),
            )
        });
        let scale = cached_scale.take();
        *cached_scale = Some(match scale {
            Some(mut context)
                if context.input().format == source.format()
                    && context.input().width == source.width()
                    && context.input().height == source.height()
                    && (color.is_some() || scale_color.is_none()) =>
            {
                context
            }
            _ => {
                *rgba = ffmpeg::frame::Video::empty();
                *scale_color = None;
                ffmpeg::software::scaling::Context::get(
                    source.format(),
                    source.width(),
                    source.height(),
                    mode,
                    source.width(),
                    source.height(),
                    ffmpeg::software::scaling::Flags::BILINEAR,
                )?
            }
        });
        let scaler = cached_scale.as_mut().unwrap();
        if let Some((sws, full)) = color.filter(|_| *scale_color != color) {
            // Configure the reused converter only on an actual metadata change.
            unsafe {
                let coefficients = ffmpeg::ffi::sws_getCoefficients(sws);
                let _ = ffmpeg::ffi::sws_setColorspaceDetails(
                    scaler.as_mut_ptr(),
                    coefficients,
                    full,
                    coefficients,
                    1,
                    0,
                    1 << 16,
                    1 << 16,
                );
            }
            *scale_color = color;
        }
        scaler.run(source, rgba)
    }
}

#[no_mangle]
pub unsafe extern "C" fn my_video_surface_current(
    renderer: *const PlaybackRenderer,
    epoch: u64,
) -> bool {
    renderer.as_ref().is_some_and(|renderer| {
        epoch != 0
            && renderer
                .present_revision
                .load(std::sync::atomic::Ordering::Acquire)
                == epoch
    })
}

#[no_mangle]
pub unsafe extern "C" fn my_video_pending(renderer: *const PlaybackRenderer) -> bool {
    let Some(renderer) = renderer.as_ref() else {
        return false;
    };
    if renderer.retry_transfer {
        return true;
    }
    if renderer
        .frames
        .try_lock()
        .is_ok_and(|frame| frame.is_some())
    {
        return true;
    }
    renderer
        .bitmaps
        .try_lock()
        .is_ok_and(|shown| match (&*shown, &renderer.bitmap) {
            (None, None) => false,
            (Some(a), _) if !a.viewport_current(&renderer.subtitle_viewport)=>false,
            (Some(a), Some(b)) => !std::sync::Arc::ptr_eq(a, b),
            _ => true,
        })
}

// The producer can wake the display while still owning its queue and
// may be releasing driver-backed references. Never wait in paintGL.
// -2 is the existing transient retry (PartialUpdate preserves the still,
// Qt schedules the bounded one-shot retry); poison is terminal, not busy.
fn try_render_queue(frames:&crate::playback::Frames)
    -> Result<std::sync::MutexGuard<'_,crate::playback::FrameQueue>,i32> {
    use std::sync::TryLockError;
    match frames.try_lock() {
        Ok(queue)=>Ok(queue),
        Err(TryLockError::WouldBlock)=>Err(-2),
        Err(TryLockError::Poisoned(_))=>Err(-1),
    }
}

#[no_mangle]
pub unsafe extern "C" fn my_video_next(
    renderer: *mut PlaybackRenderer,
    info: *mut PlaybackFrameInfo,
) -> i32 {
    let (Some(renderer), Some(info)) = (renderer.as_mut(), info.as_mut()) else {
        return -1;
    };
    if let Some(importer) = renderer.vaapi.as_ref() {
        let readiness = importer.readiness();
        if readiness != vaapi_dma::Readiness::Ready {
            let pending = if renderer.retry_transfer { true } else {
                match try_render_queue(&renderer.frames) {
                    Ok(queue)=>queue.is_some(),
                    Err(status)=>return status,
                }
            };
            if !pending {
                renderer.import_busy_at = None;
                return 0;
            }
            let started = renderer
                .import_busy_at
                .get_or_insert_with(std::time::Instant::now);
            if readiness == vaapi_dma::Readiness::Pending
                && started.elapsed() < std::time::Duration::from_millis(12)
            {
                return -2;
            }
            // A stalled or broken fence is not a completion receipt. Drop
            // imports for this GL context; exact-context retirement drains
            // before releasing its decoder pin and next frame uses copy.
            eprintln!("MYVID_DMABUF rejected=fence; copy fallback");
            if let Some(mut importer) = renderer.vaapi.take() {
                importer.retire(true);
            }
            return -3; // discard the retired GL siblings before consuming a fresh copy
        }
    }
    renderer.import_busy_at = None;
    renderer.importing = 0;
    let transfer_retry = std::mem::take(&mut renderer.retry_transfer);
    let frame = if transfer_retry {
        renderer.current.take()
    } else {
        match try_render_queue(&renderer.frames) {
            Ok(mut frames)=>frames.take(),
            Err(status)=>return status,
        }
    };
    let Some(frame) = frame else { return 0 };
    // Acquire the row's fallback receipt BEFORE checking presentation
    // ownership. The actor invalidates the old presentation before reset;
    // a fresh frame cannot borrow a stale receipt, nor an old frame a new one.
    let row_receipt=renderer.rgba_fallback.receipt();
    renderer.row_receipt=None;
    if !transfer_retry { renderer.gl_retry_used = false; }
    renderer.cpu_upload = None;
    if frame.epoch
        != renderer
            .present_revision
            .load(std::sync::atomic::Ordering::Acquire)
    {
        if transfer_retry {
            // The exact retained retry was superseded before preparation.
            retire_rgba_cache(&mut renderer.rgba,&mut renderer.scale,&mut renderer.scale_color);
        }
        return 0;
    }
    renderer.current = Some(frame);
    let current = renderer.current.as_ref().unwrap();
    if current.frame.format() == ffmpeg::format::Pixel::VAAPI
        && renderer.vaapi.is_some()
        && renderer.vaapi_dma_allowed
    {
        let hardware = &*current.frame.as_ptr();
        let format = hardware
            .hw_frames_ctx
            .as_ref()
            .and_then(|reference| {
                reference
                    .data
                    .cast::<ffmpeg::ffi::AVHWFramesContext>()
                    .as_ref()
            })
            .map(|frames| frames.sw_format);
        let ten = format == Some(ffmpeg::ffi::AVPixelFormat::AV_PIX_FMT_P010LE);
        let valid = format == Some(ffmpeg::ffi::AVPixelFormat::AV_PIX_FMT_NV12)
            || (ten && renderer.norm16 && cfg!(target_endian = "little"));
        let key = (current.frame.width(), current.frame.height(), ten);
        if let Some((kr, kb, _)) =
            frame_matrix(&current.frame).filter(|_| valid && !renderer.vaapi_rejected.as_ref().is_some_and(|rejected|rejected.matches(row_receipt,&key)))
        {
            renderer.importing = 1;
            renderer.row_receipt=Some(row_receipt);
            *info = PlaybackFrameInfo {
                width: current.frame.width(),
                height: current.frame.height(),
                ten_bit: u32::from(ten),
                pts: current.pts,
                context: std::ptr::null_mut(),
                software: 0,
                full_range: u32::from(current.frame.color_range() == ffmpeg::color::Range::JPEG),
                kr,
                kb,
                epoch: current.epoch,
                layout: 1,
                shift: if ten { 6 } else { 0 },
                dma_buf: 1,
                sample_aspect: current.sample_aspect,
            };
            return 1;
        }
    }
    if row_receipt.native_allowed() {
        if let Some((p, (kr, kb, _))) =
            CudaPlanes::from_frame(&current.frame).zip(frame_matrix(&current.frame))
        {
            if !p.ten_bit || renderer.norm16 {
                renderer.row_receipt=Some(row_receipt);
                *info = PlaybackFrameInfo {
                    width: p.width,
                    height: p.height,
                    ten_bit: u32::from(p.ten_bit),
                    pts: current.pts,
                    context: p.context,
                    software: 0,
                    full_range: u32::from(
                        current.frame.color_range() == ffmpeg::color::Range::JPEG,
                    ),
                    kr,
                    kb,
                    epoch: current.epoch,
                    layout: 1,
                    shift: if p.ten_bit { 6 } else { 0 },
                    dma_buf: 0,
                    sample_aspect: current.sample_aspect,
                };
                return 1;
            }
        }
    }
    match renderer.prepare_cpu() {
        Ok(frame_info) => {
            *info = frame_info;
            1
        }
        Err(_) => {
            renderer.current.take();
            renderer.clear_transfer();
            retire_rgba_cache(&mut renderer.rgba,&mut renderer.scale,&mut renderer.scale_color);
            -1
        }
    }
}

#[link(name = "GL")]
extern "C" {
    fn glGetIntegerv(parameter: u32, value: *mut i32);
    fn glGetError() -> u32;
    fn glBindTexture(target: u32, texture: u32);
    fn glBindBuffer(target: u32, buffer: u32);
    fn glPixelStorei(name: u32, value: i32);
    fn glTexSubImage2D(
        target: u32,
        level: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        kind: u32,
        pixels: *const c_void,
    );
}

unsafe fn upload_cpu(upload: cpu_planes::Upload, textures: [u32; 3]) -> Result<(), i32> {
    if upload
        .planes
        .iter()
        .zip(textures)
        .any(|(p, texture)| p.is_some() && texture == 0)
    {
        return Err(-1);
    }
    const TEXTURE_2D: u32 = 0x0de1;
    const BINDING_2D: u32 = 0x8069;
    const UNPACK_BUFFER: u32 = 0x88ec;
    const UNPACK_BINDING: u32 = 0x88ef;
    const ROW_LENGTH: u32 = 0x0cf2;
    const ALIGNMENT: u32 = 0x0cf5;
    const SKIP_ROWS: u32 = 0x0cf3;
    const SKIP_PIXELS: u32 = 0x0cf4;
    let keys = [
        BINDING_2D,
        UNPACK_BINDING,
        ROW_LENGTH,
        ALIGNMENT,
        SKIP_ROWS,
        SKIP_PIXELS,
    ];
    // The caller owns the current GL context. Do not silently attribute a
    // pre-existing error to successful upload, or restore unproven state.
    if glGetError() != 0 { return Err(-1); }
    let mut old = [0; 6];
    for (&key, value) in keys.iter().zip(&mut old) {
        glGetIntegerv(key, value);
    }
    if glGetError() != 0 { return Err(-1); }
    // Respect the caller's unpack state, including non-default Qt/PBO
    // bindings. Track only within this call: another GL user can change
    // any of these between frames. Equal U/V pitches need one update.
    if old[1] != 0 { glBindBuffer(UNPACK_BUFFER, 0); }
    if old[4] != 0 { glPixelStorei(SKIP_ROWS, 0); }
    if old[5] != 0 { glPixelStorei(SKIP_PIXELS, 0); }
    let mut row_length = old[2];
    let mut alignment = old[3];
    let mut okay = glGetError() == 0;
    for (plane, texture) in upload.planes.into_iter().zip(textures) {
        if !okay { break; }
        let Some(plane) = plane else { continue };
        glBindTexture(TEXTURE_2D, texture);
        // Zero means the active width, with the same byte alignment rule.
        let row = if plane.row_pixels == plane.width { 0 } else { plane.row_pixels };
        if row != row_length {
            glPixelStorei(ROW_LENGTH, row);
            row_length = row;
        }
        if plane.alignment != alignment {
            glPixelStorei(ALIGNMENT, plane.alignment);
            alignment = plane.alignment;
        }
        if glGetError() != 0 { okay = false; break; }
        glTexSubImage2D(
            TEXTURE_2D,
            0,
            0,
            0,
            plane.width,
            plane.height,
            plane.format,
            plane.kind,
            plane.data.cast(),
        );
        okay = glGetError() == 0;
    }
    if row_length != old[2] { glPixelStorei(ROW_LENGTH, old[2]); }
    if alignment != old[3] { glPixelStorei(ALIGNMENT, old[3]); }
    if old[4] != 0 { glPixelStorei(SKIP_ROWS, old[4]); }
    if old[5] != 0 { glPixelStorei(SKIP_PIXELS, old[5]); }
    if old[1] != 0 { glBindBuffer(UNPACK_BUFFER, old[1] as u32); }
    glBindTexture(TEXTURE_2D, old[0] as u32);
    let restored = glGetError() == 0;
    if okay && restored { Ok(()) } else { Err(-1) }
}

#[no_mangle]
pub unsafe extern "C" fn my_video_upload(
    renderer: *mut PlaybackRenderer,
    y: u32,
    uv: u32,
    v: u32,
) -> i32 {
    let Some(r) = renderer.as_mut() else {
        return -1;
    };
    // The local owner pins the original decoder surface, only through the
    // synchronous client upload or CUDA copy/unmap, not through the next paint.
    let Some(frame) = r.current.take() else {
        return -1;
    };
    let cpu = r.cpu_upload.take();
    let row_receipt=r.row_receipt.take();
    let conversion_or_retry = cpu.as_ref().is_some_and(|upload|upload.layout==0) || r.gl_retry_used;
    let epoch = frame.epoch;
    if epoch != r.present_revision.load(std::sync::atomic::Ordering::Acquire) {
        r.clear_transfer();
        // Includes the first prepared RGB conversion, not only its retry.
        settle_discarded_cpu_rgba(false,conversion_or_retry,r.reuse_rgba,&mut r.rgba,&mut r.scale,&mut r.scale_color);
        return -1;
    }
    if y == 0 {
        r.clear_transfer();
        r.retry_gl_upload(frame);
        return -1;
    }
    if let Some(cpu) = cpu {
        r.registered = None;
        r.textures = [0; 2];
        let result = upload_cpu(cpu, [y, uv, v]);
        r.clear_transfer();
        if result.is_err() {
            r.retry_gl_upload(frame);
            return -1;
        }
        let current=epoch == r.present_revision.load(std::sync::atomic::Ordering::Acquire);
        settle_discarded_cpu_rgba(current,conversion_or_retry,r.reuse_rgba,&mut r.rgba,&mut r.scale,&mut r.scale_color);
        return if current { 0 } else { -1 };
    }
    let import_kind = std::mem::take(&mut r.importing);
    if import_kind == 1 {
        let raw = &*frame.frame.as_ptr();
        let ten = raw
            .hw_frames_ctx
            .as_ref()
            .and_then(|reference| {
                reference
                    .data
                    .cast::<ffmpeg::ffi::AVHWFramesContext>()
                    .as_ref()
            })
            .is_some_and(|frames| {
                frames.sw_format == ffmpeg::ffi::AVPixelFormat::AV_PIX_FMT_P010LE
            });
        let okay = r
            .vaapi
            .as_mut()
            .is_some_and(|vaapi| vaapi.set_frame(&frame.frame, ten, [y, uv]).is_ok());
        let current = epoch
            == r.present_revision
                .load(std::sync::atomic::Ordering::Acquire);
        settle_native_rgba_cache(okay,current,&mut r.rgba,&mut r.scale,&mut r.scale_color);
        if !okay {
            eprintln!("MYVID_DMABUF rejected=vaapi_import; software copy fallback");
            if current {
                // A failed export/import can reflect this exact decoder's
                // descriptor or a transient EGL condition. Suppress repeat
                // attempts for this row/shape, not later queued sources.
                if let Some(receipt)=row_receipt {
                    r.vaapi_rejected=Some(crate::render_fallback::RowRejection::new(receipt,
                        (frame.frame.width(),frame.frame.height(),ten)));
                }
                r.current = Some(frame);
                r.retry_transfer = true;
                return 1;
            }
            return -1;
        }
        return if current { 0 } else { -1 };
    }
    let Some(planes) = CudaPlanes::from_frame(&frame.frame) else {
        // Terminal native preparation failure: no exact retry is retained.
        retire_rgba_cache(&mut r.rgba,&mut r.scale,&mut r.scale_color);
        return -1;
    };
    let result = (|| -> Result<(), i32> {
        if r.textures != [y, uv] || r.context != planes.context || r.registered.is_none() {
            r.registered = None;
            let api = std::rc::Rc::new(CudaGl::new()?);
            r.registered = Some(api.register_planes(&planes, [y, uv])?);
            r.textures = [y, uv];
            r.context = planes.context;
        }
        r.registered.as_mut().ok_or(-1)?.upload(&planes)
    })();
    let current = epoch
        == r.present_revision
            .load(std::sync::atomic::Ordering::Acquire);
    settle_native_rgba_cache(result.is_ok(),current,&mut r.rgba,&mut r.scale,&mut r.scale_color);
    if let Err(error) = result {
        r.registered = None;
        if current {
            // A row reset may still race after the epoch check above.
            // Only the original decoder-row admission can own this failure.
            if let Some(receipt)=row_receipt { r.rgba_fallback.fail_native(receipt); }
            // Exactly one transfer retry of the same retained frame also
            // makes a hardware interop failure recoverable on paused seek.
            r.current = Some(frame);
            r.retry_transfer = true;
        }
        return if error == 0 { -1 } else { error };
    }
    // The device pin belongs to the registration; the exact AVFrame drops
    // here even if a seek superseded it during this completed GPU upload.
    if current {
        0
    } else {
        -1
    }
}

#[no_mangle]
pub unsafe extern "C" fn my_video_release_textures(renderer: *mut PlaybackRenderer) {
    if let Some(r) = renderer.as_mut() {
        r.registered = None;
        if let Some(vaapi) = r.vaapi.as_mut() {
            vaapi.retire(true);
        }
        r.textures = [0; 2];
        r.context = std::ptr::null_mut();
    }
}
/// The GUI stopped demand. Return a pending exact native frame to the
/// shared one-frame parking slot; release recreatable CPU scratch and
/// report whether that epoch has a replacement for the existing GL still.
/// Ordinary successful uploads intentionally drop the AVFrame pin, so a
/// paused picture can exist solely in its current GL planes.
#[no_mangle]
pub unsafe extern "C" fn my_video_suspend(renderer:*mut PlaybackRenderer)->bool{
    let Some(r)=renderer.as_mut()else{return false;};
    r.cpu_upload.take();
    let parked=crate::playback::try_park_withdrawn(&r.frames, &r.present_revision, &mut r.current);
    r.retry_transfer=r.current.is_some(); // contention/poison: retain exact owned frame
    r.import_busy_at=None;
    r.bitmap.take();
    r.clear_transfer();
    retire_rgba_cache(&mut r.rgba,&mut r.scale,&mut r.scale_color);
    parked
}
/// A hidden renderer may still own the exact native frame after contention.
/// Retry only on existing hidden state delivery and only if the queue is
/// currently available; a poisoned queue must not create an idle retry loop.
#[no_mangle]
pub unsafe extern "C" fn my_video_hidden_park_ready(renderer:*const PlaybackRenderer)->bool{
    renderer.as_ref().is_some_and(|r|r.retry_transfer&&r.current.is_some()&&r.frames.try_lock().is_ok())
}
/// Only a real native frame (not a changed subtitle bitmap) permits
/// retiring the last authoritative GL picture on a hidden surface.
#[no_mangle]
pub unsafe extern "C" fn my_video_parked_frame(renderer:*const PlaybackRenderer)->bool{
    let Some(r)=renderer.as_ref()else{return false;};
    let epoch=r.present_revision.load(std::sync::atomic::Ordering::Acquire);
    r.current.as_ref().is_some_and(|f|f.epoch==epoch)
        ||r.frames.try_lock().is_ok_and(|frames|frames.has_epoch(epoch))
}
/// The actor snapshot must still describe this exact source generation.
#[no_mangle]
pub extern "C" fn my_video_idle_current(player: *mut c_void) -> bool {
    let Some(front) = crate::frontend(player) else {
        return false;
    };
    let source = front.revision.load(std::sync::atomic::Ordering::Acquire);
    let Ok(snapshot) = front.snapshot.try_lock() else {
        return false;
    };
    let property = |key| {
        snapshot
            .properties
            .get(key)
            .map(String::as_str)
            .unwrap_or("")
    };
    snapshot.revision == source
        && (property("idle-active") == "yes"
            || (!property("path").is_empty()
                && property("vid") == "no"
                && property("video-params/w").parse::<u32>().unwrap_or(0) == 0))
        && front.revision.load(std::sync::atomic::Ordering::Acquire) == source
}

#[no_mangle]
pub unsafe extern "C" fn my_video_reclaim_idle(renderer: *mut PlaybackRenderer) {
    if let Some(renderer) = renderer.as_mut() {
        renderer.cpu_upload.take();
        renderer.current.take();
        renderer.retry_transfer = false;
        renderer.gl_retry_used = false;
        renderer.import_busy_at = None;
        renderer.bitmap.take();
        renderer.clear_transfer();
        retire_rgba_cache(&mut renderer.rgba,&mut renderer.scale,&mut renderer.scale_color);
    }
}

#[no_mangle]
pub unsafe extern "C" fn my_video_renderer_drop(renderer: *mut PlaybackRenderer) {
    if !renderer.is_null() {
        drop(Box::from_raw(renderer));
    }
}

#[repr(C)]
pub struct NativeSubtitleInfo {
    pub id: u64,
    pub width: u32,
    pub height: u32,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub rgba: *const u8,
}
// Read-only receipt probe used by the explicit native resize selftest.
// Unlike my_video_subtitle it cannot consume a new shared bitmap or change
// readiness, so the actual paint remains the sole owner of new uploads.
#[no_mangle]
pub unsafe extern "C" fn my_video_subtitle_receipt_current(renderer:*const PlaybackRenderer,id:u64)->bool {
    renderer.as_ref().is_some_and(|r|r.bitmap.as_ref().is_some_and(|cue|
        cue.id==id&&cue.viewport_current(&r.subtitle_viewport)))
}

#[no_mangle]
pub unsafe extern "C" fn my_video_subtitle(
    renderer: *mut PlaybackRenderer,
    info: *mut NativeSubtitleInfo,
) -> i32 {
    let (Some(renderer), Some(info)) = (renderer.as_mut(), info.as_mut()) else {
        return -1;
    };
    // The video paint callback must never wait for a subtitle publisher.
    // Busy is neither an empty cue nor a successful replacement. Preserve
    // the exact retained Arc and output receipt; the visible GUI can retry.
    // Retire a superseded renderer-owned Arc only after releasing the lock.
    let replacement = match renderer.bitmaps.try_lock() {
        Ok(shown) => match (&*shown, &renderer.bitmap) {
            (None, None) => None,
            // An authored result for an older viewport cannot start a new
            // upload. Preserve a previously displayed same-cue texture
            // until an exact current result arrives on existing readiness.
            (Some(a), _) if !a.viewport_current(&renderer.subtitle_viewport)=>return -3,
            (Some(a), Some(b)) if std::sync::Arc::ptr_eq(a, b) => None,
            _ => Some(shown.clone()),
        },
        Err(std::sync::TryLockError::WouldBlock) => return -2,
        Err(std::sync::TryLockError::Poisoned(poisoned)) => {
            drop(poisoned);
            renderer.bitmap = None;
            return -1;
        }
    };
    if let Some(replacement) = replacement {
        if replacement.as_ref().is_some_and(|cue|!cue.viewport_current(&renderer.subtitle_viewport)){return -3}
        renderer.bitmap = replacement;
    }
    let Some(cue) = renderer.bitmap.as_ref() else {
        return 0;
    };
    if !cue.viewport_current(&renderer.subtitle_viewport){return -3}
    let [x, y, w, h] = cue.rect;
    *info = NativeSubtitleInfo {
        id: cue.id,
        width: cue.width,
        height: cue.height,
        x,
        y,
        w,
        h,
        rgba: cue.rgba.as_ptr(),
    };
    1
}


#[cfg(test)]
mod rgba_retirement_tests {
    use super::*;
    use ffmpeg::{format::Pixel, software::scaling::{Context,Flags}};

    #[test]
    fn explicit_full_rgb_rgba_upload_retains_exact_decoder_bytes_without_conversion() {
        check_direct_rgba(Pixel::RGBA);
    }

    #[test]
    #[ignore = "manual release benchmark for CPU preparation only, without GL upload"]
    fn rgb0_direct_preparation_cost() {
        use std::{hint::black_box, time::Instant};
        let mut frame = ffmpeg::frame::Video::new(Pixel::RGBZ, 1920, 1080);
        frame.set_color_space(ffmpeg::color::Space::RGB);
        frame.set_color_range(ffmpeg::color::Range::JPEG);
        for (i, v) in frame.data_mut(0).iter_mut().enumerate() {
            *v = (i % 251) as u8;
        }
        let mut rgba = ffmpeg::frame::Video::empty();
        let mut scale = None;
        let mut color = None;
        PlaybackRenderer::prepare_rgba(&frame, &mut rgba, &mut scale, &mut color).unwrap();
        let bytes = rgba_scratch_pitched_bytes(&rgba);
        assert!(bytes >= 1920 * 1080 * 4);
        let start = Instant::now();
        for _ in 0..100 {
            PlaybackRenderer::prepare_rgba(black_box(&frame), &mut rgba, &mut scale, &mut color).unwrap();
            black_box(cpu_planes::Upload::rgba(&rgba).unwrap());
        }
        let converted = start.elapsed().as_nanos() / 100;
        let start = Instant::now();
        for _ in 0..100_000 {
            black_box(direct_full_packed_rgb(black_box(&frame), false).unwrap());
        }
        let direct = start.elapsed().as_nanos() / 100_000;
        eprintln!("RGB0 1080p CPU ns/frame converted={converted} direct={direct} scratch_bytes_avoided={bytes}");
    }

    #[test]
    fn explicit_full_rgb0_borrows_decoder_storage_and_matches_visible_rgb() {
        check_direct_rgba(Pixel::RGBZ);
    }

    fn check_direct_rgba(format: Pixel) {
        use std::sync::{Arc,Mutex,atomic::{AtomicU64}};
        let (w,h)=(17u32,9u32);
        let mut frame=ffmpeg::frame::Video::new(format,w,h);
        frame.set_color_space(ffmpeg::color::Space::RGB);
        frame.set_color_range(ffmpeg::color::Range::JPEG);
        let stride=frame.stride(0);
        assert!(stride>=w as usize*4);
        frame.data_mut(0).fill(0xa5);
        for y in 0..h as usize {
            for x in 0..w as usize {
                let offset=y*stride+x*4;
                frame.data_mut(0)[offset..offset+4].copy_from_slice(
                    &[(x*13+y) as u8,(y*23+x) as u8,(x*7+y*9) as u8,((x+y*3)*5) as u8]);
            }
        }
        let data=frame.data(0).as_ptr();
        let upload=direct_full_packed_rgb(&frame,false).unwrap();
        let plane=upload.planes[0].unwrap();
        assert_eq!((upload.layout,upload.ten_bit,upload.shift,upload.jpeg_range),(0,false,0,true));
        assert_eq!((plane.data,plane.width,plane.height,plane.row_pixels),(data,w as i32,h as i32,(stride/4) as i32));
        // Compare all meaningful channels against the previous swscale path.
        let mut rgba=ffmpeg::frame::Video::empty();
        let mut scale=None;let mut color=None;
        PlaybackRenderer::prepare_rgba(&frame,&mut rgba,&mut scale,&mut color).unwrap();
        assert!(rgba_scratch_pitched_bytes(&rgba)>=u64::from(w*h*4)&&scale.is_some());
        assert_ne!(rgba.data(0).as_ptr(),data);
        let reference_stride=rgba.stride(0);
        for y in 0..h as usize {
            let row=w as usize*4;
            let channels = if format == Pixel::RGBZ { 3 } else { 4 };
            for x in (0..row).step_by(4) {
                let src = y*stride+x;
                let dst = y*reference_stride+x;
                assert_eq!(&frame.data(0)[src..src+channels], &rgba.data(0)[dst..dst+channels]);
            }
        }
        // Ambiguous or non-identity metadata and unsafe pitch still go
        // through the original path, never through a direct upload.
        for range in [ffmpeg::color::Range::MPEG,ffmpeg::color::Range::Unspecified] {
            frame.set_color_range(range);assert!(direct_full_packed_rgb(&frame,false).is_none());
        }
        frame.set_color_range(ffmpeg::color::Range::JPEG);
        frame.set_color_space(ffmpeg::color::Space::Unspecified);assert!(direct_full_packed_rgb(&frame,false).is_none());
        frame.set_color_space(ffmpeg::color::Space::RGB);
        unsafe{(*frame.as_mut_ptr()).linesize[0]=-(stride as i32);}
        assert!(direct_full_packed_rgb(&frame,false).is_none());
        unsafe{(*frame.as_mut_ptr()).linesize[0]=stride as i32;}
        let frame_ptr=unsafe{frame.as_ptr()};
        let mut renderer=PlaybackRenderer {
            frames:Arc::new(Mutex::new(Default::default())),present_revision:Arc::new(AtomicU64::new(7)),
            bitmaps:Default::default(),subtitle_viewport:Default::default(),bitmap:None,rgba_fallback:Default::default(),row_receipt:None,
            current:Some(crate::playback::PresentedFrame{epoch:7,pts:3.25,sample_aspect:1.5,frame}),
            transferred:ffmpeg::frame::Video::empty(),rgba,scale,scale_color:color,reuse_rgba:true,desktop_packed_rgb:false,
            registered:None,textures:[0;2],context:std::ptr::null_mut(),
            cpu_upload:None,retry_transfer:false,gl_retry_used:false,norm16:false,vaapi:None,vaapi_rejected:None,
            importing:0,vaapi_dma_allowed:false,import_busy_at:None,
        };
        let info=renderer.prepare_cpu().unwrap();
        assert_eq!((info.epoch,info.width,info.height,info.layout,info.software,info.full_range),(7,w,h,0,1,1));
        assert_eq!((info.pts,info.sample_aspect),(3.25,1.5));
        assert_eq!(unsafe{renderer.current.as_ref().unwrap().frame.as_ptr()},frame_ptr);
        assert_eq!(renderer.cpu_upload.as_ref().unwrap().planes[0].unwrap().data,data);
        assert_eq!(rgba_scratch_pitched_bytes(&renderer.rgba),0);
        assert!(renderer.scale.is_none()&&renderer.scale_color.is_none());
        renderer.cpu_upload.take();
    }

    #[test]
    fn converted_transfer_backing_retires_before_upload_while_direct_planes_remain_owned() {
        use std::sync::{Arc,Mutex,atomic::AtomicU64};
        // These real CPU AVFrames stand for the already completed transfer
        // only. No hardware decoder, GPU transfer or GL rendering is claimed.
        let (w,h)=(1920u32,1080u32);
        let frame=ffmpeg::frame::Video::new(Pixel::YUV420P,w,h);
        let mut renderer=PlaybackRenderer {
            frames:Arc::new(Mutex::new(Default::default())),present_revision:Arc::new(AtomicU64::new(7)),
            bitmaps:Default::default(),subtitle_viewport:Default::default(),bitmap:None,rgba_fallback:Default::default(),row_receipt:None,
            current:Some(crate::playback::PresentedFrame{epoch:7,pts:3.25,sample_aspect:1.5,frame}),
            transferred:ffmpeg::frame::Video::new(Pixel::P010LE,w,h),
            rgba:ffmpeg::frame::Video::empty(),scale:None,scale_color:None,reuse_rgba:true,desktop_packed_rgb:false,
            registered:None,textures:[0;2],context:std::ptr::null_mut(),
            cpu_upload:None,retry_transfer:false,gl_retry_used:false,norm16:false,vaapi:None,vaapi_rejected:None,
            importing:0,vaapi_dma_allowed:false,import_busy_at:None,
        };
        renderer.transferred.set_color_space(ffmpeg::color::Space::BT709);
        renderer.transferred.set_color_range(ffmpeg::color::Range::MPEG);
        // Deterministic legal 10-bit luma/chroma values, stored in the high bits.
        for (plane,sample) in [(0,400u16 << 6),(1,512u16 << 6)] {
            for pixel in renderer.transferred.data_mut(plane).chunks_exact_mut(2) {
                pixel.copy_from_slice(&sample.to_le_bytes());
            }
        }
        let transferred_bytes=renderer.transferred.stride(0) as u64*u64::from(h)
            +renderer.transferred.stride(1) as u64*u64::from(h.div_ceil(2));
        assert!(transferred_bytes>=u64::from(w)*u64::from(h)*3);
        let mut reference=ffmpeg::frame::Video::empty();let mut scale=None;let mut color=None;
        PlaybackRenderer::prepare_rgba(&renderer.transferred,&mut reference,&mut scale,&mut color).unwrap();
        let info=renderer.prepare_cpu_upload(true).unwrap();
        assert_eq!((info.epoch,info.width,info.height,info.layout,info.software,info.full_range),(7,w,h,0,1,1));
        assert_eq!((info.pts,info.sample_aspect),(3.25,1.5));
        assert!(unsafe{renderer.transferred.is_empty()});
        assert!(renderer.current.is_some());
        let upload=renderer.cpu_upload.take().unwrap();
        assert_eq!(upload.planes[0].unwrap().data,renderer.rgba.data(0).as_ptr());
        for y in 0..h as usize {
            let row=w as usize*4;let a=y*renderer.rgba.stride(0);let b=y*reference.stride(0);
            assert_eq!(&renderer.rgba.data(0)[a..a+row],&reference.data(0)[b..b+row]);
        }
        eprintln!("converted transfer retired before GL upload: {transferred_bytes} pitched source bytes; exact RGBA retained");
        // Direct-plane upload must instead keep its transferred backing and
        // release the previous RGB conversion. A native retry owner remains.
        renderer.transferred=ffmpeg::frame::Video::new(Pixel::NV12,w,h);
        renderer.transferred.set_color_space(ffmpeg::color::Space::BT709);
        renderer.transferred.set_color_range(ffmpeg::color::Range::MPEG);
        let y=renderer.transferred.data(0).as_ptr();let uv=renderer.transferred.data(1).as_ptr();
        let info=renderer.prepare_cpu_upload(true).unwrap();
        assert_eq!((info.layout,info.full_range),(1,0));
        assert!(!unsafe{renderer.transferred.is_empty()});
        let upload=renderer.cpu_upload.take().unwrap();
        assert_eq!((upload.planes[0].unwrap().data,upload.planes[1].unwrap().data),(y,uv));
        assert_eq!(rgba_scratch_pitched_bytes(&renderer.rgba),0);
        assert!(renderer.current.is_some());
        renderer.clear_transfer();
        assert!(unsafe{renderer.transferred.is_empty()});
    }

    #[test]
    fn desktop_full_packed_bgr_uses_decoder_bytes_only_with_exact_capability_and_metadata() {
        for format in [Pixel::BGRZ,Pixel::BGRA] {
            let mut frame=ffmpeg::frame::Video::new(format,17,9);
            frame.set_color_space(ffmpeg::color::Space::RGB);
            frame.set_color_range(ffmpeg::color::Range::JPEG);
            let stride=frame.stride(0);
            let original=unsafe{(*frame.as_ptr()).data[0]};
            assert!(!original.is_null()&&stride>=17*4&&stride%4==0);
            assert!(direct_full_packed_rgb(&frame,false).is_none(),"GLES/unknown context uses converter");
            let upload=direct_full_packed_rgb(&frame,true).unwrap();
            let plane=upload.planes[0].unwrap();
            assert_eq!((upload.layout,plane.width,plane.height,plane.row_pixels,plane.format,plane.kind),
                (0,17,9,(stride/4) as i32,0x80e1,0x1401));
            assert_eq!(plane.data,original.cast_const());
            assert!(upload.planes[1].is_none()&&upload.planes[2].is_none());
            for range in [ffmpeg::color::Range::Unspecified,ffmpeg::color::Range::MPEG] {
                frame.set_color_range(range);assert!(direct_full_packed_rgb(&frame,true).is_none());
            }
            frame.set_color_range(ffmpeg::color::Range::JPEG);
            frame.set_color_space(ffmpeg::color::Space::Unspecified);
            assert!(direct_full_packed_rgb(&frame,true).is_none());
            frame.set_color_space(ffmpeg::color::Space::RGB);
            for bad in [-(stride as i32),17*4-4,1<<20] {
                unsafe{(*frame.as_mut_ptr()).linesize[0]=bad;}
                assert!(direct_full_packed_rgb(&frame,true).is_none());
            }
            unsafe{(*frame.as_mut_ptr()).linesize[0]=stride as i32;}
            assert!(direct_full_packed_rgb(&frame,true).is_some());
        }
    }

    #[test]
    fn desktop_rgb24_only_describes_exact_gl_pitch_and_owned_bytes() {
        for format in [Pixel::RGB24,Pixel::BGR24] {
            let mut frame=ffmpeg::frame::Video::new(format,17,9);
            frame.set_color_space(ffmpeg::color::Space::RGB);
            frame.set_color_range(ffmpeg::color::Range::JPEG);
            let original_stride=frame.stride(0);
            let original=unsafe{(*frame.as_ptr()).data[0]}.cast_const();
            for (pitch,alignment) in [(51,1),(52,2),(54,1),(56,4),(64,2),(96,1),(128,4)] {
                unsafe{(*frame.as_mut_ptr()).linesize[0]=pitch;}
                assert!(direct_full_packed_rgb(&frame,false).is_none(),"GLES existing RGBA8 requires matching external RGBA");
                let upload=direct_full_packed_rgb(&frame,true).unwrap();let plane=upload.planes[0].unwrap();
                assert_eq!((plane.data,plane.width,plane.height,plane.alignment,plane.row_pixels,plane.format),
                    (original,17,9,alignment,pitch/3,if format==Pixel::RGB24{0x1907}else{0x80e0}));
                assert!(upload.planes[1].is_none()&&upload.planes[2].is_none());
            }
            for pitch in [-96,48,53,55,97,1<<20] {
                unsafe{(*frame.as_mut_ptr()).linesize[0]=pitch;}
                assert!(direct_full_packed_rgb(&frame,true).is_none(),"unrepresentable/unsafe pitch {pitch}");
            }
            unsafe{(*frame.as_mut_ptr()).linesize[0]=original_stride as i32;}
            frame.set_color_range(ffmpeg::color::Range::Unspecified);
            assert!(direct_full_packed_rgb(&frame,true).is_none());
            frame.set_color_range(ffmpeg::color::Range::JPEG);frame.set_color_space(ffmpeg::color::Space::Unspecified);
            assert!(direct_full_packed_rgb(&frame,true).is_none());
        }
    }

    #[test]
    fn discarded_cpu_and_native_outcomes_retire_only_unowned_rgba_scratch() {
        let allocate=||(
            ffmpeg::frame::Video::new(Pixel::RGBA,65,33),
            Some(Context::get(Pixel::RGB24,65,33,Pixel::RGBA,65,33,Flags::BILINEAR).unwrap()),
            Some((ffmpeg::ffi::SWS_CS_ITU709 as i32,0))
        );
        let (mut rgba,mut scale,mut color)=allocate();
        let bytes=rgba_scratch_pitched_bytes(&rgba);let ptr=unsafe{(*rgba.as_ptr()).data[0]};
        assert!(bytes>=65*33*4&&scale.is_some()&&color.is_some());
        // Current successful CPU upload preserves its reusable allocation.
        settle_discarded_cpu_rgba(true,true,true,&mut rgba,&mut scale,&mut color);
        assert_eq!(unsafe{(*rgba.as_ptr()).data[0]},ptr);
        // A terminal stale native request which never owned this scratch
        // must not evict a previously successful CPU cache at early admission.
        settle_discarded_cpu_rgba(false,false,true,&mut rgba,&mut scale,&mut color);
        assert_eq!(rgba_scratch_pitched_bytes(&rgba),bytes);
        // A completed but superseded CPU conversion cannot publish.
        settle_discarded_cpu_rgba(false,true,true,&mut rgba,&mut scale,&mut color);
        assert_eq!(rgba_scratch_pitched_bytes(&rgba),0);assert!(scale.is_none()&&color.is_none());
        (rgba,scale,color)=allocate();
        settle_discarded_cpu_rgba(true,true,false,&mut rgba,&mut scale,&mut color);
        assert_eq!(rgba_scratch_pitched_bytes(&rgba),0);assert!(scale.is_none()&&color.is_none());
        (rgba,scale,color)=allocate();
        settle_native_rgba_cache(false,true,&mut rgba,&mut scale,&mut color);
        assert_eq!(rgba_scratch_pitched_bytes(&rgba),bytes);assert!(scale.is_some()&&color.is_some());
        // A native interop failure after epoch supersession has no retry.
        settle_native_rgba_cache(false,false,&mut rgba,&mut scale,&mut color);
        assert_eq!(rgba_scratch_pitched_bytes(&rgba),0);assert!(scale.is_none()&&color.is_none());
    }

    #[test]
    fn successful_native_upload_retires_cpu_conversion_without_preempting_retry() {
        fn allocated(w:u32,h:u32) -> (ffmpeg::frame::Video, Option<Context>, Option<(i32,i32)>) {
            (ffmpeg::frame::Video::new(Pixel::RGBA,w,h),
             Some(Context::get(Pixel::YUV444P,w,h,Pixel::RGBA,w,h,Flags::BILINEAR).unwrap()),
             Some((ffmpeg::ffi::SWS_CS_ITU709 as i32,0)))
        }
        let (mut rgba,mut scale,mut color)=allocated(65,33);
        let before=rgba_scratch_pitched_bytes(&rgba);
        assert_eq!(before,rgba.stride(0) as u64*33);
        assert!(before>=65*33*4);
        let ptr=unsafe{(*rgba.as_ptr()).data[0]};
        // Unsuccessful native interop retains reusable same-frame fallback.
        settle_native_rgba_cache(false,true,&mut rgba,&mut scale,&mut color);
        assert_eq!(unsafe{(*rgba.as_ptr()).data[0]},ptr);
        assert_eq!(rgba_scratch_pitched_bytes(&rgba),before);
        assert!(scale.is_some()&&color.is_some());
        settle_native_rgba_cache(true,false,&mut rgba,&mut scale,&mut color);
        assert!(unsafe{rgba.is_empty()} && scale.is_none() && color.is_none());
        assert_eq!(rgba_scratch_pitched_bytes(&rgba),0);
        // Further native frames do no allocation or frame unref.
        settle_native_rgba_cache(true,false,&mut rgba,&mut scale,&mut color);
        assert_eq!(rgba_scratch_pitched_bytes(&rgba),0);
        // A later software source may allocate fresh, differently sized
        // backing. The common CPU-YUV/hide/idle retirement is identical.
        (rgba,scale,color)=allocated(17,15);
        assert_eq!(rgba_scratch_pitched_bytes(&rgba),rgba.stride(0) as u64*15);
        retire_rgba_cache(&mut rgba,&mut scale,&mut color);
        assert!(unsafe{rgba.is_empty()} && scale.is_none() && color.is_none());
    }
}


#[cfg(test)]
mod render_queue_tests {
    use super::*;

    #[test]
    #[ignore = "requires explicitly granted private surfaceless software EGL sandbox"]
    fn cpu_second_plane_upload_error_restores_state_and_retries_exact_frame() {
        use std::{ffi::{CStr,c_char},ptr::null_mut,
            sync::{Arc, Mutex, atomic::{AtomicU64}}};
        assert_eq!(std::env::var("MYVID_PRIVATE_GL_UPLOAD_TEST").as_deref(),Ok("1"));
        assert_eq!(std::env::var("LIBGL_ALWAYS_SOFTWARE").as_deref(),Ok("1"));
        for path in ["/dev/dri","/dev/nvidia0","/dev/nvidiactl","/dev/nvidia-uvm","/run/user","/home/a"] {
            assert!(!std::path::Path::new(path).exists(), "unexpected private sandbox path");
        }
        type Egl = *mut c_void;
        #[link(name="EGL")]
        extern "C" {
            fn eglGetPlatformDisplay(platform:u32, native:Egl, attrs:*const isize)->Egl;
            fn eglInitialize(display:Egl,major:*mut i32,minor:*mut i32)->u32;
            fn eglBindAPI(api:u32)->u32;
            fn eglChooseConfig(display:Egl,attrs:*const i32,config:*mut Egl,size:i32,count:*mut i32)->u32;
            fn eglCreateContext(display:Egl,config:Egl,share:Egl,attrs:*const i32)->Egl;
            fn eglCreatePbufferSurface(display:Egl,config:Egl,attrs:*const i32)->Egl;
            fn eglMakeCurrent(display:Egl,draw:Egl,read:Egl,context:Egl)->u32;
            fn eglDestroyContext(display:Egl,context:Egl)->u32;
            fn eglDestroySurface(display:Egl,surface:Egl)->u32;
            fn eglTerminate(display:Egl)->u32;
        }
        #[link(name="GL")]
        extern "C" {
            fn glGetString(name:u32)->*const u8;
            fn glGenTextures(n:i32,textures:*mut u32);
            fn glDeleteTextures(n:i32,textures:*const u32);
            fn glGenBuffers(n:i32,buffers:*mut u32);
            fn glDeleteBuffers(n:i32,buffers:*const u32);
            fn glTexImage2D(target:u32,level:i32,internal:i32,width:i32,height:i32,border:i32,format:u32,kind:u32,pixels:*const c_void);
            fn glGetTexImage(target:u32,level:i32,format:u32,kind:u32,pixels:*mut c_void);
        }
        struct Context { d:Egl,c:Egl,s:Egl }
        impl Drop for Context {
            fn drop(&mut self) { unsafe {
                if !self.d.is_null() {
                    eglMakeCurrent(self.d,null_mut(),null_mut(),null_mut());
                    if !self.s.is_null() { eglDestroySurface(self.d,self.s); }
                    if !self.c.is_null() { eglDestroyContext(self.d,self.c); }
                    eglTerminate(self.d);
                }
            }}
        }
        unsafe {
            let d=eglGetPlatformDisplay(0x31dd,null_mut(),std::ptr::null());
            assert!(!d.is_null());
            let mut gl=Context{d,c:null_mut(),s:null_mut()};
            let (mut major,mut minor)=(0,0);
            assert_ne!(eglInitialize(d,&mut major,&mut minor),0);
            assert_ne!(eglBindAPI(0x30a2),0); // OpenGL, not implicit GLES
            let mut cfg=null_mut();let mut count=0;
            let attrs=[0x3033,1,0x3040,8,0x3038]; // PBUFFER/OPENGL
            assert_ne!(eglChooseConfig(d,attrs.as_ptr(),&mut cfg,1,&mut count),0);
            assert_eq!(count,1);
            gl.c=eglCreateContext(d,cfg,null_mut(),[0x3098,3,0x30fb,3,0x30fd,1,0x3038].as_ptr());
            assert!(!gl.c.is_null());
            gl.s=eglCreatePbufferSurface(d,cfg,[0x3057,1,0x3056,1,0x3038].as_ptr());
            assert!(!gl.s.is_null());
            assert_ne!(eglMakeCurrent(d,gl.s,gl.s,gl.c),0);
            let renderer_name=glGetString(0x1f01);
            assert!(!renderer_name.is_null());
            assert!(CStr::from_ptr(renderer_name.cast::<c_char>()).to_string_lossy().to_lowercase().contains("llvmpipe"));
            let (mut gl_major,mut gl_minor)=(0,0);
            glGetIntegerv(0x821b,&mut gl_major);glGetIntegerv(0x821c,&mut gl_minor);
            assert!((gl_major,gl_minor)>=(3,3));
            assert_eq!(glGetError(),0);

            let frames:crate::playback::Frames=Arc::new(Mutex::new(Default::default()));
            let mut renderer=PlaybackRenderer {
                frames:frames.clone(),present_revision:Arc::new(AtomicU64::new(9)),
                bitmaps:Default::default(),subtitle_viewport:Default::default(),bitmap:None,rgba_fallback:Default::default(),row_receipt:None,
                current:None,transferred:ffmpeg::frame::Video::empty(),rgba:ffmpeg::frame::Video::empty(),
                scale:None,scale_color:None,reuse_rgba:true,desktop_packed_rgb:false,registered:None,textures:[0;2],context:null_mut(),
                cpu_upload:None,retry_transfer:false,gl_retry_used:false,norm16:false,vaapi:None,vaapi_rejected:None,
                importing:0,vaapi_dma_allowed:false,import_busy_at:None,
            };
            let mut frame=ffmpeg::frame::Video::new(ffmpeg::format::Pixel::YUV420P,16,16);
            for (plane,code) in [72,130,180].into_iter().enumerate() {
                frame.data_mut(plane).fill(code);
            }
            let retired=frames.lock().unwrap().park_latest(Some(crate::playback::PresentedFrame{epoch:9,pts:2.5,sample_aspect:1.0,frame}),9);
            assert!(retired.iter().all(Option::is_none));
            let mut info=PlaybackFrameInfo {
                width:0,height:0,ten_bit:0,pts:0.0,context:null_mut(),
                software:0,full_range:0,kr:0.0,kb:0.0,epoch:0,layout:0,shift:0,dma_buf:0,sample_aspect:0.0,
            };
            assert_eq!(my_video_next(&mut renderer,&mut info),1);
            assert_eq!((info.software,info.layout,info.width,info.height),(1,2,16,16));
            let exact=renderer.current.as_ref().unwrap().frame.as_ptr();

            const TARGET:u32=0x0de1;
            const PBO:u32=0x88ec;
            let mut textures=[0u32;4];let mut pbo=0u32;
            glGenTextures(4,textures.as_mut_ptr());
            assert!(textures.iter().all(|&v|v!=0));
            for (i,side) in [16,4,8].into_iter().enumerate() {
                glBindTexture(TARGET,textures[i]);
                glTexImage2D(TARGET,0,0x8229,side,side,0,0x1903,0x1401,std::ptr::null());
            }
            glBindTexture(TARGET,textures[3]);
            glGenBuffers(1,&mut pbo);glBindBuffer(PBO,pbo);assert_ne!(pbo,0);
            let keys=[0x8069,0x88ef,0x0cf2,0x0cf5,0x0cf3,0x0cf4];
            let expected=[textures[3] as i32,pbo as i32,31,8,2,3];
            for (&key,&value) in keys[2..].iter().zip(&expected[2..]) { glPixelStorei(key,value); }
            let check=|| {
                let mut actual=[0;6];
                for (&key,value) in keys.iter().zip(&mut actual) { glGetIntegerv(key,value); }
                assert_eq!(actual,expected);
                assert_eq!(glGetError(),0);
            };
            check();
            // Luma fits, but the actual second plane is only 4x4. GL rejects
            // the 8x8 sub-image; no test hook or simulated success/error.
            assert_eq!(my_video_upload(&mut renderer,textures[0],textures[1],textures[2]),-1);
            check();
            assert!(renderer.retry_transfer&&renderer.gl_retry_used&&renderer.cpu_upload.is_none());
            assert_eq!(renderer.current.as_ref().unwrap().frame.as_ptr(),exact);
            assert_eq!(my_video_next(&mut renderer,&mut info),1);
            assert_eq!((info.epoch,info.pts),(9,2.5));
            assert_eq!(renderer.current.as_ref().unwrap().frame.as_ptr(),exact);
            // Repair the deliberate undersize without changing the frame.
            glBindBuffer(PBO,0);glBindTexture(TARGET,textures[1]);
            glTexImage2D(TARGET,0,0x8229,8,8,0,0x1903,0x1401,std::ptr::null());
            glBindTexture(TARGET,textures[3]);glBindBuffer(PBO,pbo);
            check();
            assert_eq!(my_video_upload(&mut renderer,textures[0],textures[1],textures[2]),0);
            check();
            assert!(renderer.current.is_none()&&!renderer.retry_transfer&&!my_video_pending(&renderer));
            glPixelStorei(0x0d05,1); // PACK_ALIGNMENT for exact readback
            for (index,(side,code)) in [(16,72),(8,130),(8,180)].into_iter().enumerate() {
                let mut pixels=vec![0u8;side*side];
                glBindTexture(TARGET,textures[index]);
                glGetTexImage(TARGET,0,0x1903,0x1401,pixels.as_mut_ptr().cast());
                assert!(pixels.iter().all(|&v|v==code));
            }
            assert_eq!(glGetError(),0);
            // Real RGB24 -> swscale -> GL_RGBA8, then pause with an exact
            // prepared frame. Active reuse must preserve the allocation;
            // paused successful upload must free it, not invalidate GL.
            glBindBuffer(PBO,0);glBindTexture(TARGET,textures[0]);
            glTexImage2D(TARGET,0,0x8058,16,16,0,0x1908,0x1401,std::ptr::null());
            glBindTexture(TARGET,textures[3]);glBindBuffer(PBO,pbo);
            let enqueue_rgb=|code:[u8;3]|{
                let mut frame=ffmpeg::frame::Video::new(ffmpeg::format::Pixel::RGB24,16,16);
                let stride=frame.stride(0);
                for row in frame.data_mut(0).chunks_exact_mut(stride).take(16){
                    for pixel in row[..48].chunks_exact_mut(3){pixel.copy_from_slice(&code);}
                }
                frame.set_color_space(ffmpeg::color::Space::RGB);
                frame.set_color_range(ffmpeg::color::Range::Unspecified);
                let retired=frames.lock().unwrap().park_latest(Some(crate::playback::PresentedFrame{
                    epoch:9,pts:3.5,sample_aspect:1.,frame}),9);
                assert!(retired.iter().all(Option::is_none));
            };
            let read_rgb=|code:[u8;3]|{
                let mut pixels=vec![0u8;16*16*4];
                glBindTexture(TARGET,textures[0]);
                glGetTexImage(TARGET,0,0x1908,0x1401,pixels.as_mut_ptr().cast());
                assert!(pixels.chunks_exact(4).all(|v|v==[code[0],code[1],code[2],255]));
                glBindTexture(TARGET,textures[3]);check();
            };
            enqueue_rgb([18,52,86]);
            assert_eq!(my_video_next(&mut renderer,&mut info),1);
            assert_eq!(info.layout,0);
            let scratch=(*renderer.rgba.as_ptr()).data[0];
            assert!(!scratch.is_null()&&renderer.scale.is_some());
            assert_eq!(my_video_upload(&mut renderer,textures[0],0,0),0);
            assert_eq!((*renderer.rgba.as_ptr()).data[0],scratch);read_rgb([18,52,86]);
            enqueue_rgb([61,17,203]);
            assert_eq!(my_video_next(&mut renderer,&mut info),1);
            assert_eq!((*renderer.rgba.as_ptr()).data[0],scratch);
            my_video_set_rgba_reuse(&mut renderer,false);
            assert_eq!((*renderer.rgba.as_ptr()).data[0],scratch);
            assert_eq!(my_video_upload(&mut renderer,textures[0],0,0),0);
            assert_eq!(rgba_scratch_pitched_bytes(&renderer.rgba),0);
            assert!(renderer.scale.is_none()&&!my_video_pending(&renderer));
            read_rgb([61,17,203]);
            // A paused still/seek can upload another exact frame but may
            // not retain its CPU scratch. Returning to play re-admits reuse.
            enqueue_rgb([140,190,13]);
            assert_eq!(my_video_next(&mut renderer,&mut info),1);
            assert_eq!(my_video_upload(&mut renderer,textures[0],0,0),0);
            assert_eq!(rgba_scratch_pitched_bytes(&renderer.rgba),0);read_rgb([140,190,13]);
            my_video_set_rgba_reuse(&mut renderer,true);
            enqueue_rgb([7,22,123]);
            assert_eq!(my_video_next(&mut renderer,&mut info),1);
            assert_eq!(my_video_upload(&mut renderer,textures[0],0,0),0);
            assert!(rgba_scratch_pitched_bytes(&renderer.rgba)>0);read_rgb([7,22,123]);
            my_video_set_rgba_reuse(&mut renderer,false);
            assert_eq!(rgba_scratch_pitched_bytes(&renderer.rgba),0);read_rgb([7,22,123]);
            // The same real desktop GL target accepts native BGR byte
            // order. No scratch conversion or new texture is required.
            my_video_enable_desktop_packed_rgb(&mut renderer);
            my_video_set_rgba_reuse(&mut renderer,true);
            let enqueue_packed=|format:ffmpeg::format::Pixel,code:[u8;4]|{
                let mut frame=ffmpeg::frame::Video::new(format,16,16);
                let stride=frame.stride(0);
                let bytes = if format == ffmpeg::format::Pixel::RGBZ { code }
                    else { [code[2],code[1],code[0],code[3]] };
                for row in frame.data_mut(0).chunks_exact_mut(stride).take(16){
                    for pixel in row[..64].chunks_exact_mut(4){pixel.copy_from_slice(&bytes);}
                }
                frame.set_color_space(ffmpeg::color::Space::RGB);
                frame.set_color_range(ffmpeg::color::Range::JPEG);
                let data=(*frame.as_ptr()).data[0].cast_const();
                let retired=frames.lock().unwrap().park_latest(Some(crate::playback::PresentedFrame{
                    epoch:9,pts:4.5,sample_aspect:1.,frame}),9);
                assert!(retired.iter().all(Option::is_none));data
            };
            let read_packed=|code:[u8;4],alpha:bool|{
                let mut pixels=vec![0u8;16*16*4];
                glBindTexture(TARGET,textures[0]);
                glGetTexImage(TARGET,0,0x1908,0x1401,pixels.as_mut_ptr().cast());
                assert!(pixels.chunks_exact(4).all(|v|v[..3]==code[..3]&&(!alpha||v[3]==code[3])));
                glBindTexture(TARGET,textures[3]);check();
            };
            for (format,code,alpha) in [
                (ffmpeg::format::Pixel::RGBZ,[11,78,249,0x00],false),
                (ffmpeg::format::Pixel::BGRZ,[71,29,202,0x17],false),
                (ffmpeg::format::Pixel::BGRA,[23,217,98,0x51],true),
            ]{
                let data=enqueue_packed(format,code);
                assert_eq!(my_video_next(&mut renderer,&mut info),1);
                assert_eq!(info.layout,0);
                let plane=renderer.cpu_upload.as_ref().unwrap().planes[0].unwrap();
                let order = if format == ffmpeg::format::Pixel::RGBZ { 0x1908 } else { 0x80e1 };
                assert_eq!((plane.data,plane.format),(data,order));
                assert_eq!(rgba_scratch_pitched_bytes(&renderer.rgba),0);
                assert_eq!(my_video_upload(&mut renderer,textures[0],0,0),0);
                assert!(renderer.scale.is_none());
                read_packed(code,alpha);
            }
            // Current active software conversion still works when another
            // layout needs it, then direct BGR retires that backing.
            enqueue_rgb([199,17,39]);
            assert_eq!(my_video_next(&mut renderer,&mut info),1);
            assert_eq!(my_video_upload(&mut renderer,textures[0],0,0),0);
            assert!(rgba_scratch_pitched_bytes(&renderer.rgba)>0);
            read_rgb([199,17,39]);
            let data=enqueue_packed(ffmpeg::format::Pixel::BGRZ,[30,99,220,0]);
            assert_eq!(my_video_next(&mut renderer,&mut info),1);
            assert_eq!(renderer.cpu_upload.as_ref().unwrap().planes[0].unwrap().data,data);
            assert_eq!(rgba_scratch_pitched_bytes(&renderer.rgba),0);
            assert_eq!(my_video_upload(&mut renderer,textures[0],0,0),0);
            read_packed([30,99,220,0],false);
            // A context without desktop BGRA support retains the exact
            // previous conversion path, including paused scratch release.
            renderer.desktop_packed_rgb=false;
            my_video_set_rgba_reuse(&mut renderer,false);
            let _=enqueue_packed(ffmpeg::format::Pixel::BGRZ,[41,89,197,0]);
            assert_eq!(my_video_next(&mut renderer,&mut info),1);
            assert!(rgba_scratch_pitched_bytes(&renderer.rgba)>0);
            assert_eq!(renderer.cpu_upload.as_ref().unwrap().planes[0].unwrap().format,0x1908);
            assert_eq!(my_video_upload(&mut renderer,textures[0],0,0),0);
            assert_eq!(rgba_scratch_pitched_bytes(&renderer.rgba),0);
            read_rgb([41,89,197]);
            // An actual odd-size desktop RGBA8 target accepts exact
            // three-component row pitches with nontrivial unpack alignment;
            // RGB and BGR visible codes (including opaque alpha) are equal
            // across the owner's poisoned padding. No conversion backing.
            my_video_enable_desktop_packed_rgb(&mut renderer);
            my_video_set_rgba_reuse(&mut renderer,true);
            glBindBuffer(PBO,0);glBindTexture(TARGET,textures[0]);
            glTexImage2D(TARGET,0,0x8058,17,9,0,0x1908,0x1401,std::ptr::null());
            glBindTexture(TARGET,textures[3]);glBindBuffer(PBO,pbo);check();
            for format in [ffmpeg::format::Pixel::RGB24,ffmpeg::format::Pixel::BGR24] {
                for (pitch,align) in [(51,1),(52,2),(54,1),(56,4),(64,2),(96,1),(128,4)] {
                    let mut frame=ffmpeg::frame::Video::new(format,17,9);
                    frame.set_color_space(ffmpeg::color::Space::RGB);frame.set_color_range(ffmpeg::color::Range::JPEG);
                    (*frame.as_mut_ptr()).linesize[0]=pitch;
                    let plane=direct_full_packed_rgb(&frame,true).unwrap().planes[0].unwrap();
                    let data=plane.data;
                    // The exact validated active raster (not a padded final
                    // row) is the only byte range this upload can address.
                    let mut expected=Vec::with_capacity(17*9*4);
                    let bytes=std::slice::from_raw_parts_mut(data.cast_mut(),8*pitch as usize+17*3);
                    bytes.fill(0xdb);
                    for y in 0..9usize { for x in 0..17usize {
                        let code=[(x*19+y*3) as u8,(x*5+y*27) as u8,(x*31+y*13) as u8];
                        let offset=y*pitch as usize+x*3;
                        let store=if format==ffmpeg::format::Pixel::RGB24 {code}else{[code[2],code[1],code[0]]};
                        bytes[offset..offset+3].copy_from_slice(&store);
                        expected.extend_from_slice(&[code[0],code[1],code[2],255]);
                    }}
                    let retired=frames.lock().unwrap().park_latest(Some(crate::playback::PresentedFrame{
                        epoch:9,pts:5.,sample_aspect:1.,frame}),9);
                    assert!(retired.iter().all(Option::is_none));
                    assert_eq!(my_video_next(&mut renderer,&mut info),1);
                    let plane=renderer.cpu_upload.as_ref().unwrap().planes[0].unwrap();
                    assert_eq!((plane.data,plane.alignment,plane.row_pixels),(data,align,pitch/3));
                    assert_eq!(rgba_scratch_pitched_bytes(&renderer.rgba),0);
                    assert_eq!(my_video_upload(&mut renderer,textures[0],0,0),0);check();
                    let mut actual=vec![0u8;17*9*4];glBindTexture(TARGET,textures[0]);
                    glGetTexImage(TARGET,0,0x1908,0x1401,actual.as_mut_ptr().cast());
                    assert_eq!(actual,expected);glBindTexture(TARGET,textures[3]);check();
                }
            }
            // Repeat on a clean context with an exact active pitch and
            // changing pixels. A skipped upload cannot pass on stale data.
            glBindBuffer(PBO,0);
            for (&key, value) in keys[2..].iter().zip([0, 4, 0, 0]) { glPixelStorei(key,value); }
            for code in [15, 219] {
                let mut frame=ffmpeg::frame::Video::new(ffmpeg::format::Pixel::RGBA,17,9);
                (*frame.as_mut_ptr()).linesize[0]=17*4;
                frame.data_mut(0).fill(code);
                upload_cpu(cpu_planes::Upload::rgba(&frame).unwrap(),[textures[0],0,0]).unwrap();
                let mut actual=[0;6];
                for (&key,value) in keys.iter().zip(&mut actual) { glGetIntegerv(key,value); }
                assert_eq!(actual,[textures[3] as i32,0,0,4,0,0]);
                glBindTexture(TARGET,textures[0]);
                let mut pixels=[0u8;17*9*4];
                glGetTexImage(TARGET,0,0x1908,0x1401,pixels.as_mut_ptr().cast());
                assert!(pixels.iter().all(|v|*v==code));
                glBindTexture(TARGET,textures[3]);
            }
            glDeleteBuffers(1,&pbo);glDeleteTextures(4,textures.as_ptr());
            assert_eq!(glGetError(),0);
            drop(renderer);
            println!("CPU_UPLOAD_SECOND_PLANE_REAL_GL_ERROR_RECOVERY_PASS; PAUSED_RGBA_REAL_GL_RELEASE_PASS; DESKTOP_PACKED_BGR_REAL_GL_PASS; DESKTOP_RGB24_EXACT_ALIGNED_REAL_GL_PASS");
        }
    }
    #[test]
    fn failed_gl_allocation_retries_exact_frame_once_and_never_stale_epoch() {
        assert_eq!(std::mem::size_of::<PlaybackFrameInfo>(),80);
        assert_eq!(std::mem::offset_of!(PlaybackFrameInfo,sample_aspect),72);
        use std::sync::{Arc, Mutex, atomic::{AtomicU64,Ordering}};
        let frames:crate::playback::Frames=Arc::new(Mutex::new(Default::default()));
        let mut renderer=PlaybackRenderer {
            frames:frames.clone(),present_revision:Arc::new(AtomicU64::new(9)),
            bitmaps:Default::default(),subtitle_viewport:Default::default(),bitmap:None,rgba_fallback:Default::default(),row_receipt:None,
            current:None,transferred:ffmpeg::frame::Video::empty(),rgba:ffmpeg::frame::Video::empty(),
            scale:None,scale_color:None,reuse_rgba:true,desktop_packed_rgb:false,registered:None,textures:[0;2],context:std::ptr::null_mut(),
            cpu_upload:None,retry_transfer:false,gl_retry_used:false,norm16:false,vaapi:None,vaapi_rejected:None,
            importing:0,vaapi_dma_allowed:false,import_busy_at:None,
        };
        let mut info=PlaybackFrameInfo {
            width:0,height:0,ten_bit:0,pts:0.0,context:std::ptr::null_mut(),
            software:0,full_range:0,kr:0.0,kb:0.0,epoch:0,layout:0,shift:0,dma_buf:0,sample_aspect:0.0,
        };
        let enqueue=|epoch,pts| {
            let retired=frames.lock().unwrap().park_latest(Some(crate::playback::PresentedFrame{
                epoch,pts,sample_aspect:if epoch==9{1.5}else{0.5},frame:ffmpeg::frame::Video::new(ffmpeg::format::Pixel::YUV420P,16,16)
            }),epoch);
            assert!(retired.iter().all(Option::is_none));
        };
        enqueue(9,2.5);
        assert_eq!(unsafe{my_video_next(&mut renderer,&mut info)},1);
        let exact=unsafe { renderer.current.as_ref().unwrap().frame.as_ptr() };
        // y=0 is the failed Qt plane-allocation receipt: no GL call.
        assert_eq!(unsafe{my_video_upload(&mut renderer,0,0,0)},-1);
        assert!(renderer.gl_retry_used&&renderer.retry_transfer&&renderer.cpu_upload.is_none());
        assert_eq!(unsafe { renderer.current.as_ref().unwrap().frame.as_ptr() },exact);
        assert_eq!(unsafe{my_video_next(&mut renderer,&mut info)},1);
        assert_eq!((info.epoch,info.pts,info.sample_aspect),(9,2.5,1.5));
        assert_eq!(unsafe { renderer.current.as_ref().unwrap().frame.as_ptr() },exact);
        assert_eq!(unsafe{my_video_upload(&mut renderer,0,0,0)},-1);
        assert!(renderer.current.is_none()&&!renderer.retry_transfer);
        assert_eq!(unsafe{my_video_next(&mut renderer,&mut info)},0);

        // A fresh frame gets its own bounded admission; a seek between
        // prepare and failure may never re-admit the old exact AVFrame.
        enqueue(9,3.0);
        assert_eq!(unsafe{my_video_next(&mut renderer,&mut info)},1);
        assert!(!renderer.gl_retry_used);
        renderer.present_revision.store(10,Ordering::Release);
        assert_eq!(unsafe{my_video_upload(&mut renderer,0,0,0)},-1);
        assert!(renderer.current.is_none()&&!renderer.retry_transfer);
        enqueue(10,4.0);
        assert_eq!(unsafe{my_video_next(&mut renderer,&mut info)},1);
        // First replacement raster is identical, but its own geometry is
        // already available before any separately delivered UI snapshot.
        assert_eq!((info.epoch,info.width,info.height,info.sample_aspect),(10,16,16,0.5));
        assert_eq!(unsafe{my_video_upload(&mut renderer,0,0,0)},-1);
        renderer.present_revision.store(11,Ordering::Release);
        assert_eq!(unsafe{my_video_next(&mut renderer,&mut info)},0);
        assert!(renderer.current.is_none()&&!renderer.retry_transfer);
    }
    #[test]
    fn superseded_first_rgba_prepare_retires_scratch_before_any_gl_upload() {
        use std::sync::{Arc,Mutex,atomic::{AtomicU64,Ordering}};
        let frames:crate::playback::Frames=Arc::new(Mutex::new(Default::default()));
        let mut renderer=PlaybackRenderer {
            frames:frames.clone(),present_revision:Arc::new(AtomicU64::new(9)),
            bitmaps:Default::default(),subtitle_viewport:Default::default(),bitmap:None,rgba_fallback:Default::default(),row_receipt:None,
            current:None,transferred:ffmpeg::frame::Video::empty(),rgba:ffmpeg::frame::Video::empty(),
            scale:None,scale_color:None,reuse_rgba:true,desktop_packed_rgb:false,registered:None,textures:[0;2],context:std::ptr::null_mut(),
            cpu_upload:None,retry_transfer:false,gl_retry_used:false,norm16:false,vaapi:None,vaapi_rejected:None,
            importing:0,vaapi_dma_allowed:false,import_busy_at:None,
        };
        let mut info=PlaybackFrameInfo {
            width:0,height:0,ten_bit:0,pts:0.0,context:std::ptr::null_mut(),
            software:0,full_range:0,kr:0.0,kb:0.0,epoch:0,layout:0,shift:0,dma_buf:0,sample_aspect:0.0,
        };
        let mut frame=ffmpeg::frame::Video::new(ffmpeg::format::Pixel::RGB24,32,16);
        frame.data_mut(0).fill(0x52);
        let retired=frames.lock().unwrap().park_latest(Some(crate::playback::PresentedFrame{
            epoch:9,pts:2.5,sample_aspect:1.0,frame
        }),9);
        assert!(retired.iter().all(Option::is_none));
        assert_eq!(unsafe{my_video_next(&mut renderer,&mut info)},1);
        assert_eq!((info.layout,info.software,info.epoch),(0,1,9));
        assert!(rgba_scratch_pitched_bytes(&renderer.rgba)>=32*16*4&&renderer.scale.is_some());
        assert!(!renderer.gl_retry_used&&!renderer.retry_transfer);
        // No valid GL texture or GL context is needed: the epoch fence
        // rejects before allocation/upload on the very first prepared frame.
        renderer.present_revision.store(10,Ordering::Release);
        assert_eq!(unsafe{my_video_upload(&mut renderer,0,0,0)},-1);
        assert_eq!(rgba_scratch_pitched_bytes(&renderer.rgba),0);
        assert!(renderer.scale.is_none()&&renderer.scale_color.is_none()&&renderer.current.is_none()
            &&renderer.cpu_upload.is_none()&&!renderer.retry_transfer);
        assert_eq!(unsafe{my_video_next(&mut renderer,&mut info)},0);
    }
    #[test]
    fn exhausted_or_superseded_rgba_retry_retires_conversion_scratch() {
        use std::sync::{Arc,Mutex,atomic::{AtomicU64,Ordering}};
        let frames:crate::playback::Frames=Arc::new(Mutex::new(Default::default()));
        let mut renderer=PlaybackRenderer {
            frames:frames.clone(),present_revision:Arc::new(AtomicU64::new(9)),
            bitmaps:Default::default(),subtitle_viewport:Default::default(),bitmap:None,rgba_fallback:Default::default(),row_receipt:None,
            current:None,transferred:ffmpeg::frame::Video::empty(),rgba:ffmpeg::frame::Video::empty(),
            scale:None,scale_color:None,reuse_rgba:true,desktop_packed_rgb:false,registered:None,textures:[0;2],context:std::ptr::null_mut(),
            cpu_upload:None,retry_transfer:false,gl_retry_used:false,norm16:false,vaapi:None,vaapi_rejected:None,
            importing:0,vaapi_dma_allowed:false,import_busy_at:None,
        };
        let mut info=PlaybackFrameInfo {
            width:0,height:0,ten_bit:0,pts:0.0,context:std::ptr::null_mut(),
            software:0,full_range:0,kr:0.0,kb:0.0,epoch:0,layout:0,shift:0,dma_buf:0,sample_aspect:0.0,
        };
        let enqueue=|epoch|{
            let mut frame=ffmpeg::frame::Video::new(ffmpeg::format::Pixel::RGB24,32,16);
            frame.data_mut(0).fill(0x52);
            let retired=frames.lock().unwrap().park_latest(Some(crate::playback::PresentedFrame{
                epoch,pts:2.5,sample_aspect:1.0,frame
            }),epoch);
            assert!(retired.iter().all(Option::is_none));
        };
        fn scratch(r:&PlaybackRenderer)->u64{rgba_scratch_pitched_bytes(&r.rgba)}
        fn retired(r:&PlaybackRenderer){
            assert_eq!(scratch(r),0);
            assert!(r.scale.is_none()&&r.scale_color.is_none()&&r.current.is_none()&&!r.retry_transfer&&r.cpu_upload.is_none());
        }
        enqueue(9);
        assert_eq!(unsafe{my_video_next(&mut renderer,&mut info)},1);
        assert_eq!((info.layout,info.software),(0,1));
        let bytes=scratch(&renderer);
        assert!(bytes>=32*16*4&&renderer.scale.is_some());
        let rgba_ptr=unsafe{(*renderer.rgba.as_ptr()).data[0]};
        let exact=unsafe{renderer.current.as_ref().unwrap().frame.as_ptr()};
        unsafe{my_video_set_rgba_reuse(&mut renderer,false)};
        assert!(!renderer.reuse_rgba&&renderer.cpu_upload.is_some());
        assert_eq!(scratch(&renderer),bytes);
        assert_eq!(unsafe{(*renderer.rgba.as_ptr()).data[0]},rgba_ptr);
        // Zero texture means allocation failure before any GL call.
        assert_eq!(unsafe{my_video_upload(&mut renderer,0,0,0)},-1);
        assert!(renderer.retry_transfer&&renderer.gl_retry_used);
        unsafe{my_video_set_rgba_reuse(&mut renderer,true);my_video_set_rgba_reuse(&mut renderer,false)};
        assert_eq!(unsafe{renderer.current.as_ref().unwrap().frame.as_ptr()},exact);
        assert_eq!(scratch(&renderer),bytes);
        assert_eq!(unsafe{my_video_next(&mut renderer,&mut info)},1);
        assert_eq!(unsafe{(*renderer.rgba.as_ptr()).data[0]},rgba_ptr);
        assert_eq!(unsafe{renderer.current.as_ref().unwrap().frame.as_ptr()},exact);
        assert_eq!(unsafe{my_video_upload(&mut renderer,0,0,0)},-1);
        retired(&renderer);
        assert_eq!(unsafe{my_video_next(&mut renderer,&mut info)},0);
        retired(&renderer);

        // A previously completed active conversion is retired on pause,
        // without consuming any pending native/subtitle/GL owner.
        unsafe{my_video_set_rgba_reuse(&mut renderer,true)};
        renderer.rgba=ffmpeg::frame::Video::new(ffmpeg::format::Pixel::RGBA,32,16);
        renderer.scale=Some(ffmpeg::software::scaling::Context::get(
            ffmpeg::format::Pixel::RGB24,32,16,ffmpeg::format::Pixel::RGBA,32,16,
            ffmpeg::software::scaling::Flags::BILINEAR).unwrap());
        assert!(scratch(&renderer)>0);
        unsafe{my_video_set_rgba_reuse(&mut renderer,false)};
        retired(&renderer);
        unsafe{my_video_set_rgba_reuse(&mut renderer,true)};
        assert!(renderer.reuse_rgba);retired(&renderer);

        // Supersession can retire the exact retry before its next prepare.
        enqueue(9);
        assert_eq!(unsafe{my_video_next(&mut renderer,&mut info)},1);
        assert!(scratch(&renderer)>0);
        assert_eq!(unsafe{my_video_upload(&mut renderer,0,0,0)},-1);
        renderer.present_revision.store(10,Ordering::Release);
        assert_eq!(unsafe{my_video_next(&mut renderer,&mut info)},0);
        retired(&renderer);

        // Or after retry preparation, but before the caller uploads it.
        enqueue(10);
        assert_eq!(unsafe{my_video_next(&mut renderer,&mut info)},1);
        assert_eq!(unsafe{my_video_upload(&mut renderer,0,0,0)},-1);
        assert_eq!(unsafe{my_video_next(&mut renderer,&mut info)},1);
        assert!(scratch(&renderer)>0);
        renderer.present_revision.store(11,Ordering::Release);
        assert_eq!(unsafe{my_video_upload(&mut renderer,0,0,0)},-1);
        retired(&renderer);
    }
    #[test]
    fn render_busy_subtitle_preserves_receipt_and_retries_without_waiting() {
        use std::sync::{Arc, Mutex, atomic::{AtomicU64}, mpsc};
        use std::time::Duration;
        fn cue(id:u64)->Arc<crate::playback::BitmapCue>{
            Arc::new(crate::playback::BitmapCue{
                id,width:1,height:1,rect:[0.1,0.2,0.3,0.4],rgba:vec![id as u8,0,0,255],authored_viewport:None,
            })
        }
        let first=cue(17);
        let second=cue(23);
        let bitmaps:crate::playback::Bitmaps=Arc::new(Mutex::new(Some(first.clone())));
        let mut renderer=PlaybackRenderer {
            frames:Default::default(),present_revision:Arc::new(AtomicU64::new(9)),
            bitmaps:bitmaps.clone(),subtitle_viewport:Default::default(),bitmap:None,rgba_fallback:Default::default(),row_receipt:None,
            current:None,transferred:ffmpeg::frame::Video::empty(),rgba:ffmpeg::frame::Video::empty(),
            scale:None,scale_color:None,reuse_rgba:true,desktop_packed_rgb:false,registered:None,textures:[0;2],context:std::ptr::null_mut(),
            cpu_upload:None,retry_transfer:false,gl_retry_used:false,norm16:false,vaapi:None,vaapi_rejected:None,
            importing:0,vaapi_dma_allowed:false,import_busy_at:None,
        };
        let mut info=NativeSubtitleInfo{id:0,width:0,height:0,x:0.,y:0.,w:0.,h:0.,rgba:std::ptr::null()};
        assert_eq!(unsafe{my_video_subtitle(&mut renderer,&mut info)},1);
        assert_eq!((info.id,info.rgba),(17,first.rgba.as_ptr()));
        // Keep the actual shared lock owned by a publisher until the GUI
        // reports its observation. A two-second rescue turns a blocking
        // implementation into a bounded, deterministic failure.
        std::thread::scope(|scope|{
            let (held_tx,held_rx)=mpsc::sync_channel(1);
            let (release_tx,release_rx)=mpsc::sync_channel(1);
            let bitmaps=&bitmaps;
            let second=second.clone();
            let holder=scope.spawn(move||{
                let mut held=bitmaps.lock().unwrap();
                *held=Some(second);
                held_tx.send(()).unwrap();
                release_rx.recv_timeout(Duration::from_secs(2)).is_ok()
            });
            held_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            let before=(info.id,info.width,info.height,info.x,info.y,info.w,info.h,info.rgba);
            let status=unsafe{my_video_subtitle(&mut renderer,&mut info)};
            let after=(info.id,info.width,info.height,info.x,info.y,info.w,info.h,info.rgba);
            let kept=renderer.bitmap.as_ref().is_some_and(|b|Arc::ptr_eq(b,&first));
            let released=release_tx.send(()).is_ok();
            let held_until_release=holder.join().unwrap();
            assert_eq!(status,-2,"subtitle receipt blocked or observed while publisher held its lock");
            assert!(kept&&released&&held_until_release);
            assert_eq!(before,after);
        });
        // The next read receives the exact current cue, not a cloned pixel
        // allocation; a repeated read does not churn ownership.
        assert_eq!(unsafe{my_video_subtitle(&mut renderer,&mut info)},1);
        assert_eq!((info.id,info.rgba),(23,second.rgba.as_ptr()));
        assert_eq!(Arc::strong_count(&first),1);
        let count=Arc::strong_count(&second);
        assert_eq!(unsafe{my_video_subtitle(&mut renderer,&mut info)},1);
        assert_eq!(Arc::strong_count(&second),count);
        bitmaps.lock().unwrap().take();
        assert_eq!(unsafe{my_video_subtitle(&mut renderer,&mut info)},0);
        assert!(renderer.bitmap.is_none());
        assert_eq!(Arc::strong_count(&second),1);
        *bitmaps.lock().unwrap()=Some(first.clone());
        assert_eq!(unsafe{my_video_subtitle(&mut renderer,&mut info)},1);
        let poisoned=std::panic::catch_unwind(std::panic::AssertUnwindSafe(||{
            let _held=bitmaps.lock().unwrap();
            panic!("synthetic bitmap publisher poison");
        }));
        assert!(poisoned.is_err());
        let before=(info.id,info.rgba);
        assert_eq!(unsafe{my_video_subtitle(&mut renderer,&mut info)},-1);
        assert_eq!((info.id,info.rgba),before);
        assert!(renderer.bitmap.is_none());
    }

    #[test]
    fn authored_subtitle_viewport_rejects_stale_upload_and_accepts_current_arc(){
        use std::sync::{Arc,Mutex,atomic::{AtomicU64,Ordering}};
        let demand=Arc::new(crate::native::ass::ViewportDemand::default());
        assert!(demand.update(640,360));let one=demand.receipt();demand.consume_wake();
        let cue=|id:u64,tag:Option<u64>|Arc::new(crate::playback::BitmapCue{
            id,width:1,height:1,rect:[0.1,0.2,0.3,0.4],rgba:vec![id as u8,0,0,255],
            authored_viewport:tag.map(AtomicU64::new),
        });
        let first=cue(17,Some(one.raw()));
        let bitmaps:crate::playback::Bitmaps=Arc::new(Mutex::new(Some(first.clone())));
        let mut renderer=PlaybackRenderer{
            frames:Default::default(),present_revision:Arc::new(AtomicU64::new(9)),
            bitmaps:bitmaps.clone(),subtitle_viewport:demand.clone(),bitmap:None,rgba_fallback:Default::default(),row_receipt:None,
            current:None,transferred:ffmpeg::frame::Video::empty(),rgba:ffmpeg::frame::Video::empty(),
            scale:None,scale_color:None,reuse_rgba:true,desktop_packed_rgb:false,registered:None,textures:[0;2],context:std::ptr::null_mut(),
            cpu_upload:None,retry_transfer:false,gl_retry_used:false,norm16:false,vaapi:None,vaapi_rejected:None,
            importing:0,vaapi_dma_allowed:false,import_busy_at:None,
        };
        let mut info=NativeSubtitleInfo{id:0,width:0,height:0,x:0.,y:0.,w:0.,h:0.,rgba:std::ptr::null()};
        assert_eq!(unsafe{my_video_subtitle(&mut renderer,&mut info)},1);
        assert_eq!((info.id,info.rgba),(17,first.rgba.as_ptr()));
        assert!(demand.update(800,450));let two=demand.receipt();demand.consume_wake();
        let superseded=cue(23,Some(two.raw())); // prepared for an intermediate size
        assert!(demand.update(1024,576));let three=demand.receipt();demand.consume_wake();
        *bitmaps.lock().unwrap()=Some(superseded.clone());
        assert!(!unsafe{my_video_pending(&renderer)},"stale result must not create repaint loop");
        assert!(!unsafe{my_video_subtitle_receipt_current(&renderer,17)});
        assert_eq!(unsafe{my_video_subtitle(&mut renderer,&mut info)},-3,"await exact actor readiness, not lock retry");
        assert_eq!((info.id,info.rgba),(17,first.rgba.as_ptr()));
        assert!(Arc::ptr_eq(renderer.bitmap.as_ref().unwrap(),&first));
        // Same current geometry can retag an existing Arc, with no upload
        // identity or allocation change.
        first.authored_viewport.as_ref().unwrap().store(three.raw(),Ordering::Release);
        *bitmaps.lock().unwrap()=Some(first.clone());
        assert_eq!(unsafe{my_video_subtitle(&mut renderer,&mut info)},1);
        assert_eq!((info.id,info.rgba),(17,first.rgba.as_ptr()));
        assert!(unsafe{my_video_subtitle_receipt_current(&renderer,17)});
        let current=cue(29,Some(three.raw()));
        *bitmaps.lock().unwrap()=Some(current.clone());
        assert!(unsafe{my_video_pending(&renderer)});
        assert_eq!(unsafe{my_video_subtitle(&mut renderer,&mut info)},1);
        assert_eq!((info.id,info.rgba),(29,current.rgba.as_ptr()));
        // Native bitmap cues do not depend on the authored viewport size.
        let native=cue(31,None);
        *bitmaps.lock().unwrap()=Some(native.clone());
        assert!(demand.update(320,180));demand.consume_wake();
        assert_eq!(unsafe{my_video_subtitle(&mut renderer,&mut info)},1);
        assert_eq!((info.id,info.rgba),(31,native.rgba.as_ptr()));
    }

    #[test]
    fn render_busy_queue_preserves_frame_and_retries_without_waiting() {
        use std::sync::{Arc, Mutex, atomic::{AtomicU64}};
        let frames:crate::playback::Frames=Arc::new(Mutex::new(Default::default()));
        let mut renderer=PlaybackRenderer {
            frames:frames.clone(),present_revision:Arc::new(AtomicU64::new(9)),
            bitmaps:Default::default(),subtitle_viewport:Default::default(),bitmap:None,rgba_fallback:Default::default(),row_receipt:None,
            current:None,transferred:ffmpeg::frame::Video::empty(),rgba:ffmpeg::frame::Video::empty(),
            scale:None,scale_color:None,reuse_rgba:true,desktop_packed_rgb:false,registered:None,textures:[0;2],context:std::ptr::null_mut(),
            cpu_upload:None,retry_transfer:false,gl_retry_used:false,norm16:false,vaapi:None,vaapi_rejected:None,
            importing:0,vaapi_dma_allowed:false,import_busy_at:None,
        };
        let mut info=PlaybackFrameInfo {
            width:0,height:0,ten_bit:0,pts:0.0,context:std::ptr::null_mut(),
            software:0,full_range:0,kr:0.0,kb:0.0,epoch:0,layout:0,shift:0,dma_buf:0,sample_aspect:0.0,
        };
        let mut held=frames.lock().unwrap();
        let retired=held.park_latest(Some(crate::playback::PresentedFrame{
            epoch:9,pts:2.5,sample_aspect:1.0,frame:ffmpeg::frame::Video::new(ffmpeg::format::Pixel::YUV420P,16,16)
        }),9);
        assert!(retired.iter().all(Option::is_none));
        // Same-thread ownership deterministically exercises WouldBlock;
        // an accidental blocking lock would deadlock this bounded test.
        assert_eq!(unsafe{my_video_next(&mut renderer,&mut info)},-2);
        assert!(held.has_epoch(9)&&renderer.current.is_none()&&!renderer.retry_transfer);
        drop(held);drop(retired);
        assert_eq!(unsafe{my_video_next(&mut renderer,&mut info)},1);
        let got=&info;
        assert_eq!((got.epoch,got.pts,got.width,got.height),(9,2.5,16,16));
        assert!(!frames.lock().unwrap().is_some());
        assert_eq!(unsafe{my_video_next(&mut renderer,&mut info)},0);
        // No duplicate dequeue. The exact current frame stays owned until
        // upload/retirement, and poisoning cannot produce an endless retry.
        assert_eq!(renderer.current.as_ref().unwrap().pts,2.5);
        let poisoned=std::panic::catch_unwind(std::panic::AssertUnwindSafe(||{
            let _held=frames.lock().unwrap();
            panic!("synthetic queue poison");
        }));
        assert!(poisoned.is_err());
        assert_eq!(unsafe{my_video_next(&mut renderer,&mut info)},-1);
        assert_eq!(renderer.current.as_ref().unwrap().pts,2.5);
    }
}
