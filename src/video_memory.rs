//! Numeric-only public FFmpeg metadata. No opaque driver/decoder pool
//! accounting and no AVFrame/AVBufferRef retention by diagnostics.
use ffmpeg_next::{self as ffmpeg, ffi::*};

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct Pool {
    pub shape_known: u64,
    pub width: u64,
    pub height: u64,
    // FFmpeg initial_pool_size is configuration, NOT allocation. Zero
    // means unspecified/dynamic; the driver's actual count is unknown.
    pub initial_count_known: u64,
    pub initial_count: u64,
}
impl Pool {
    fn from_context(c: &AVHWFramesContext) -> Self {
        Self::from_shape(c.width, c.height, c.initial_pool_size)
    }
    fn from_shape(width: i32, height: i32, initial_count: i32) -> Self {
        Self {
            shape_known: u64::from(width > 0 && height > 0),
            width: positive(width),
            height: positive(height),
            initial_count_known: u64::from(initial_count > 0),
            initial_count: positive(initial_count),
        }
    }
}
fn positive(v: i32) -> u64 { u64::from(u32::try_from(v).unwrap_or(0)) }

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct FrameMemory {
    pub known: u64,
    pub width: u64,
    pub height: u64,
    pub backend: u64, // 0 unknown, 1 software, 2 CUDA, 3 VAAPI
    pub format_known: u64,
    pub format: u64, // FFmpeg AVPixelFormat code for actual data layout
    pub component_depth: u64, // 0 unknown
    pub pitch0: u64, // actual linesize magnitude, 0 unknown/not exposed
    pub pitch1: u64,
    pub pitch2: u64,
    pub pitch3: u64,
    pub output_pool: Pool,
    // relation at last frame receipt to codec's public HWFramesContext:
    // 0 unobservable, 1 same context, 2 distinct. No pointers exported.
    pub pool_relation: u64,
}
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct CoreMemory {
    pub actor_snapshot_known: u64,
    pub decoder_present: u64,
    pub coded_known: u64,
    pub coded_width: u64,
    pub coded_height: u64,
    pub codec_pool: Pool,
    pub last_frame: FrameMemory,
    // These are application-owned queue counts, not FFmpeg internal
    // reorder/reference/decoder queues or additional decoder surfaces.
    pub actor_next_count: u64,
    pub actor_compressed_count: u64,
    pub actor_compressed_bytes: u64,
    pub presentation_queue_known: u64,
    pub presentation_queue_count: u64,
    pub presentation_queue_limit: u64,
}
impl FrameMemory {
    // Called only for a successful actor-owned receive. Public AVFrame
    // metadata and immutable pool shape, no mapping/query/ref/alloc. The
    // pixel descriptor lookup is only needed on format changes.
    pub fn observe(&mut self, decoder: &ffmpeg::decoder::Video, frame: &ffmpeg::frame::Video) {
        unsafe {
            let codec = &*decoder.as_ptr();
            self.observe_frame(context_ptr(codec.hw_frames_ctx), frame);
        }
    }
    // codec_pool is borrowed from the caller's live decoder, used only
    // as an identity during this call.
    unsafe fn observe_frame(&mut self, codec_pool: *const AVHWFramesContext, frame: &ffmpeg::frame::Video) {
            let f = &*frame.as_ptr();
            let raw: AVPixelFormat = frame.format().into();
            let output_pool = context_ptr(f.hw_frames_ctx);
            let output = output_pool.as_ref();
            let layout = output.map_or(raw, |p| p.sw_format);
            let format = positive(layout as i32);
            let format_known = u64::from((layout as i32) >= 0);
            let component_depth = if self.format_known == format_known && self.format == format {
                self.component_depth
            } else {
                av_pix_fmt_desc_get(layout).as_ref()
                    .filter(|d| d.flags & AV_PIX_FMT_FLAG_HWACCEL as u64 == 0)
                    .and_then(|d| d.comp.get(..usize::from(d.nb_components)))
                    .and_then(|c| c.iter().map(|v| positive(v.depth)).max()).unwrap_or(0)
            };
            let backend = match raw {
                AVPixelFormat::AV_PIX_FMT_CUDA => 2,
                AVPixelFormat::AV_PIX_FMT_VAAPI => 3,
                _ if output.is_none() => 1,
                _ => 0,
            };
            let next = Self {
                known: u64::from(f.width > 0 && f.height > 0),
                width: positive(f.width), height: positive(f.height),
                backend, format_known, format, component_depth,
                pitch0: u64::from(f.linesize[0].unsigned_abs()),
                pitch1: u64::from(f.linesize[1].unsigned_abs()),
                pitch2: u64::from(f.linesize[2].unsigned_abs()),
                pitch3: u64::from(f.linesize[3].unsigned_abs()),
                output_pool: output.map_or_else(Pool::default, Pool::from_context),
                pool_relation: if codec_pool.is_null() || output_pool.is_null() { 0 }
                    else if codec_pool == output_pool { 1 } else { 2 },
            };
            if *self != next { *self = next; }
    }
}
// Pointer is only used while owning the corresponding codec/frame ref.
unsafe fn context_ptr(reference: *mut AVBufferRef) -> *const AVHWFramesContext {
    reference.as_ref().map_or(std::ptr::null(), |r| r.data.cast::<AVHWFramesContext>() as *const _)
}
impl CoreMemory {
    pub fn read(snapshot: &std::sync::Mutex<crate::snapshot::Snapshot>,
                frames: &std::sync::Mutex<crate::playback::FrameQueue>,
                revision: &std::sync::atomic::AtomicU64) -> Self {
        use std::sync::atomic::Ordering;
        let epoch = revision.load(Ordering::Acquire);
        let mut stats = Self::default();
        if let Ok(snapshot) = snapshot.try_lock() {
            if snapshot.revision == epoch { stats = snapshot.video_memory; }
        }
        let due = frames.try_lock().ok().map(|queue| queue.memory_counts());
        if revision.load(Ordering::Acquire) != epoch { stats = Self::default(); }
        if let Some((count,limit)) = due {
            stats.presentation_queue_known = 1;
            stats.presentation_queue_count = count as u64;
            stats.presentation_queue_limit = limit as u64;
        }
        stats
    }
    pub fn decoder(decoder: &ffmpeg::decoder::Video, last_frame: FrameMemory) -> Self {
        unsafe {
            let c = &*decoder.as_ptr();
            Self {
                actor_snapshot_known: 1, decoder_present: 1,
                coded_known: u64::from(c.coded_width > 0 && c.coded_height > 0),
                coded_width: positive(c.coded_width), coded_height: positive(c.coded_height),
                codec_pool: context_ptr(c.hw_frames_ctx).as_ref().map_or_else(Pool::default, Pool::from_context),
                last_frame,
                ..Self::default()
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn numeric_snapshot_rejects_stale_epoch_and_never_waits_for_busy_owners() {
        use std::sync::{Mutex, atomic::{AtomicU64,Ordering}};
        let mut snapshot = crate::snapshot::Snapshot::default();
        snapshot.revision = 2;
        snapshot.video_memory = CoreMemory { actor_snapshot_known: 1, decoder_present: 1,
            coded_known: 1, coded_width: 1920, coded_height: 1088, ..CoreMemory::default() };
        let snapshots = Mutex::new(snapshot);
        let frames = Mutex::new(crate::playback::FrameQueue::default());
        let epoch = AtomicU64::new(2);
        let current = CoreMemory::read(&snapshots,&frames,&epoch);
        assert_eq!((current.coded_width,current.coded_height,current.presentation_queue_known,current.presentation_queue_count),(1920,1088,1,0));
        let held=frames.lock().unwrap();
        assert_eq!(CoreMemory::read(&snapshots,&frames,&epoch).presentation_queue_known,0);
        drop(held);
        let held=snapshots.lock().unwrap();
        let busy=CoreMemory::read(&snapshots,&frames,&epoch);
        assert_eq!((busy.actor_snapshot_known,busy.presentation_queue_known),(0,1));
        drop(held);
        epoch.store(3,Ordering::Release);
        let stale=CoreMemory::read(&snapshots,&frames,&epoch);
        assert_eq!((stale.actor_snapshot_known,stale.coded_width,stale.presentation_queue_known),(0,0,1));
    }
    #[test]
    fn public_pool_configuration_never_claims_allocated_count() {
        let dynamic = Pool::from_shape(1920,1088,0);
        assert_eq!(dynamic, Pool { shape_known: 1, width: 1920, height: 1088, ..Pool::default() });
        let configured = Pool::from_shape(1920,1088,16);
        assert_eq!((configured.initial_count_known, configured.initial_count), (1, 16));
        assert_eq!(Pool::from_shape(1920,1088,-1), dynamic);
    }
    #[test]
    fn last_frame_reports_actual_software_layout_and_pitch_without_pool() {
        let mut m = FrameMemory::default();
        let eight = ffmpeg::frame::Video::new(ffmpeg::format::Pixel::YUV420P, 17, 15);
        unsafe { m.observe_frame(std::ptr::null(), &eight); }
        assert_eq!((m.width,m.height,m.backend,m.format_known,m.component_depth),(17,15,1,1,8));
        assert_eq!(m.pitch0,eight.stride(0) as u64);
        assert_eq!(m.pitch1,eight.stride(1) as u64);
        assert_eq!(m.output_pool,Pool::default());
        let old=m;
        unsafe { m.observe_frame(std::ptr::null(), &eight); }
        assert_eq!(m,old);
        let ten=ffmpeg::frame::Video::new(ffmpeg::format::Pixel::YUV420P10LE,19,13);
        unsafe { m.observe_frame(std::ptr::null(), &ten); }
        assert_eq!((m.width,m.height,m.component_depth,m.pitch0),(19,13,10,ten.stride(0) as u64));
    }
}
