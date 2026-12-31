use crate::snapshot::{List, PlaylistRow, Snapshot, PropertySink, replace_text};
use crate::cache_time::{self,Bytes,IndexPoint,Observation,Observations,Projection};
use crate::native::{
    decoder_worker_count, open_decoder_for_rate, AtempoPcm, AudioPcm, RealtimeAudioSink, SubtitleBitmap, SubtitleCue, SubtitleDecoder,
};
use crate::native::ass::{AssChange, AssFontSink, AssRenderer, ViewportDemand, ViewportReceipt, MAX_EVENTS_BYTES, MAX_EVENT_COUNT};
use crate::seek_control::{Request as SeekRequest, SeekControl};
#[cfg(any(test, feature = "qa"))]
use crate::native::HwMemoryProfile;
#[cfg(any(test, feature = "qa"))]
macro_rules! qa_bool { ($value:expr) => { $value }; }
#[cfg(not(any(test, feature = "qa")))]
macro_rules! qa_bool { ($value:expr) => { false }; }
use ffmpeg_next as ffmpeg;
mod dash_io;
mod video_choice;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

pub struct PresentedFrame {
    pub epoch: u64,
    pub pts: f64,
    pub sample_aspect: f64,
    pub frame: ffmpeg::frame::Video,
}
impl PresentedFrame {
    // Geometry belongs to this exact queued frame, not to the later UI
    // status snapshot. A valid frame SAR wins; older decoders/containers
    // may only report SAR on the decoder context.
    fn from_decoder(epoch: u64, pts: f64, frame: ffmpeg::frame::Video, decoder_sar: ffmpeg::Rational) -> Self {
        // Reject both malformed signs and unknown zero denominators before
        // division. Individual i32-positive operands fit exactly in f64;
        // even their largest ratio times a u32 raster remains finite.
        let positive = |sar: ffmpeg::Rational| {
            (sar.numerator() > 0 && sar.denominator() > 0)
                .then(|| f64::from(sar.numerator()) / f64::from(sar.denominator()))
        };
        let sample_aspect = positive(frame.aspect_ratio())
            .or_else(|| positive(decoder_sar))
            .unwrap_or(1.0);
        Self { epoch, pts, sample_aspect, frame }
    }
}
#[cfg(test)]
#[test]
fn queued_presentation_sample_aspect_is_frame_owned() {
    let make = || {
        let mut f = ffmpeg::frame::Video::empty();
        f.set_width(640); f.set_height(360);
        f
    };
    let old = PresentedFrame::from_decoder(7, 0.0, make(), ffmpeg::Rational(2, 1));
    let replacement = PresentedFrame::from_decoder(8, 0.0, make(), ffmpeg::Rational(1, 2));
    let mut queue = FrameQueue::default();
    queue.submit(old);
    let _retired = queue.park_latest(Some(replacement), 8);
    let next = queue.take().unwrap();
    assert_eq!((next.epoch, next.frame.width(), next.frame.height(), next.sample_aspect), (8, 640, 360, 0.5));
    let mut frame = make();
    unsafe { (*frame.as_mut_ptr()).sample_aspect_ratio = ffmpeg::ffi::AVRational { num: 4, den: 3 }; }
    let explicit = PresentedFrame::from_decoder(9, 0.0, frame, ffmpeg::Rational(2, 1));
    assert_eq!(explicit.sample_aspect, 4.0 / 3.0);
    for (num, den) in [(0, 1), (1, 0), (-2, 1), (2, -1), (-2, -1)] {
        let mut frame = make();
        unsafe { (*frame.as_mut_ptr()).sample_aspect_ratio = ffmpeg::ffi::AVRational { num, den }; }
        let f = PresentedFrame::from_decoder(10, 0.0, frame, ffmpeg::Rational(num, den));
        assert_eq!(f.sample_aspect, 1.0);
        let mut frame = make();
        unsafe { (*frame.as_mut_ptr()).sample_aspect_ratio = ffmpeg::ffi::AVRational { num, den }; }
        let f = PresentedFrame::from_decoder(11, 0.0, frame, ffmpeg::Rational(5, 4));
        assert_eq!(f.sample_aspect, 1.25);
    }
    let extreme = PresentedFrame::from_decoder(12, 0.0, make(), ffmpeg::Rational(i32::MAX, 1));
    assert_eq!(extreme.sample_aspect, f64::from(i32::MAX));
}

/// Two due frames at most: allow brief render jitter without allowing
/// unbounded decoded-video latency or an unbounded hardware surface pool.
#[derive(Default)]
pub struct FrameQueue {
    // The two slots live inside the existing shared mutex allocation.
    // Only move frame owners here, never the underlying sample buffers.
    due: [Option<PresentedFrame>; 2],
    dequeued: u64,
    invalidated: u64,
    #[cfg(any(test, feature = "qa"))]
    one_frame_probe: bool,
}
impl FrameQueue {
    pub fn take(&mut self) -> Option<PresentedFrame> {
        let frame = self.due[0].take()?;
        self.due[0] = self.due[1].take();
        self.dequeued = self.dequeued.saturating_add(1);
        Some(frame)
    }
    pub fn is_some(&self) -> bool {
        self.due[0].is_some()
    }
    fn len(&self) -> usize {
        usize::from(self.due[0].is_some()) + usize::from(self.due[1].is_some())
    }
    pub(crate) fn has_epoch(&self,epoch:u64)->bool{
        self.due.iter().flatten().any(|frame|frame.epoch==epoch)
    }
    /// Withdrawn surfaces retain only the latest due native frame, with
    /// no visible drop/overwrite receipt and no display-fd wake. A still
    /// returned by the renderer competes by epoch/PTS with the queue.
    #[must_use = "retired decoder surfaces must be dropped after unlocking the queue"]
    pub(crate) fn park_latest(&mut self,frame:Option<PresentedFrame>,epoch:u64)->[Option<PresentedFrame>;3]{
        // At most two queued frames plus one renderer/pump candidate. Move
        // every superseded surface out without unref under this mutex.
        let mut retired=[None,None,None];
        let mut used=0;
        let mut latest:Option<PresentedFrame>=None;
        let mut retire=|frame:PresentedFrame|{retired[used]=Some(frame);used+=1;};
        for current in frame.into_iter().chain(std::mem::take(&mut self.due).into_iter().flatten()){
            if current.epoch==epoch&&latest.as_ref().is_none_or(|f|current.pts>=f.pts){
                if let Some(old)=latest.replace(current){retire(old);}
            }else{retire(current);}
        }
        self.due[0] = latest;
        retired
    }
    // The queue is mechanically capped at two due frames. Transfer the
    // owned surfaces to the caller so driver-backed unref runs after the
    // mutex unlock, not while the display is contending for that lock.
    fn clear(&mut self) -> [Option<PresentedFrame>;2] {
        self.invalidated = self.invalidated.saturating_add(self.len() as u64);
        std::mem::take(&mut self.due)
    }
    #[cfg(any(test, feature = "qa"))]
    pub(crate) fn memory_counts(&self) -> (usize, usize) { (self.len(), self.limit()) }
    fn limit(&self) -> usize {
        #[cfg(any(test, feature = "qa"))]
        if self.one_frame_probe { return 1; }
        2
    }
    fn full(&self) -> bool {
        self.due[self.limit() - 1].is_some()
    }
    fn submit(&mut self, frame: PresentedFrame) -> Option<PresentedFrame> {
        if !self.is_some() || self.limit() == 1 {
            return self.due[0].replace(frame);
        }
        // With one queued frame the second slot is empty. Otherwise
        // advance the second owner and return the evicted first owner.
        let previous = self.due[1].replace(frame)?;
        self.due[0].replace(previous)
    }
}
pub type Frames = Arc<Mutex<FrameQueue>>;

// Visibility withdrawal may race a source or seek generation change.
// Capture the epoch only after owning the queue; never drain a replacement
// published by the producer while the GUI was waiting for the old epoch.
fn park_withdrawn_locked(mut queue: std::sync::MutexGuard<'_, FrameQueue>,
    revision: &AtomicU64, current: &mut Option<PresentedFrame>) -> bool {
    let epoch = revision.load(Ordering::Acquire);
    let retired = queue.park_latest(current.take(), epoch);
    let parked = queue.has_epoch(epoch);
    drop(queue);
    drop(retired);
    parked
}

pub(crate) fn try_park_withdrawn(frames: &Frames, revision: &AtomicU64,
    current: &mut Option<PresentedFrame>) -> bool {
    if let Ok(queue) = frames.try_lock() {
        return park_withdrawn_locked(queue, revision, current);
    }
    // A busy producer owns the queue. Keep the exact renderer-owned frame
    // (if any) for the next hidden snapshot/exposure, but never retain stale
    // decoder storage. The existing visibility event compacts the queue.
    let epoch = revision.load(Ordering::Acquire);
    if current.as_ref().is_some_and(|frame| frame.epoch != epoch) {
        drop(current.take());
    }
    current.is_some()
}

fn park_hidden_actor(frames: &Frames, revision: &AtomicU64, visible: &AtomicBool) {
    if !visible.load(Ordering::Acquire) {
        if let Ok(queue) = frames.lock() {
            if !visible.load(Ordering::Acquire) {
                park_withdrawn_locked(queue, revision, &mut None);
            }
        }
    }
}


#[cfg(test)]
mod withdrawn_tests {
    use super::*;
    fn frame(epoch:u64, pts:f64) -> PresentedFrame {
        PresentedFrame { epoch, pts, sample_aspect:1.0,
            frame:ffmpeg::frame::Video::new(ffmpeg::format::Pixel::YUV420P,16,16) }
    }
    #[test]
    fn withdrawn_busy_preserves_new_generation_and_drops_only_stale_current() {
        let frames:Frames = Arc::new(Mutex::new(FrameQueue::default()));
        let revision = AtomicU64::new(8);
        let mut current = Some(frame(8, 1.0));
        let mut producer = frames.lock().unwrap();
        assert!(producer.submit(frame(8, 2.0)).is_none());
        assert!(producer.submit(frame(8, 3.0)).is_none());
        // Same-thread held lock: the production GUI helper must never wait.
        assert!(try_park_withdrawn(&frames, &revision, &mut current));
        assert_eq!((producer.len(),producer.dequeued,producer.invalidated),(2,0,0));
        revision.store(9,Ordering::Release);
        let retired=producer.park_latest(Some(frame(9,4.0)),9);
        let address=producer.due[0].as_ref().unwrap().frame.data(0).as_ptr();
        assert!(!try_park_withdrawn(&frames,&revision,&mut current));
        assert!(current.is_none());
        assert_eq!((producer.len(),producer.due[0].as_ref().unwrap().epoch,producer.dequeued,producer.invalidated),(1,9,0,0));
        drop(producer);drop(retired);
        assert!(try_park_withdrawn(&frames,&revision,&mut current));
        let mut queue=frames.lock().unwrap();
        assert_eq!((queue.len(),queue.dequeued,queue.invalidated),(1,0,0));
        let exact=queue.take().unwrap();
        assert_eq!((exact.epoch,exact.pts,exact.frame.data(0).as_ptr()),(9,4.0,address));
    }
    #[test]
    fn withdrawn_actor_then_existing_hidden_retry_keeps_one_exact_latest_frame() {
        let frames:Frames = Arc::new(Mutex::new(FrameQueue::default()));
        let revision = AtomicU64::new(9);
        let visible = AtomicBool::new(false);
        let mut current=Some(frame(9,4.0));
        let address=current.as_ref().unwrap().frame.data(0).as_ptr();
        let mut producer=frames.lock().unwrap();
        assert!(producer.submit(frame(9,2.0)).is_none());
        assert!(producer.submit(frame(9,3.0)).is_none());
        assert!(!try_park_withdrawn(&frames,&revision,&mut None)); // no known replacement while locked
        assert!(try_park_withdrawn(&frames,&revision,&mut current));
        assert_eq!(producer.len(),2);
        drop(producer);
        park_hidden_actor(&frames,&revision,&visible);
        { let queue=frames.lock().unwrap();
          assert_eq!((queue.len(),queue.due[0].as_ref().unwrap().pts,queue.dequeued,queue.invalidated),(1,3.0,0,0)); }
        // Existing hidden state delivery, without re-exposure.
        assert!(try_park_withdrawn(&frames,&revision,&mut current));
        assert!(current.is_none());
        let mut queue=frames.lock().unwrap();
        assert_eq!((queue.len(),queue.dequeued,queue.invalidated),(1,0,0));
        let exact=queue.take().unwrap();
        assert_eq!((exact.pts,exact.frame.data(0).as_ptr()),(4.0,address));
    }
    #[test]
    fn delayed_hidden_actor_event_does_not_compact_visible_queue() {
        let frames:Frames = Arc::new(Mutex::new(FrameQueue::default()));
        let revision = AtomicU64::new(9);
        let visible = AtomicBool::new(true);
        { let mut queue=frames.lock().unwrap();
          assert!(queue.submit(frame(9,2.0)).is_none());
          assert!(queue.submit(frame(9,3.0)).is_none()); }
        park_hidden_actor(&frames,&revision,&visible);
        let queue=frames.lock().unwrap();
        assert_eq!((queue.len(),queue.dequeued,queue.invalidated),(2,0,0));
    }
}

const MAX_CONSECUTIVE_CORRUPT_VIDEO_ERRORS: u8 = 32;

#[derive(Default)]
struct VideoCorruption {
    consecutive: u8,
    discarded: u64,
}

impl VideoCorruption {
    fn recover(&mut self, error: ffmpeg::Error) -> Result<(), ffmpeg::Error> {
        if error != ffmpeg::Error::InvalidData
            || self.consecutive == MAX_CONSECUTIVE_CORRUPT_VIDEO_ERRORS
        {
            return Err(error);
        }
        self.consecutive += 1;
        self.discarded = self.discarded.saturating_add(1);
        Ok(())
    }
}

struct Video {
    stream: usize,
    time_base: f64,
    decoder: ffmpeg::decoder::Video,
    backend: &'static str,
    attached_picture: bool,
    progressive_nonref_codec: bool,
    nonref_prefix_open: bool,
    nonref_decoder_active: bool,
    #[cfg(any(test, feature = "qa"))]
    hw_memory: Option<HwMemoryProfile>,
    #[cfg(any(test, feature = "qa"))]
    frame_memory: crate::video_memory::FrameMemory,
    corruption: VideoCorruption,
    next: Option<(ffmpeg::frame::Video, f64)>,
    receive_scratch: Option<ffmpeg::frame::Video>,
    rate: f64,
    snap_cfr: bool,
    snap_last_pts: Option<f64>,
    next_pts: f64,
    last_due_pts: Option<f64>,
    sealed: bool,
    drained: bool,
}
enum AudioProcessor {
    Resample(AudioPcm),
    Stretch(AtempoPcm),
}
struct Audio {
    stream: usize,
    time_base: f64,
    decoder: ffmpeg::decoder::Audio,
    decoded: ffmpeg::frame::Audio,
    processor: Option<AudioProcessor>,
    format: Option<(
        ffmpeg::format::Sample,
        ffmpeg::ChannelLayout,
        u32,
        f64,
        bool,
    )>,
    adjusted: Vec<u8>,
    next_at: Option<f64>,
    next: Option<(std::ops::Range<usize>, f64)>,
    next_rate: f64,
    rate_drain: bool,
    processor_has_output: bool,
    sealed: bool,
    drained: bool,
    sink: Option<RealtimeAudioSink>,
    sink_creations: u64,
    diagnostic_sink_written: u64,
    diagnostic_rate_boundary: Option<(f64, u64, f64)>,
    reconnect_audio_at: Option<Instant>,
    audio_not_writable_since: Option<Instant>,
    last_write: Option<(Instant, f64)>,
}
struct AudioWrite {
    played: u64,
    decoded: u64,
    start: f64,
    rate: f64,
}
pub struct BitmapCue {
    pub id: u64,
    pub width: u32,
    pub height: u32,
    pub rect: [f32; 4],
    pub rgba: Vec<u8>,
    // Only native authored ASS pixels depend on this physical viewport.
    // A no-change libass projection may retag the same Arc and bytes.
    pub(crate) authored_viewport: Option<AtomicU64>,
}
impl BitmapCue {
    pub(crate) fn viewport_current(&self,demand:&ViewportDemand)->bool {
        self.authored_viewport.as_ref().is_none_or(|v| v.load(Ordering::Acquire)==demand.receipt().raw())
    }
    fn viewport_receipt(&self)->u64 {
        self.authored_viewport.as_ref().map_or(0,|v|v.load(Ordering::Acquire))
    }
}
pub type Bitmaps = Arc<Mutex<Option<Arc<BitmapCue>>>>;
fn publish_subtitle_bitmap(bitmaps:&Bitmaps,shown_id:&mut u64,shown_viewport:&mut u64,
    demand:&ViewportDemand,bitmap:Option<Arc<BitmapCue>>){
    if bitmap.as_ref().is_some_and(|b|!b.viewport_current(demand)){return}
    let id=bitmap.as_ref().map_or(0,|b|b.id);
    let viewport=bitmap.as_ref().map_or(0,|b|b.viewport_receipt());
    if id!=*shown_id{
        if let Ok(mut shown)=bitmaps.lock(){
            if bitmap.as_ref().is_some_and(|b|!b.viewport_current(demand)){return}
            let retired=std::mem::replace(&mut *shown,bitmap);
            *shown_id=id;*shown_viewport=viewport;
            drop(shown);drop(retired);
        }
    }else{
        *shown_viewport=viewport;
    }
}
static BITMAP_ID: AtomicU64 = AtomicU64::new(0);
const BITMAP_BUDGET: usize = 16 * 1024 * 1024;
const MAX_CONSECUTIVE_BAD_CAPTIONS: u8 = 8;
// Exact demux identity on the same opened, regular local input. Unknown
// packet positions are never retained over a seek.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AssPacketStamp { position: isize, pts: i64, duration: i64 }
impl AssPacketStamp {
    fn from_packet(packet:&ffmpeg::Packet)->Option<Self> {
        let position=packet.position();
        let duration=packet.duration();
        // Unknown/nonpositive packet duration can synthesize a five-second
        // fallback in the decoder; it is not a proven spanning event.
        if position<0||duration<=0{return None;}
        Some(Self{position,pts:packet.pts()?,duration})
    }
}
struct Cue {
    at: f64,
    until: f64,
    text: String,
    bitmap: Option<Arc<BitmapCue>>,
    ass_events: Vec<String>,
    ass_animated: bool,
    seek_stamp: Option<AssPacketStamp>,
    seek_carried: bool,
}
struct Subtitle {
    stream: usize,
    decoder: SubtitleDecoder,
    cues: VecDeque<Cue>,
    bitmap_bytes: usize,
    consecutive_bad_captions: u8,
    ass_header: Option<Vec<u8>>,
    ass_renderer: Option<AssRenderer>,
    ass_bytes: usize,
    ass_count: usize,
    ass_revision: u64,
    ass_active: u128,
    ass_bitmap: Option<Arc<BitmapCue>>,
    ass_failed: bool,
    retained_ass: usize,
}
struct External<T> {
    path: String,
    input: ffmpeg::format::context::Input,
    track: T,
    end: bool,
    pending: Option<ffmpeg::Packet>,
    // Qualification belongs to this opened context, never a later path
    // stat. A failed seek/reopen invalidates it for this owner.
    regular_local: bool,
}
/// Decoder admission is distinct from input/demux failure. Keep only the
/// first actual attempted track failure; no source URL or metadata is retained.
struct DecoderOpenFailure {
    kind: &'static str,
    stream: usize,
    codec: &'static str,
    cause: ffmpeg::Error,
}
impl std::fmt::Display for DecoderOpenFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} stream {} ({}) decoder: {}", self.kind, self.stream, self.codec, self.cause)
    }
}
enum MediaOpenFailure {
    Input(ffmpeg::Error),
    Decoder(DecoderOpenFailure),
}
impl From<ffmpeg::Error> for MediaOpenFailure {
    fn from(error: ffmpeg::Error) -> Self { Self::Input(error) }
}
fn attempt_initial_decoder<'a, T>(
    stream: ffmpeg::Stream<'a>, kind: &'static str,
    first_failure: &mut Option<DecoderOpenFailure>,
    decoder: impl FnOnce(ffmpeg::Stream<'a>) -> Result<T, ffmpeg::Error>,
) -> Option<T> {
    let index = stream.index() + 1; // Same one-based ID as the track picker.
    let codec = stream.parameters().id().name();
    match decoder(stream) {
        Ok(value) => Some(value),
        Err(cause) => {
            if first_failure.is_none() {
                *first_failure = Some(DecoderOpenFailure { kind, stream: index, codec, cause });
            }
            None
        }
    }
}
struct File {
    input: ffmpeg::format::context::Input,
    duration: f64,
    start: f64,
    regular_local: bool,
    regular_local_mov: bool,
    progressive_mov: bool,
    indexed_container: bool,
    cache_observations:Option<Observations>,
    video: Option<Video>,
    audio: Option<Audio>,
    subtitle: Option<Subtitle>,
    external_audio: Option<External<Audio>>,
    external_subtitle: Option<External<Subtitle>>,
    tracks: List<Value>,
    pending: Option<ffmpeg::Packet>,
    deferred_audio: VecDeque<(ffmpeg::Packet, usize)>,
    deferred_audio_bytes: usize,
    // HLS fMP4 can present an entire fragment's video run before its audio.
    // Keep only encoded video packets, never extra GPU surfaces.
    hls_interleave: bool,
    deferred_video: VecDeque<(ffmpeg::Packet, usize)>,
    deferred_video_bytes: usize,
    deferred_video_peak_bytes: usize,
    deferred_video_peak_packets: usize,
    eof: bool,
    title: String,
    title_is_metadata:bool,
}
impl File {
    fn cache_track(&self)->Option<(usize,f64,Option<f64>)>{
        if let Some(v)=self.video.as_ref().filter(|v|!v.attached_picture){
            return Some((v.stream,v.time_base,(v.snap_cfr&&v.rate>0.).then_some(1./v.rate)));
        }
        self.audio.as_ref().map(|a|(a.stream,a.time_base,None))
    }
    fn observe_packet(&mut self,packet:&ffmpeg::Packet){
        if self.cache_observations.is_none(){return}
        let Some((stream,base,frame_duration))=self.cache_track()else{return};
        if stream!=packet.stream()||!base.is_finite()||base<=0.{return}
        let Some(pts)=packet.pts()else{return};
        let duration=if packet.duration()>0{packet.duration() as f64*base}else if let Some(d)=frame_duration{d}else{return};
        self.cache_observations.as_mut().unwrap().note(stream,packet.position(),packet.size(),pts as f64*base-self.start,duration);
    }
    fn cache_probe(&self,at:f64)->Option<Observation>{
        let(stream,_,_)=self.cache_track()?;
        self.cache_observations.as_ref()?.probe(stream,at)
    }
    fn cache_projection(&self,at:f64,probe:Option<Observation>,cursor:Option<Bytes>,media:Option<Bytes>,length:Option<u64>)->Projection{
        if length.is_some_and(|len|len>0&&cursor==Some((0,len))){return Projection::whole(self.duration)}
        let mut result=Projection::default();
        let Some((stream,base,_))=self.cache_track()else{return result};
        let Some(observed)=self.cache_observations.as_ref()else{return result};
        let mut windows=[(0,0);2];let mut n=0;
        for window in [cursor,media].into_iter().flatten(){
            if !windows[..n].contains(&window){windows[n]=window;n+=1;}
        }
        let windows=&windows[..n];
        observed.map(stream,windows,self.duration,&mut result);
        result.current=probe.map(|p|(p.time,windows.iter().any(|&w|cache_time::contains(w,p.bytes))));
        if self.indexed_container&&base.is_finite()&&base>0.{
            if let Some(track)=self.input.stream(stream){
                // FFmpeg owns and may mutate the index on demux calls. This
                // read runs on the actor, between calls; no pointer escapes.
                let raw=unsafe{track.as_ptr().cast_mut()};
                let count=unsafe{ffmpeg::ffi::avformat_index_get_entries_count(raw)}.max(0) as usize;
                for &window in windows{
                    cache_time::map_index(count,|i|{
                        let entry=unsafe{ffmpeg::ffi::avformat_index_get_entry(raw,i as i32).as_ref()}?;
                        if entry.pos<0||entry.timestamp==ffmpeg::ffi::AV_NOPTS_VALUE{return None}
                        Some(IndexPoint{pos:entry.pos as u64,time:entry.timestamp as f64*base-self.start})
                    },window,at,self.duration,&mut result);
                }
            }
        }
        observed.reconcile(stream,windows,self.duration,&mut result);
        result
    }
    // FFmpeg owns this demux index. Only copy the keyframe identity; no
    // packet, index entry pointer or second index is retained by the actor.
    fn indexed_cut(&self, target: f64) -> Option<(i64, i64)> {
        if !self.regular_local && !self.indexed_container {
            return None;
        }
        let video = self.video.as_ref()?;
        if !video.time_base.is_finite() || video.time_base <= 0.0 {
            return None;
        }
        let stream = self.input.stream(video.stream)?;
        let timestamp = ((target + self.start) / video.time_base).floor() as i64;
        unsafe {
            let entry = ffmpeg::ffi::avformat_index_get_entry_from_timestamp(
                stream.as_ptr().cast_mut(),
                timestamp,
                ffmpeg::ffi::AVSEEK_FLAG_BACKWARD,
            ).as_ref()?;
            if entry.pos < 0 || entry.timestamp == ffmpeg::ffi::AV_NOPTS_VALUE
                || entry.flags() & ffmpeg::ffi::AVINDEX_KEYFRAME == 0
            {
                return None;
            }
            Some((entry.pos, entry.timestamp))
        }
    }

    fn same_seek_cut(&self, earlier: f64, later: f64) -> bool {
        match (self.indexed_cut(earlier), self.indexed_cut(later)) {
            (Some(a), Some(b)) => a == b,
            // No reliable index is common on streaming and some inputs.
            // Keep the prior small, bounded candidate rule in that case.
            _ => (earlier - later).abs() <= 0.250,
        }
    }
}

struct ExternalTrack {
    id: usize,
    path: String,
    kind: ffmpeg::media::Type,
    info: Value,
    selected: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct QueueRowId(u64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolutionRequest {
    pub(crate) source: std::sync::Arc<str>,
    pub(crate) row: QueueRowId,
    pub(crate) epoch: u64,
    pub(crate) selection: u64,
}

pub(crate) struct ResolvedQueueRow {
    pub(crate) path: String,
    pub(crate) name: String,
    pub(crate) direct: bool,
    pub(crate) provisional: bool,
    pub(crate) bookmark: Option<crate::bookmarks::Key>,
}

struct Entry {
    row: PlaylistRow,
    row_id: QueueRowId,
    group: Option<(QueueRowId, u64)>,
    deferred: Option<std::sync::Arc<str>>,
    direct: bool,
    external: Vec<ExternalTrack>,
    // Explicit selections belong to the playlist entry, not the next file's
    // automatic language policy. "no" is a real saved choice.
    track_choices: [Option<String>; 3],
    resume_at: f64,
    bookmark: Option<crate::bookmarks::Key>,
}
impl Entry {
    // A failed external caption remains listed and can still be selected by
    // the user. Clear both sources of automatic restore for this ID only.
    fn forget_failed_external_subtitle(&mut self, id: usize) -> bool {
        let Some(track) = self.external.iter_mut()
            .find(|track| track.id == id && track.kind == ffmpeg::media::Type::Subtitle)
        else { return false; };
        track.selected = false;
        if self.track_choices[2].as_deref().and_then(|choice| choice.parse::<usize>().ok()) == Some(id) {
            self.track_choices[2] = None;
        }
        true
    }
}

const UNVERIFIED_COLD_SEEK:&str="Cannot seek beyond buffered media: the server does not verify byte ranges";
const ADAPTIVE_CHILD_REFUSED:&str="Adaptive child could not be opened safely. Authenticated or redirected child resources require a supported direct HLS URL.";
fn admitted_child_refused(path:&str,error:ffmpeg::Error)->bool {
    error == (ffmpeg::Error::Other { errno: ffmpeg::error::EACCES })
        && crate::transport::admitted_hls_origin(path).is_some()
}

// A registered own RAM route is a local reader of the already admitted
// transport, not another origin. Do not impose an independent five-second
// socket deadline/reconnect on it: the producer owns its bounded idle,
// validator and retry decisions and publishes terminal close/cancellation.
// Direct adaptive or unrelated HTTP inputs retain their existing policy.
fn owns_cache_read_policy(path:&str,direct:bool)->bool{
    !direct && crate::transport::is_ram_cache_route(path)
}

fn open_input(
    path: &str,
    direct: bool,
    revision: &Arc<AtomicU64>,
    epoch: u64,
    seek: &Arc<SeekControl>,
) -> Result<ffmpeg::format::context::Input, ffmpeg::Error> {
    let mut options = ffmpeg::Dictionary::new();
    let owned_cache = owns_cache_read_policy(path,direct);
    if !owned_cache && (direct || path.starts_with("https://") || path.starts_with("http://")) {
        for (k, v) in [
            ("rw_timeout", "5000000"),
            ("reconnect", "1"),
            ("reconnect_on_network_error", "1"),
            ("reconnect_on_http_error", "5xx"),
            ("reconnect_delay_max", "5"),
            ("reconnect_max_retries", "3"),
            // The actual top-level HTTP open owns the same interactive 5xx
            // retry policy as adaptive children. A large Retry-After would
            // otherwise reject an otherwise retryable transient response.
            // 429 and authentication responses are not in the retry class.
            ("reconnect_delay_total_max", "5"),
            ("respect_retry_after", "0"),
        ] {
            options.set(k, v);
        }
    }
    // A regular local demux seek/read can finish its current syscall; the
    // actor checks the very latest ticket before decoding or publishing.
    // Interrupting local AVIO mid-packet can leave a partial cached packet
    // (e.g. truncated MP4 NAL units). Keep interrupt-driven supersession
    // for network, pipes, and other potentially stalled input protocols.
    let interrupt_for_seek = owned_cache || direct
        || !std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file());
    let revision = Arc::clone(revision);
    let seek = Arc::clone(seek);
    let interrupt = move || revision.load(Ordering::Acquire) != epoch
        || (interrupt_for_seek && (seek.interrupted(epoch) || seek.interrupt_pause_read()));
    if let Some(origin) = crate::transport::admitted_hls_origin(path) {
        dash_io::open_admitted_hls(path, &origin, interrupt, options)
    } else if dash_io::candidate(path, direct) {
        dash_io::open(path, interrupt, options)
    } else {
        ffmpeg::format::input_with_interrupt_and_dictionary(path, interrupt, options)
    }
}

fn read_pack(
    packet: &mut ffmpeg::Packet,
    input: &mut ffmpeg::format::context::Input,
    seek: &SeekControl,
) -> (Result<(), ffmpeg::Error>, bool) {
    let read = seek.begin_pause_read();
    dash_io::begin(input);
    let result = packet.read(input);
    (dash_io::finish(input, result), read.fired())
}

/// The interrupt may leave FFmpeg's AVIO read side marked EOF/EXIT. A
/// subsequent *explicit* seek rebuilds the parser/codec timeline; do not
/// clear other transport errors or continue an arbitrary half-read frame.
fn clear_interrupted_io(input: &mut ffmpeg::format::context::Input) {
    unsafe {
        let io = (*input.as_mut_ptr()).pb;
        if !io.is_null() && (*io).error == i32::from(ffmpeg::Error::Exit) {
            (*io).error = 0;
            (*io).eof_reached = 0;
        }
    }
}

/// AVDiscard applies to a whole decoder. Only enter NONREF on a freshly
/// flushed progressive AVC/HEVC timeline. FFmpeg n9.1 HEVC discards
/// explicitly non-reference NAL types before decoding them, not arbitrary
/// B pictures. Once we see any packet that could
/// cover the target (including reordered, malformed or unknown timing),
/// return to the normal decoder and never re-enter for this demux seek.
fn packet_is_wholly_early(packet: &ffmpeg::Packet, cutoff_ticks: i64) -> bool {
    !packet.is_corrupt() && packet.duration() > 0
        && packet.pts().zip(packet.dts()).is_some_and(|(pts, dts)| {
            pts.max(dts).checked_add(packet.duration()).is_some_and(|end| end < cutoff_ticks)
        })
}

impl Video {
    fn new(stream: ffmpeg::Stream, hw: &str) -> Result<Self, ffmpeg::Error> {
        let rate = f64::from(stream.avg_frame_rate());
        let nominal_rate = f64::from(stream.rate());
        let snap_cfr = rate.is_finite() && rate > 0.0 && nominal_rate.is_finite()
            && (rate - nominal_rate).abs() <= rate * 0.000001;
        let attached_picture = stream.disposition().contains(ffmpeg::format::stream::Disposition::ATTACHED_PIC);
        let params = stream.parameters();
        let progressive_nonref_codec = unsafe {
            let spec = &*params.as_ptr();
            spec.field_order == ffmpeg::ffi::AVFieldOrder::AV_FIELD_PROGRESSIVE
                && ((params.id() == ffmpeg::codec::Id::H264
                    && spec.codec_tag == u32::from_le_bytes(*b"avc1")
                    && spec.format == ffmpeg::ffi::AVPixelFormat::AV_PIX_FMT_YUV420P as i32)
                || (params.id() == ffmpeg::codec::Id::HEVC
                    && [u32::from_le_bytes(*b"hvc1"), u32::from_le_bytes(*b"hev1")].contains(&spec.codec_tag)
                    && ((spec.profile == ffmpeg::ffi::AV_PROFILE_HEVC_MAIN
                         && spec.format == ffmpeg::ffi::AVPixelFormat::AV_PIX_FMT_YUV420P as i32)
                        || (spec.profile == ffmpeg::ffi::AV_PROFILE_HEVC_MAIN_10
                         && spec.format == ffmpeg::ffi::AVPixelFormat::AV_PIX_FMT_YUV420P10LE as i32))))
        };
        let (decoder, backend) =
            open_decoder_for_rate(params, hw, if attached_picture { 0.0 } else { rate })?;
        Ok(Self {
            stream: stream.index(),
            time_base: f64::from(stream.time_base()),
            decoder,
            backend,
            attached_picture,
            progressive_nonref_codec,
            nonref_prefix_open: false,
            nonref_decoder_active: false,
            #[cfg(any(test, feature = "qa"))]
            hw_memory: HwMemoryProfile::from_env(),
            #[cfg(any(test, feature = "qa"))]
            frame_memory: Default::default(),
            corruption: VideoCorruption::default(),
            next: None,
            receive_scratch: None,
            snap_cfr: snap_cfr && !attached_picture,
            snap_last_pts: None,
            next_pts: 0.0,
            last_due_pts: None,
            sealed: false,
            drained: false,
            rate: if rate.is_finite() && rate > 0.0 {
                rate
            } else {
                25.0
            },
        })
    }
    fn prepare_nonref(&mut self, packet: &ffmpeg::Packet, cutoff: Option<i64>) -> bool {
        if !self.nonref_prefix_open {
            return false;
        }
        if !cutoff.is_some_and(|ticks| packet_is_wholly_early(packet, ticks)) {
            self.end_nonref_prefix();
            return false;
        }
        if !self.nonref_decoder_active {
            // Hardware video uses one codec worker. Never change skip mode
            // with asynchronously scheduled FFmpeg frame-decoder workers.
            unsafe {
                (*self.decoder.as_mut_ptr()).skip_frame = ffmpeg::ffi::AVDiscard::AVDISCARD_NONREF;
            }
            self.nonref_decoder_active = true;
        }
        true
    }

    fn end_nonref_prefix(&mut self) {
        self.nonref_prefix_open = false;
        if self.nonref_decoder_active {
            self.snap_last_pts = None;
            unsafe {
                (*self.decoder.as_mut_ptr()).skip_frame = ffmpeg::ffi::AVDiscard::AVDISCARD_DEFAULT;
            }
            self.nonref_decoder_active = false;
        }
    }

    // Discarded preroll or late frames never leave the decoder thread.
    // Return all buffers (including hardware surfaces) immediately and
    // retain only the same empty AVFrame used for EAGAIN receives.
    fn discard_next(&mut self) {
        if let Some((mut frame, _)) = self.next.take() {
            debug_assert!(self.receive_scratch.is_none());
            unsafe { ffmpeg::ffi::av_frame_unref(frame.as_mut_ptr()); }
            self.receive_scratch = Some(frame);
        }
    }

    fn receive(&mut self, start: f64) -> Result<bool, ffmpeg::Error> {
        if self.next.is_some() || self.drained {
            return Ok(false);
        }
        let mut frame = self.receive_scratch.take().unwrap_or_else(ffmpeg::frame::Video::empty);
        match self.decoder.receive_frame(&mut frame) {
            Ok(()) => {
                self.corruption.consecutive = 0;
                #[cfg(any(test, feature = "qa"))]
                {
                    self.frame_memory.observe(&self.decoder, &frame);
                    if let Some(profile) = &mut self.hw_memory {
                        profile.observe(&self.decoder, &frame);
                    }
                }
                let pts = frame
                    .timestamp()
                    .or(frame.pts())
                    .map(|n| n as f64 * self.time_base - start)
                    .unwrap_or(self.next_pts);
                // Only offer nominal frame snapping when real timestamps agree
                // with the CFR grid. Variable-rate or offset inputs keep exact
                // timestamp seeking instead of inventing a frame index.
                if self.snap_cfr {
                    let tol = self.time_base.max(0.000001) * 1.1;
                    let period = self.rate.recip();
                    if !pts.is_finite() || (pts - (pts / period).round() * period).abs() > tol
                        || (!self.nonref_decoder_active && self.snap_last_pts.is_some_and(|last| ((pts - last) - period).abs() > tol))
                    {
                        self.snap_cfr = false;
                    }
                    self.snap_last_pts = Some(pts);
                }
                self.next_pts = pts + 1.0 / self.rate;
                self.backend = match frame.format() {
                    ffmpeg::format::Pixel::CUDA => "cuda",
                    ffmpeg::format::Pixel::VAAPI => "vaapi",
                    _ => "software",
                };
                self.next = Some((frame, pts));
                Ok(true)
            }
            Err(ffmpeg::Error::Eof) => {
                self.drained = true;
                Ok(false)
            }
            Err(e) if decoder_empty(e) => {
                unsafe { ffmpeg::ffi::av_frame_unref(frame.as_mut_ptr()); }
                self.receive_scratch=Some(frame);Ok(false)
            },
            Err(e) => self.corruption.recover(e).map(|()| false),
        }
    }

    fn finish_packets(&mut self) -> Result<(), ffmpeg::Error> {
        self.end_nonref_prefix();
        if !self.sealed {
            self.sealed = decoder_end(self.decoder.send_eof())?;
        }
        Ok(())
    }
}
impl Audio {
    fn new(stream: ffmpeg::Stream) -> Result<Self, ffmpeg::Error> {
        let decoder = ffmpeg::codec::context::Context::from_parameters(stream.parameters())?
            .decoder()
            .audio()?;
        Ok(Self {
            stream: stream.index(),
            time_base: f64::from(stream.time_base()),
            decoder,
            decoded: ffmpeg::frame::Audio::empty(),
            processor: None,
            format: None,
            adjusted: Vec::new(),
            next_at: None,
            next: None,
            next_rate: 1.0,
            rate_drain: false,
            processor_has_output: false,
            sealed: false,
            drained: false,
            sink: None,
            sink_creations: 0,
            diagnostic_sink_written: 0,
            diagnostic_rate_boundary: None,
            reconnect_audio_at: None,
            audio_not_writable_since: None,
            last_write: None,
        })
    }
    fn receive(
        &mut self,
        start: f64,
        speed: f64,
        pitch: bool,
        gain: f32,
        floor: f64,
    ) -> Result<bool, ffmpeg::Error> {
        if self.next.is_some() || self.drained {
            return Ok(false);
        }
        // Finish the old rate's delayed samples before feeding a new graph.
        // Never interpret pending PCM using a newly requested rate, and
        // never discard a graph solely because the speed slider moved.
        let desired_stretch = pitch && (speed - 1.0).abs() > 1e-8;
        let (speed, stretch) = self.format
            // Atempo can buffer several codec packets before its first
            // output. Coalesce requests during that initial window rather
            // than repeatedly destructing short, still-unproductive graphs.
            .filter(|_| !self.processor_has_output && !self.rate_drain)
            .map_or((speed, desired_stretch), |old| (old.3, old.4));
        if let Some(old) = self.format {
            if self.rate_drain || (old.3 - speed).abs() > 1e-8 || old.4 != stretch {
                self.rate_drain = true;
                let bytes = self.process_pcm(false, gain)?;
                if bytes != 0 {
                    self.stage_pcm(bytes, floor, old.3);
                    return Ok(true);
                }
                self.processor = None;
                self.format = None;
                self.rate_drain = false;
                self.processor_has_output = false;
                // Only stretch graphs use the multi-block scratch. Keep it
                // across stretch-rate changes, release it after the final
                // pending old-rate range when switching to the resampler.
                if stretch { self.adjusted.clear(); } else { self.adjusted = Vec::new(); }
            }
        }
        let decoded = match self.decoder.receive_frame(&mut self.decoded) {
            Ok(()) => true,
            Err(ffmpeg::Error::Eof) => false,
            Err(e) if decoder_empty(e) => return Ok(false),
            Err(e) => return Err(e),
        };
        if decoded {
            let input_at = self
                .decoded
                .timestamp()
                .or(self.decoded.pts())
                .map(|n| n as f64 * self.time_base - start)
                .unwrap_or_else(|| self.next_at.unwrap_or(floor));
            let format = Some((
                self.decoded.format(),
                self.decoded.channel_layout(),
                self.decoded.rate(),
                speed,
                stretch,
            ));
            if self.format != format {
                // After draining a rate-only change the preceding output
                // horizon is continuous; only an actual timestamp jump
                // or non-rate format replacement needs a fresh anchor.
                let continuous = self.format.is_none()
                    && self.next_at.is_some_and(|at| (at - input_at).abs() <= 0.5);
                self.processor = Some(if stretch {
                    AudioProcessor::Stretch(AtempoPcm::from_frame(&self.decoded, speed)?)
                } else {
                    AudioProcessor::Resample(AudioPcm::from_frame(&self.decoded, speed)?)
                });
                self.adjusted.clear();
                self.format = format;
                self.processor_has_output = false;
                if !continuous { self.next_at = Some(input_at); }
            } else if let Some(at) = self.next_at {
                // True stream discontinuities restart the timestamp anchor;
                // small packet rounding and filter delay stay continuous.
                if (at - input_at).abs() > 0.5 {
                    self.next_at = Some(input_at);
                }
            }
        } else {
            self.drained = true;
        }
        let byte_count = self.process_pcm(decoded, gain)?;
        self.processor_has_output |= byte_count != 0;
        if decoded {
            // Resampling consumed the samples, or atempo acquired its own
            // AVBuffer refs. Do not pin the codec output while pacing Pulse.
            unsafe { ffmpeg::ffi::av_frame_unref(self.decoded.as_mut_ptr()) };
        }
        self.stage_pcm(byte_count, floor, speed);
        Ok(decoded || self.next.is_some())
    }
    fn process_pcm(&mut self, decoded: bool, gain: f32) -> Result<usize, ffmpeg::Error> {
        Ok(match self.processor.as_mut() {
            Some(AudioProcessor::Resample(pcm)) => {
                pcm.set_gain(gain);
                let bytes = if decoded {
                    pcm.convert(&self.decoded)?
                } else {
                    pcm.drain()?
                };
                bytes.len()
            }
            Some(AudioProcessor::Stretch(pcm)) => {
                let out = &mut self.adjusted;
                out.clear();
                pcm.set_gain(gain);
                if decoded {
                    pcm.push(&self.decoded)?;
                } else {
                    pcm.finish()?;
                }
                pcm.collect_available(out)?
            }
            None => 0,
        })
    }
    fn stage_pcm(&mut self, byte_count: usize, floor: f64, rate: f64) {
        let start = self.next_at.unwrap_or(floor);
        let seconds_per_sample = rate / 48_000.0;
        self.next_at = Some(start + (byte_count / 8) as f64 * seconds_per_sample);
        let skip = ((floor - start).max(0.0) / seconds_per_sample).ceil() as usize;
        let skip = skip.min(byte_count / 8) * 8;
        if skip < byte_count {
            self.next_rate = rate;
            self.next = Some((skip..byte_count, start + ((skip / 8) as f64) * seconds_per_sample));
        }else{
            self.discard_pending_pcm();
        }
    }
    fn discard_pending_pcm(&mut self){
        self.next=None;
        self.adjusted.clear();
        if let Some(AudioProcessor::Stretch(pcm))=self.processor.as_mut(){pcm.clear_held();}
    }
    fn write(
        &mut self,
        enabled: bool,
        at: f64,
        lead: f64,
        measure_clock: bool,
    ) -> Result<Option<AudioWrite>, ffmpeg::Error> {
        let Some((_, pts)) = self.next.as_ref() else {
            return Ok(None);
        };
        if *pts > at + lead {
            return Ok(None);
        }
        let Some((range, pts)) = self.next.as_mut() else {
            return Ok(None);
        };
        let start = *pts;
        let rate = self.next_rate;
        // The only pending PCM is the processor's current output. The
        // range is advanced by accepted sample frames, retaining no copies.
        let bytes = match self.processor.as_ref() {
            Some(AudioProcessor::Resample(pcm)) => pcm.buffered(range.clone()),
            Some(AudioProcessor::Stretch(pcm)) => pcm.buffered(&self.adjusted,range.clone()),
            None => None,
        }.ok_or(ffmpeg::Error::InvalidData)?;
        let remaining = (bytes.len() / 8) as u64;
        if !enabled {
            self.discard_pending_pcm();
            return Ok(Some(AudioWrite { played: 0, decoded: remaining, start, rate }));
        }
        let now = Instant::now();
        if self.reconnect_audio_at.is_some_and(|retry| now < retry) {
            self.discard_pending_pcm();
            return Ok(Some(AudioWrite { played: 0, decoded: remaining, start, rate }));
        }
        if self.sink.is_none() {
            self.sink = RealtimeAudioSink::new().ok();
            if self.sink.is_some() {
                self.sink_creations=self.sink_creations.saturating_add(1);
                self.diagnostic_sink_written=0;self.diagnostic_rate_boundary=None;
            }
        }
        match self.sink.as_mut().ok_or(()).and_then(|sink| sink.try_write(bytes)) {
            Ok(n @ 1..) => {
                self.audio_not_writable_since = None;
                let played = (n / 8) as u64;
                if measure_clock {
                    if self.diagnostic_rate_boundary.is_none_or(|(old,_,_)|(old-rate).abs()>1e-8) {
                        self.diagnostic_rate_boundary=Some((rate,self.diagnostic_sink_written,start));
                    }
                    self.diagnostic_sink_written=self.diagnostic_sink_written.saturating_add(played);
                }
                let end = *pts + played as f64 * rate / 48_000.0;
                // Track the accepted media horizon even when expensive Pulse
                // latency diagnostics are disabled. A stalled demux must not
                // run the video clock ahead of audio that has actually arrived.
                self.last_write = Some((now, end));
                *pts = end;
                range.start += n;
                if range.is_empty() {
                    self.discard_pending_pcm();
                }
                Ok(Some(AudioWrite { played, decoded: played, start, rate }))
            }
            Ok(0) if now.duration_since(*self.audio_not_writable_since.get_or_insert(now))
                < Duration::from_secs(2) => {
                if at - *pts < 0.090 * rate {
                    return Ok(None);
                }
                // A connecting or full Pulse stream is not a failed stream.
                // Discard only the stale PCM: reconnecting here can keep
                // late/interleaved audio from ever completing its handshake.
                self.discard_pending_pcm();
                Ok(Some(AudioWrite { played: 0, decoded: remaining, start, rate }))
            }
            // Recover from genuine errors or a daemon that has accepted no
            // samples for a bounded interval of continuously active playback.
            Ok(0) | Err(()) => {
                self.audio_not_writable_since = None;
                self.sink = None;
                self.last_write = None;
                self.reconnect_audio_at = Some(now + Duration::from_millis(250));
                self.discard_pending_pcm();
                Ok(Some(AudioWrite { played: 0, decoded: remaining, start, rate }))
            }
        }
    }
    fn cork(&mut self, paused: bool) -> bool {
        self.audio_not_writable_since = None;
        self.last_write = None;
        let failed = self.sink.as_mut().is_some_and(|sink| sink.cork(paused).is_err());
        if failed { self.sink = None; }
        failed
    }

    fn drop_output(&mut self) {
        self.sink = None;
        self.reconnect_audio_at = None;
        self.audio_not_writable_since = None;
        self.last_write = None;
        self.next = None;
        self.adjusted = Vec::new();
        self.processor = None;
        self.format = None;
        self.next_at = None;
        self.next_rate = 1.0;
        self.rate_drain = false;
        self.processor_has_output = false;
        self.drained = false;
    }
    fn reset(&mut self) -> Result<(), ffmpeg::Error> {
        self.decoder.flush();
        self.sealed = false;
        self.drop_output();
        Ok(())
    }

    fn finish_packets(&mut self) -> Result<(), ffmpeg::Error> {
        if !self.sealed {
            self.sealed = decoder_end(self.decoder.send_eof())?;
        }
        Ok(())
    }
}

fn decoder_end(result: Result<(), ffmpeg::Error>) -> Result<bool, ffmpeg::Error> {
    match result {
        Ok(()) | Err(ffmpeg::Error::Eof) => Ok(true),
        Err(e) if decoder_empty(e) => Ok(false),
        Err(e) => Err(e),
    }
}
fn decoder_empty(e: ffmpeg::Error) -> bool {
    matches!(
        e,
        ffmpeg::Error::Eof
            | ffmpeg::Error::Other {
                errno: ffmpeg::error::EAGAIN
            }
    )
}
fn combine_bitmaps(mut bitmaps: Vec<SubtitleBitmap>, viewport: (u32, u32)) -> Option<BitmapCue> {
    let (cw, ch) = bitmaps
        .iter()
        .find(|b| b.source_width != 0 && b.source_height != 0)
        .map_or(viewport, |b| (b.source_width, b.source_height));
    if cw == 0 || ch == 0 || bitmaps.is_empty() {
        return None;
    }
    let bounds = |bitmap: &SubtitleBitmap| -> Option<(u32, u32, u32, u32)> {
        if (bitmap.source_width != 0 && bitmap.source_width != cw)
            || (bitmap.source_height != 0 && bitmap.source_height != ch)
            || bitmap.width == 0
            || bitmap.height == 0
            || (bitmap.width as usize)
                .checked_mul(bitmap.height as usize)?
                .checked_mul(4)?
                != bitmap.rgba.len()
        {
            return None;
        }
        let (x, y) = (u32::try_from(bitmap.x).ok()?, u32::try_from(bitmap.y).ok()?);
        let (right, bottom) = (x.checked_add(bitmap.width)?, y.checked_add(bitmap.height)?);
        (right <= cw && bottom <= ch).then_some((x, y, right, bottom))
    };
    let (mut x, mut y, mut right, mut bottom) = (cw, ch, 0, 0);
    for bitmap in &bitmaps {
        let (sx, sy, sr, sb) = bounds(bitmap)?;
        x = x.min(sx);
        y = y.min(sy);
        right = right.max(sr);
        bottom = bottom.max(sb);
    }
    let (width, height) = (right.checked_sub(x)?, bottom.checked_sub(y)?);
    let bytes = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if bytes == 0 || bytes > BITMAP_BUDGET {
        return None;
    }
    let rgba = if bitmaps.len() == 1 {
        bitmaps.pop()?.rgba
    } else {
        let mut out = Vec::new();
        out.try_reserve_exact(bytes).ok()?;
        out.resize(bytes, 0u8);
        for bitmap in bitmaps {
            let (sx, sy, _, _) = bounds(&bitmap)?;
            for (row, source) in bitmap
                .rgba
                .chunks_exact(bitmap.width as usize * 4)
                .enumerate()
            {
                let start =
                    ((sy - y) as usize * width as usize + row * width as usize + (sx - x) as usize)
                        * 4;
                let target = out.get_mut(start..start + source.len())?;
                for (src, dst) in source.chunks_exact(4).zip(target.chunks_exact_mut(4)) {
                    let a = u32::from(src[3]);
                    if a == 0 {
                        continue;
                    }
                    if a == 255 || dst[3] == 0 {
                        dst.copy_from_slice(src);
                        continue;
                    }
                    let da = u32::from(dst[3]) * (255 - a);
                    let alpha = a * 255 + da;
                    for c in 0..3 {
                        dst[c] =
                            ((u32::from(src[c]) * a * 255 + u32::from(dst[c]) * da + alpha / 2)
                                / alpha) as u8;
                    }
                    dst[3] = ((alpha + 127) / 255) as u8;
                }
            }
        }
        out
    };
    Some(BitmapCue {
        id: BITMAP_ID.fetch_add(1, Ordering::Relaxed).wrapping_add(1),
        width,
        height,
        rgba,
        authored_viewport:None,
        rect: [
            x as f32 / cw as f32,
            y as f32 / ch as f32,
            width as f32 / cw as f32,
            height as f32 / ch as f32,
        ],
    })
}

fn ass_event_animated(event: &str) -> bool {
    let mut fields=event.splitn(9,',');
    let effect=fields.nth(7).unwrap_or_default();
    let text=fields.next().unwrap_or_default();
    !effect.trim().is_empty() || text.split("{\\").skip(1).any(|block|
        block.split('}').next().unwrap_or_default().split('\\').any(|tag|
            ["t(","move(","fad(","fade(","k","K"].iter().any(|&prefix|tag.starts_with(prefix))))
}

fn add_ass_fonts(input:&ffmpeg::format::context::Input,sink:&mut AssFontSink) {
    for stream in input.streams() {
        let parameters=stream.parameters();
        if parameters.medium()!=ffmpeg::media::Type::Attachment
            || !matches!(parameters.id(),ffmpeg::codec::Id::TTF|ffmpeg::codec::Id::OTF) {continue;}
        unsafe {
            let p=&*parameters.as_ptr();
            let Some(size)=usize::try_from(p.extradata_size).ok().filter(|n| *n>=12 && *n<=8*1024*1024) else {continue};
            if p.extradata.is_null(){continue;}
            let metadata=stream.metadata();
            sink.add(metadata.get("filename").unwrap_or(""),std::slice::from_raw_parts(p.extradata,size));
        }
    }
}

fn subtitle_viewport(file: &File) -> (u32,u32,f64) {
    file.video.as_ref().map_or((0,0,1.0), |v| (v.decoder.width(),v.decoder.height(),
        f64::from(v.decoder.aspect_ratio())))
}

// None means that the already-published text is exactly the projection.
// Compare borrowed segments in display order; there is no retained cache to
// invalidate on seek, cue eviction, track replacement, style or timing changes.
fn subtitle_text_delta<'a>(
    shown: &str,
    lines: impl Iterator<Item = &'a str>,
) -> Option<String> {
    let mut matched = 0;
    let mut first = true;
    let mut changed: Option<String> = None;
    for line in lines.filter(|line| !line.is_empty()) {
        for part in [if first { "" } else { "\n" }, line] {
            if let Some(text) = changed.as_mut() {
                text.push_str(part);
            } else if shown[matched..].starts_with(part) {
                matched += part.len();
            } else {
                // matched ends at an exact UTF-8 segment boundary. Copy the
                // equal prefix only once, when a genuine text change occurs.
                let mut text = String::with_capacity(matched.saturating_add(part.len()));
                text.push_str(&shown[..matched]);
                text.push_str(part);
                changed = Some(text);
            }
        }
        first = false;
    }
    if changed.is_none() && matched != shown.len() {
        // A shorter projection (including empty) must replace the old text.
        return Some(shown[..matched].to_owned());
    }
    changed
}

fn subtitle_clear_delta(shown: &str) -> Option<String> {
    (!shown.is_empty()).then(String::new)
}

impl Subtitle {
    fn new(stream: ffmpeg::Stream) -> Result<Self, ffmpeg::Error> {
        let mut decoder = SubtitleDecoder::new(stream.parameters(), stream.time_base())?;
        let ass_header = decoder.take_ass_header();
        Ok(Self {
            stream: stream.index(), decoder,
            cues: VecDeque::new(), bitmap_bytes: 0, consecutive_bad_captions: 0,
            ass_header, ass_renderer: None, ass_bytes: 0, ass_count: 0, ass_revision: 0,
            ass_active: 0, ass_bitmap: None, ass_failed: false, retained_ass: 0,
        })
    }
    fn reset(&mut self) { self.reset_for_seek(None); }
    // A normal demux seek can start at a video keyframe after an already
    // decoded ASS packet whose duration spans the target. Keep only such
    // authored events, by move/in-place retain, on the same local track.
    // Never retain raster/decoder state or cues from another input/track.
    fn reset_for_seek(&mut self, known_local_target:Option<f64>) {
        self.decoder.flush();
        if let Some(at)=known_local_target.filter(|at|at.is_finite()){
            self.cues.retain_mut(|cue|{
                let retain=cue.seek_stamp.is_some()&&!cue.ass_events.is_empty()
                    &&cue.bitmap.is_none()&&cue.at<=at&&at<cue.until;
                cue.seek_carried=retain;
                retain
            });
        }else{self.cues.clear();}
        self.bitmap_bytes = 0;
        self.consecutive_bad_captions = 0;
        self.ass_bytes=self.cues.iter().flat_map(|cue|&cue.ass_events).map(String::len).sum();
        self.ass_count=self.cues.iter().map(|cue|cue.ass_events.len()).sum();
        self.retained_ass=self.cues.len();
        self.ass_revision = self.ass_revision.wrapping_add(1);
        self.ass_active = 0; self.ass_bitmap = None; self.ass_failed = false;
        if let Some(renderer) = self.ass_renderer.as_mut() { renderer.reset(); }
    }
    fn retire_carried(&mut self,index:usize){
        let cue=self.cues.remove(index).expect("existing carried cue");
        debug_assert!(cue.seek_carried&&cue.bitmap.is_none());
        self.retained_ass-=1;
        self.ass_bytes-=cue.ass_events.iter().map(String::len).sum::<usize>();
        self.ass_count-=cue.ass_events.len();
        self.ass_revision=self.ass_revision.wrapping_add(1);
    }
    fn drop_front(&mut self) {
        if let Some(cue) = self.cues.pop_front() {
            if cue.seek_carried{self.retained_ass-=1;}
            self.bitmap_bytes -= cue.bitmap.as_ref().map_or(0, |b| b.rgba.len());
            if !cue.ass_events.is_empty() {
                self.ass_bytes -= cue.ass_events.iter().map(String::len).sum::<usize>();
                self.ass_count -= cue.ass_events.len();
                self.ass_revision = self.ass_revision.wrapping_add(1);
            }
        }
    }
    fn feed(
        &mut self,
        packet: &ffmpeg::Packet,
        origin: f64,
        viewport: (u32, u32),
    ) -> Result<bool, ffmpeg::Error> {
        // Match by exact stamp before decoding, including packets that
        // turn out empty, plain-text-only or invalid on replay.
        let stamp=if self.retained_ass!=0{AssPacketStamp::from_packet(packet)}else{None};
        let carried=self.carried_for_stamp(stamp);
        let decoded=self.decoder.decode(packet);
        let stamp=stamp.or_else(||decoded.as_ref().ok().and_then(|cue|cue.as_ref())
            .filter(|cue|!cue.ass_events.is_empty()).and_then(|_|AssPacketStamp::from_packet(packet)));
        self.admit_decoded(decoded,stamp,carried,origin,viewport)
    }
    fn carried_for_stamp(&self,stamp:Option<AssPacketStamp>)->Option<usize>{
        if self.retained_ass==0{return None;}
        stamp.and_then(|stamp|self.cues.iter().position(|cue|cue.seek_carried&&cue.seek_stamp==Some(stamp)))
    }
    fn admit_decoded(&mut self,decoded:Result<Option<SubtitleCue>,ffmpeg::Error>,
        stamp:Option<AssPacketStamp>,carried:Option<usize>,origin:f64,viewport:(u32,u32))->Result<bool,ffmpeg::Error>{
        let decoded = match decoded {
            Ok(cue) => {
                self.consecutive_bad_captions = 0;
                cue
            }
            Err(ffmpeg::Error::InvalidData) => {
                if let Some(index)=carried{self.retire_carried(index);}
                self.consecutive_bad_captions += 1;
                // Keep the subtitle decoder and its adjacent valid cues
                // after isolated damage; retire sustained failures.
                if self.consecutive_bad_captions < MAX_CONSECUTIVE_BAD_CAPTIONS {
                    return Ok(true);
                }
                return Err(ffmpeg::Error::InvalidData);
            }
            Err(e) => return Err(e),
        };
        let Some(decoded) = decoded else {
            if let Some(index)=carried{self.retire_carried(index);}
            return Ok(false);
        };
        let bitmap = combine_bitmaps(decoded.bitmaps, viewport).map(Arc::new);
        let bytes = bitmap.as_ref().map_or(0, |b| b.rgba.len());
        let ass_bytes = decoded.ass_events.iter().map(String::len).sum::<usize>();
        let ass_count = decoded.ass_events.len();
        let stamp=if ass_count!=0{stamp}else{None};
        let at=decoded.start-origin;
        let until=decoded.end-origin;
        if let Some(index)=carried{
            // Same exact packet stamp is not sufficient when decoded content
            // changed or fell back to plain text. Empty/invalid handled above.
            let cue=&self.cues[index];
            if bitmap.is_none()&&ass_count!=0&&cue.at==at&&cue.until==until&&cue.text==decoded.text
                &&cue.ass_events==decoded.ass_events {return Ok(false);}
            self.retire_carried(index);
        }
        while self.cues.len() >= 128 || self.bitmap_bytes + bytes > BITMAP_BUDGET
            || self.ass_bytes + ass_bytes > MAX_EVENTS_BYTES || self.ass_count + ass_count > MAX_EVENT_COUNT {
            self.drop_front();
        }
        if bitmap.is_some() || !decoded.text.is_empty() || ass_count != 0 {
            self.bitmap_bytes += bytes;
            self.ass_bytes += ass_bytes; self.ass_count += ass_count;
            if ass_count != 0 { self.ass_revision = self.ass_revision.wrapping_add(1); }
            let ass_animated = decoded.ass_events.iter().any(|event| ass_event_animated(event));
            let cue=Cue{at,until,text:decoded.text,bitmap,ass_events:decoded.ass_events,
                ass_animated,seek_stamp:stamp,seek_carried:false};
            if self.retained_ass!=0{
                // A seek can replay packets preceding a carried active cue.
                // Keep chronological order (packet position breaks ties)
                // for pruning and budget eviction. Ordinary playback keeps
                // its existing append fast path and no allocation changes.
                let index=self.cues.iter().position(|old|old.at>cue.at||
                    (old.at==cue.at&&old.seek_stamp.zip(cue.seek_stamp)
                        .is_some_and(|(a,b)|a.position>b.position)));
                if let Some(index)=index{self.cues.insert(index,cue);}
                else{self.cues.push_back(cue);}
            }else{self.cues.push_back(cue);}
        }
        Ok(false)
    }
    fn prune(&mut self,position:f64,projected:f64) {
        // Preserve a bounded history for reversible live timing adjustment.
        // Negative delay must never prune cues based on a future clock.
        let cutoff=position.min(projected)-30.0;
        while self.cues.front().is_some_and(|cue|cue.until<cutoff){self.drop_front();}
    }
    fn has_ass(&self) -> bool { self.ass_header.is_some() || self.ass_renderer.is_some() }
    fn clear_ass_picture(&mut self) { self.ass_active=0; self.ass_bitmap=None; self.ass_failed=false; }

    fn projected(&mut self, time: f64, viewport: (u32,u32,f64), viewport_receipt:ViewportReceipt, scale: f64,
        override_style: bool, visible: bool, force: bool,
        shown: &str, input:&ffmpeg::format::context::Input) -> (Option<String>, Option<Arc<BitmapCue>>) {
        if !visible {
            // Keep decoded cue history for an exact visible/paused restore,
            // not an authored raster or a projected text/bitmap while hidden.
            // This also avoids scanning/concatenating cues on each audio pump.
            self.clear_ass_picture();
            return (subtitle_clear_delta(shown), None);
        }
        let current = |cue: &&Cue| cue.at <= time && time < cue.until;
        let native = self.has_ass() && !override_style;
        let mut mask = 0u128;
        let mut animated = false;
        if native {
            for (index,cue) in self.cues.iter().enumerate() {
                if current(&cue) && !cue.ass_events.is_empty() {
                    mask |= 1u128 << index;
                    animated |= cue.ass_animated;
                }
            }
        }
        if native && mask!=0 {
            if self.ass_renderer.is_none() {
                self.ass_renderer=self.ass_header.take().and_then(|header| AssRenderer::new(&header,|sink|add_ass_fonts(input,sink)));
            }
            if let Some(renderer)=self.ass_renderer.as_mut() {
                renderer.sync_events(self.ass_revision,self.cues.iter().flat_map(|cue|
                    cue.ass_events.iter().map(move |event|(cue.at,cue.until,event.as_str()))));
                let active_changed=self.ass_active!=mask;
                self.ass_active=mask;
                match renderer.render(time,viewport,viewport_receipt.limit(),scale,true,force||active_changed,animated) {
                    AssChange::Unchanged => {
                        if let Some(tag)=self.ass_bitmap.as_ref().and_then(|b|b.authored_viewport.as_ref()){
                            tag.store(viewport_receipt.raw(),Ordering::Release);
                        }
                    },
                    AssChange::Empty => { self.ass_bitmap=None; self.ass_failed=false; },
                    AssChange::Failed => { self.ass_bitmap=None; self.ass_failed=true; },
                    AssChange::Raster(raster) => {
                        self.ass_failed=false;
                        self.ass_bitmap=Some(Arc::new(BitmapCue{
                            id:BITMAP_ID.fetch_add(1,Ordering::Relaxed).wrapping_add(1),
                            width:raster.width,height:raster.height,rect:raster.rect,rgba:raster.rgba,
                            authored_viewport:Some(AtomicU64::new(viewport_receipt.raw())),
                        }));
                    }
                }
                if !self.ass_failed {
                    // Do not render a duplicate Qt label for styled events.
                    // Malformed/unadmitted events still get the existing
                    // plain-text fallback rather than silently vanishing.
                    let text=subtitle_text_delta(shown,self.cues.iter().filter(current)
                        .filter(|c|c.ass_events.is_empty()).map(|c|c.text.as_str()));
                    return (text,self.ass_bitmap.clone());
                }
            }
        } else {
            self.clear_ass_picture();
        }
        let text=subtitle_text_delta(shown,self.cues.iter().filter(current).map(|c|c.text.as_str()));
        let bitmap = self.cues.iter().rev().filter(current).find_map(|c| c.bitmap.clone());
        (text, bitmap)
    }
}

fn local_caption_paths(media: &str) -> Vec<String> {
    let mut matches = Vec::new();
    if media.contains("://") {
        return matches;
    }
    let file = std::path::Path::new(media);
    let Some(stem) = file
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)
    else {
        return matches;
    };
    let parent = file
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let Ok(entries) = std::fs::read_dir(parent) else {
        return matches;
    };
    for entry in entries.take(4096).flatten() {
        let path = entry.path();
        let Some(name) = path
            .file_name()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase)
        else {
            continue;
        };
        if name.strip_prefix(&stem).is_none_or(|s| !s.starts_with('.'))
            || !matches!(
                name.rsplit('.').next(),
                Some("srt" | "vtt" | "ass" | "ssa" | "sup")
            )
            || !entry.file_type().is_ok_and(|typ| typ.is_file())
        {
            continue;
        }
        if let Some(path) = path.to_str() {
            matches.push(path.to_owned());
        }
    }
    let english = |path: &str| std::path::Path::new(path).file_stem()
        .and_then(|name| name.to_str()).and_then(|name| name.get(stem.len()+1..))
        .is_some_and(|suffix| suffix.split('.').any(english_tag));
    matches.sort_unstable_by(|a,b| english(b).cmp(&english(a)).then_with(||a.cmp(b)));
    matches.truncate(16);
    matches
}

fn english_tag(language: &str) -> bool {
    language.trim().split(['-', '_']).next().is_some_and(|tag|
        tag.eq_ignore_ascii_case("en") || tag.eq_ignore_ascii_case("eng"))
}

fn choice_index(key: &str) -> Option<usize> {
    match key { "vid" => Some(0), "aid" => Some(1), "sid" => Some(2), _ => None }
}

fn preferred_track<'a>(
    input: &'a ffmpeg::format::context::Input,
    kind: ffmpeg::media::Type,
) -> Option<ffmpeg::Stream<'a>> {
    use ffmpeg::format::stream::Disposition as D;
    let best = input.streams().best(kind).map(|s| s.index());
    // A regular English stream ranks above a foreign default. Avoid
    // automatically choosing commentary/descriptive audio over the original.
    // For captions, full English beats forced-only English, with default
    // full English first. If no English exists, accept forced/default
    // original or an untagged stream, not arbitrary foreign text.
    input.streams().filter(|s| s.parameters().medium() == kind).filter_map(|stream| {
        let d = stream.disposition();
        let metadata = stream.metadata();
        let lang = metadata.get("language").unwrap_or("").trim();
        let eng = english_tag(lang);
        let score = if kind == ffmpeg::media::Type::Audio {
            let regular = !d.intersects(D::COMMENT | D::DESCRIPTIONS | D::VISUAL_IMPAIRED);
            let preferred = eng && regular;
            (preferred as u8, (preferred && d.contains(D::DEFAULT)) as u8,
             (Some(stream.index()) == best) as u8, 0)
        } else {
            let forced = d.contains(D::FORCED);
            let default = d.contains(D::DEFAULT);
            let unknown = lang.is_empty() || lang.eq_ignore_ascii_case("und");
            if !eng && !forced && !default && !unknown { return None; }
            (if eng { if forced { 2 } else { 3 } } else { 1 },
             (default || forced) as u8, default as u8, (Some(stream.index()) == best) as u8)
        };
        Some((score, std::cmp::Reverse(stream.index()), stream))
    }).max_by_key(|(score, index, _)| (*score, *index)).map(|(_, _, stream)| stream)
}
fn track(stream: ffmpeg::Stream, id: usize, external: Option<&str>) -> Option<Value> {
    let t = match stream.parameters().medium() {
        ffmpeg::media::Type::Video => "video",
        ffmpeg::media::Type::Audio => "audio",
        ffmpeg::media::Type::Subtitle => "sub",
        _ => return None,
    };
    let metadata = stream.metadata();
    let file = external
        .and_then(|path| std::path::Path::new(path).file_name())
        .and_then(|n| n.to_str());
    let albumart = stream
        .disposition()
        .contains(ffmpeg::format::stream::Disposition::ATTACHED_PIC);
    Some(
        json!({"id": id, "type": t, "title": metadata.get("title").or(file).unwrap_or(""),
        "lang": metadata.get("language").unwrap_or(""), "codec": stream.parameters().id().name(),
        "albumart":albumart, "image":albumart, "external":external.is_some()}),
    )
}

#[cfg(any(test, feature = "qa"))]
#[derive(Default)]
struct Loss {
    count: u64,
    first: Option<f64>,
    last: Option<f64>,
}
#[cfg(any(test, feature = "qa"))]
impl Loss {
    fn at(&mut self, pts: f64) {
        self.count = self.count.saturating_add(1);
        self.first.get_or_insert(pts);
        self.last = Some(pts);
    }
}
#[cfg(any(test, feature = "qa"))]
#[derive(Default)]
struct WorkTime {
    total_us: u64,
    max_us: u64,
}
#[cfg(any(test, feature = "qa"))]
impl WorkTime {
    fn record(&mut self, since: Instant) {
        let us = since.elapsed().as_micros().min(u64::MAX as u128) as u64;
        self.total_us = self.total_us.saturating_add(us);
        self.max_us = self.max_us.max(us);
    }
}

/// Passive diagnostic only. Sampling Pulse is enabled expressly on the
/// isolated test sink; it never rebases the production scheduling clock.
#[cfg(any(test, feature = "qa"))]
#[derive(Default)]
struct AudioClockProbe {
    enabled: bool,
    last_at: Option<Instant>,
    samples: u64,
    min_ms: f64,
    max_ms: f64,
    first_ms: f64,
    last_ms: f64,
    latency_ms: f64,
}
#[cfg(any(test, feature = "qa"))]
impl AudioClockProbe {
    fn observe(&mut self, audio: Option<&Audio>, anchor: (Instant, f64), speed: f64, delay: f64) {
        if !self.enabled {
            return;
        }
        let now = Instant::now();
        if now.duration_since(anchor.0) < std::time::Duration::from_millis(240)
            || self.last_at.is_some_and(|last| {
                now.duration_since(last) < std::time::Duration::from_millis(120)
            })
        {
            return;
        }
        let Some((committed, end)) = audio.and_then(|a| a.last_write) else {
            return;
        };
        if now.duration_since(committed) > std::time::Duration::from_millis(120) {
            return;
        }
        self.last_at = Some(now);
        let Some(latency) = audio
            .and_then(|a| a.sink.as_ref())
            .and_then(|sink| sink.latency_us().ok())
            .filter(|latency| *latency < 2_000_000)
        else {
            return;
        };
        let elapsed = anchor.0.elapsed().as_secs_f64();
        let media_clock = anchor.1 + elapsed * speed;
        let audio_clock = end - latency as f64 * speed / 1_000_000.0 + delay;
        let delta = (audio_clock - media_clock) * 1000.0;
        if !delta.is_finite() {
            return;
        }
        if self.samples == 0 {
            self.first_ms = delta;
            self.min_ms = delta;
            self.max_ms = delta;
        }
        self.samples = self.samples.saturating_add(1);
        self.min_ms = self.min_ms.min(delta);
        self.max_ms = self.max_ms.max(delta);
        self.last_ms = delta;
        self.latency_ms = latency as f64 / 1000.0;
    }
}

const PRESENT_PREROLL_MAX: Duration = Duration::from_millis(750);
const FRAME_LEAD: f64 = 0.003;
const PRESENT_PREVIEW_LEAD: f64 = 0.060;
const PREROLL_PACKET_COUNT: usize = 32;
const SCRUB_HOLD_MAX: Duration = Duration::from_millis(1200);
struct ScrubPreview {
    target: f64,
    pts: f64,
    expires: Instant,
}

const PREROLL_PACKET_BYTES: usize = 512 * 1024;
const HLS_VIDEO_PACKET_BYTES:usize=8*1024*1024;
const HLS_VIDEO_PACKET_COUNT:usize=256;

/// Count the retained AVBuffer, not just the visible demux payload; the
/// packet may be a slice of a larger allocation. Include owned side data.
fn packet_retained_bytes(packet: &ffmpeg::Packet) -> usize {
    use ffmpeg::packet::Ref as _;
    unsafe {
        let p = &*packet.as_ptr();
        let mut bytes = packet.size().saturating_add(64);
        if let Some(buffer) = p.buf.as_ref() {
            bytes = bytes.max(buffer.size);
        }
        for i in 0..p.side_data_elems.max(0) as usize {
            let side = &*p.side_data.add(i);
            bytes = bytes.saturating_add(side.size)
                .saturating_add(std::mem::size_of_val(side)).saturating_add(64);
        }
        bytes
    }
}

struct PresentationPreroll {
    epoch: u64,
    since: Instant,
    submitted: bool,
}

// The requested speed is a UI property. Audible rate changes begin at
// the media PTS of the first accepted new-rate PCM, after the previously
// queued/filter-delayed old-rate samples. Only rate boundaries are stored:
// no duplicate PCM, no GPU frames and no extra decode queue.
const MAX_RATE_CUTS: usize = 8;
#[derive(Debug)]
struct RateClock {
    rate: f64,
    cuts: VecDeque<(f64, f64)>,
}
impl Default for RateClock {
    fn default() -> Self { Self { rate: 1.0, cuts: VecDeque::new() } }
}
impl RateClock {
    fn reset(&mut self, rate: f64) {
        self.rate = rate;
        self.cuts.clear();
    }
    fn tail_rate(&self) -> f64 {
        self.cuts.back().map_or(self.rate, |cut| cut.1)
    }
    fn can_admit(&self, rate: f64) -> bool {
        (rate - self.tail_rate()).abs() < 1e-8 || self.cuts.len() < MAX_RATE_CUTS
    }
    fn sample(&self, mut position: f64, mut wall: f64) -> (f64, f64, usize) {
        let mut rate = self.rate;
        let mut consumed = 0;
        for &(at, next) in &self.cuts {
            let wait = (at - position).max(0.0) / rate;
            if wall < wait { break; }
            wall -= wait;
            position = position.max(at);
            rate = next;
            consumed += 1;
        }
        (position + wall * rate, rate, consumed)
    }
    // Convert a media interval back to its actual wall duration across
    // pending audible rate boundaries (not the pump's initial speed).
    fn wall_between(&self, mut from: f64, to: f64) -> f64 {
        let mut rate=self.rate;
        let mut wall=0.0;
        for &(at,next) in &self.cuts {
            if at<=from {rate=next;continue;}
            if at>=to {break;}
            wall+=(at-from)/rate;
            from=at;rate=next;
        }
        wall+(to-from).max(0.0)/rate
    }
    fn advance(&mut self, anchor: &mut (Instant, f64), now: Instant) -> (f64, f64) {
        let (position, rate, consumed) = self.sample(anchor.1,
            now.saturating_duration_since(anchor.0).as_secs_f64());
        if consumed != 0 {
            self.cuts.drain(..consumed);
            self.rate = rate;
            *anchor = (now, position);
        }
        (position, rate)
    }
    fn admit(&mut self, anchor: &mut (Instant, f64), at: f64, rate: f64, now: Instant) {
        if (rate - self.tail_rate()).abs() < 1e-8 || !at.is_finite() { return; }
        let (position, _) = self.advance(anchor, now);
        // Never retroactively change the rate of an already presented
        // interval. Late/device-recovery PCM may already be due.
        let at = at.max(position).max(self.cuts.back().map_or(position, |cut| cut.0));
        if self.cuts.is_empty() && at <= position {
            *anchor = (now, position);
            self.rate = rate;
        } else if let Some(last) = self.cuts.back_mut().filter(|last| last.0 == at) {
            last.1 = rate;
        } else if self.cuts.len() < MAX_RATE_CUTS {
            self.cuts.push_back((at, rate));
        }
    }
}
// A remote VOD may starve on a series of short blocking reads rather than
// one long read. Retain only actually uncovered media time from disjoint
// read intervals, not decoder/render work or already accepted A/V.
#[derive(Default)]
struct VodReadDebt {
    anchor: Option<(Instant,f64)>,
    media: f64,
}
impl VodReadDebt {
    fn clear(&mut self) {self.anchor=None;self.media=0.0;}
    fn account(&mut self, anchor:(Instant,f64), clock:&RateClock,
        before:Instant, now:Instant, horizon:f64) -> Option<(f64,f64)> {
        if self.anchor!=Some(anchor) {self.clear();self.anchor=Some(anchor);}
        let at=clock.sample(anchor.1,before.saturating_duration_since(anchor.0).as_secs_f64()).0;
        let after=clock.sample(anchor.1,now.saturating_duration_since(anchor.0).as_secs_f64()).0;
        if !horizon.is_finite() || !at.is_finite() || !after.is_finite() || after<at {
            self.clear();return None;
        }
        // The accepted horizon has caught up: old starvation no longer
        // matters, even when this read itself exposes a new small deficit.
        if horizon>=at {self.media=0.0;}
        let uncovered=after-at.max(horizon).min(after);
        // Cap the total on every read to avoid charging intervals already
        // supplied since earlier reads. The actor can only rebase to or
        // after the latest accepted audio/video horizon.
        self.media=(self.media+uncovered).min((after-horizon).max(0.0));
        let resume=(after-self.media).max(horizon).min(after);
        let wall=clock.wall_between(resume,after);
        if wall>=0.050 {
            self.clear();Some((resume,wall))
        } else {None}
    }
}
pub struct Playback {
    file: Option<File>,
    list: Vec<Entry>,
    playlist: List<PlaylistRow>,
    next_row_id: u64,
    resolution_generation: u64,
    resolving: Option<ResolutionRequest>,
    resolution_hold: bool,
    open_groups: std::collections::HashSet<(QueueRowId, u64)>,
    archive_wait: Option<bool>, // Some(user explicitly paused at the group fence)
    empty_tracks: List<Value>,
    index: usize,
    bookmarks: crate::bookmarks::Bookmarks,
    last_bookmark: Instant,
    pub frames: Frames,
    frame_waker: Option<std::os::unix::net::UnixStream>,
    bitmaps: Bitmaps,
    shown_bitmap: u64,
    shown_viewport: u64,
    subtitle_viewport: Arc<ViewportDemand>,
    last_subtitle_viewport: ViewportReceipt,
    present_revision: Arc<AtomicU64>,
    present_epoch: u64,
    presented_revision: Arc<AtomicU64>,
    visible_renderer: Arc<AtomicBool>,
    seek_control: Arc<SeekControl>,
    active_seek: Option<SeekRequest>,
    restart_scan:Option<u64>,
    resume_ticket:Option<u64>,
    resume_scan:bool,
    restart_failed:bool,
    retargetable_demux: bool,
    scrub_preview: Option<ScrubPreview>,
    paused_target_ready: bool,
    pause_read_cut: Option<f64>,
    network_pause_interrupts: u64,
    preroll: Option<PresentationPreroll>,
    preroll_result: &'static str,
    preroll_wait_ms: f64,

    controls: HashMap<String, String>,
    external_id: usize,
    pub serial: u64,
    frame_id: u64,
    gpu_frames: u64,
    seek_count: u64,
    seek_forward_reused: u64,
    seek_nonref_prefix_packets: u64,
    video_packets: u64,
    preroll_frames: u64,
    #[cfg(any(test, feature = "qa"))]
    late_frames: Loss,
    #[cfg(any(test, feature = "qa"))]
    overwritten_frames: Loss,
    #[cfg(any(test, feature = "qa"))]
    send_time: WorkTime,
    #[cfg(any(test, feature = "qa"))]
    read_time: WorkTime,
    vod_read_debt: VodReadDebt,
    rebuffer_events: u64,
    rebuffer_wall_ms: f64,
    #[cfg(any(test, feature = "qa"))]
    receive_time: WorkTime,
    audio_frames: u64,
    decoded_audio_frames: u64,
    discarded_caption_packets: u64,
    #[cfg(any(test, feature = "qa"))]
    audio_clock_probe: AudioClockProbe,
    #[cfg(any(test, feature = "qa"))]
    buffer_diagnostics: bool,
    paused: bool,
    hidden_hold:bool,
    visibility_seen:bool,
    subtitle_projection_visible:bool,
    ended: bool,
    anchor: (Instant, f64),
    rate_clock: RateClock,
    floor: f64,
    #[cfg(any(test, feature = "qa"))]
    headless: bool,
    #[cfg(any(test, feature = "qa"))]
    silent: bool,
    #[cfg(any(test, feature = "qa"))]
    quiet: bool,
    revision: Arc<AtomicU64>,
    epoch: u64,
    pub status: String,
    subtitle_warning: String,
    subtitle: String,
    force_rgba: Arc<crate::render_fallback::RenderFallback>,
}
impl Playback {
    pub fn new(
        frames: Frames,
        bitmaps: Bitmaps,
        present_revision: Arc<AtomicU64>,
        revision: Arc<AtomicU64>,
        force_rgba: Arc<crate::render_fallback::RenderFallback>,
        presented_revision: Arc<AtomicU64>,
        visible_renderer: Arc<AtomicBool>,
    ) -> Self {
        #[cfg(any(test, feature = "qa"))]
        let headless = std::env::var_os("MYVID_HEADLESS_TEST").is_some();
        #[cfg(any(test, feature = "qa"))]
        let isolated = std::env::var("MYVID_ISOLATED_TEST").as_deref() == Ok("1")
            && std::env::var("PULSE_SERVER").is_ok_and(|v| v.starts_with("unix:"))
            && std::env::var_os("PULSE_SINK").is_some_and(|v| !v.is_empty());
        #[cfg(any(test, feature = "qa"))]
        if isolated && std::env::var("MYVID_TEST_PRESENT_QUEUE").as_deref() == Ok("1") {
            if let Ok(mut queue) = frames.lock() {
                queue.one_frame_probe = true;
            }
        }
        #[cfg(any(test, feature = "qa"))]
        let quiet = isolated || std::env::var_os("MYVID_QUIET_TEST").is_some();
        #[cfg(not(any(test, feature = "qa")))]
        let quiet = false;
        #[cfg(any(test, feature = "qa"))]
        let buffer_diagnostics = std::env::var("MYVID_HW_MEMORY_PROFILE").as_deref() == Ok("1");
        #[cfg(any(test, feature = "qa"))]
        let clock_diagnostics = isolated && std::env::var("MYVID_AUDIO_CLOCK_DIAGNOSTICS").as_deref() == Ok("1");
        let controls = [
            ("speed", "1"),
            ("volume", if quiet { "5" } else { "100" }),
            ("mute", "no"),
            ("sub-visibility", "yes"),
            ("sub-scale", "1"),
            ("sub-pos", "100"),
            ("sub-ass-override", "scale"),
            ("audio-pitch-correction", "yes"),
            ("sub-delay", "0"),
            ("audio-delay", "0"),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect();
        Self {
            file: None,
            list: vec![],
            playlist: List::default(),
            next_row_id: 0,
            resolution_generation: 0,
            resolving: None,
            resolution_hold: false,
            open_groups: Default::default(),
            archive_wait: None,
            empty_tracks: List::default(),
            index: 0,
            bookmarks: crate::bookmarks::Bookmarks::new(),
            last_bookmark: Instant::now(),
            frames,
            frame_waker: None,
            bitmaps,
            shown_bitmap: 0,
            shown_viewport: 0,
            subtitle_viewport:Default::default(),
            last_subtitle_viewport:Default::default(),
            present_revision,
            present_epoch: 0,
            presented_revision,
            visible_renderer,
            seek_control: Arc::new(SeekControl::default()),
            active_seek: None,
            restart_scan:None,
            resume_ticket:None,
            resume_scan:false,
            restart_failed:false,
            retargetable_demux: false,
            scrub_preview: None,
            paused_target_ready: false,
            pause_read_cut: None,
            network_pause_interrupts: 0,
            preroll: None,
            preroll_result: "bypassed",
            preroll_wait_ms: 0.0,
            controls,
            external_id: 1_000_000,
            serial: 0,
            frame_id: 0,
            gpu_frames: 0,
            seek_count: 0,
            seek_forward_reused: 0,
            seek_nonref_prefix_packets: 0,
            video_packets: 0,
            preroll_frames: 0,
            #[cfg(any(test, feature = "qa"))]
            late_frames: Loss::default(),
            #[cfg(any(test, feature = "qa"))]
            overwritten_frames: Loss::default(),
            #[cfg(any(test, feature = "qa"))]
            send_time: WorkTime::default(),
            #[cfg(any(test, feature = "qa"))]
            read_time: WorkTime::default(),
            vod_read_debt: VodReadDebt::default(),
            rebuffer_events: 0,
            rebuffer_wall_ms: 0.0,
            #[cfg(any(test, feature = "qa"))]
            receive_time: WorkTime::default(),
            audio_frames: 0,
            decoded_audio_frames: 0,
            discarded_caption_packets: 0,
            #[cfg(any(test, feature = "qa"))]
            buffer_diagnostics,
            #[cfg(any(test, feature = "qa"))]
            audio_clock_probe: AudioClockProbe {
                enabled: clock_diagnostics,
                ..AudioClockProbe::default()
            },
            paused: true,
            hidden_hold:false,
            visibility_seen:false,
            subtitle_projection_visible:true,
            ended: false,
            anchor: (Instant::now(), 0.0),
            rate_clock: RateClock::default(),
            floor: 0.0,
            #[cfg(any(test, feature = "qa"))]
            headless,
            #[cfg(any(test, feature = "qa"))]
            silent: (headless || quiet) && !isolated,
            #[cfg(any(test, feature = "qa"))]
            quiet,
            revision,
            epoch: 0,
            status: String::new(),
            subtitle_warning: String::new(),
            subtitle: String::new(),
            force_rgba,
        }
    }
    pub fn stop(&mut self) {
        self.resolving = None;
        self.resolution_hold = false;
        self.archive_wait = None;
        self.active_seek = None;
        self.restart_scan=None;self.restart_failed=false;
        self.resume_ticket=None;self.resume_scan=false;
        self.scrub_preview = None;
        self.pause_read_cut = None;
        self.paused_target_ready = false;
        self.invalidate_presented();
        if let Some(file) = self.file.as_mut() {
            if let Some(video) = file.video.as_mut() {
                video.next.take();
            }
        }
        self.file = None;
        self.hidden_hold=false;
        self.paused = true;
        self.ended = false;
        self.anchor = (Instant::now(), 0.0);
        let rate = self.num("speed", 1.0);
        self.rate_clock.reset(rate);
        self.subtitle_warning.clear();
        self.subtitle.clear();
        self.publish_bitmap(None);
    }

    fn hw(&self) -> String {
        if qa_bool!(self.headless) {
            return "software".into();
        }
        match std::env::var("MYVID_HWDEC").as_deref() {
            Ok("no" | "software") => "software".into(),
            Ok("cuda") => "cuda".into(),
            Ok("vaapi") => "vaapi".into(),
            _ => "auto".into(),
        }
    }
    pub fn set_epoch(&mut self, epoch: u64) {
        if epoch != self.epoch {
            self.resolving = None;
            self.resolution_hold = false;
            self.open_groups.clear();
            self.archive_wait = None;
        }
        self.epoch = epoch;
    }
    pub fn add(&mut self, path: &str, name: &str, append: bool, direct: bool) {
        self.add_identity(path,name,append,direct,crate::bookmarks::source_key(name));
    }
    pub(crate) fn add_identity(&mut self,path:&str,name:&str,append:bool,direct:bool,key:Option<crate::bookmarks::Key>){
        self.add_entry(path,name,append,direct,false,key);
    }
    pub(crate) fn add_archive_preview(&mut self, path: &str, name: &str, append: bool,key:Option<crate::bookmarks::Key>) {
        self.add_entry(path, name, append, false, true,key);
    }

    fn next_queue_row_id(&mut self) -> QueueRowId {
        self.next_row_id = self.next_row_id.checked_add(1).expect("playlist row identity exhausted");
        QueueRowId(self.next_row_id)
    }

    // The stable identity is independent of the transport URL and survives
    // materialization. A placeholder's path is only a UI click token.
    pub(crate) fn add_deferred(&mut self, source: &str, append: bool) {
        let row_id = self.next_queue_row_id();
        let token = format!("myvid-pending:{}", row_id.0);
        self.add_entry_inner(&token, source, append, false, false,
            crate::bookmarks::source_key(source), row_id, Some(source.into()));
    }

    fn add_entry(&mut self, path: &str, name: &str, append: bool, direct: bool, provisional: bool, key:Option<crate::bookmarks::Key>) {
        let row_id = self.next_queue_row_id();
        self.add_entry_inner(path, name, append, direct, provisional, key, row_id, None);
    }

    fn add_entry_inner(&mut self, path: &str, name: &str, append: bool, direct: bool, provisional: bool,
        key:Option<crate::bookmarks::Key>, row_id: QueueRowId, deferred: Option<std::sync::Arc<str>>) {
        if append&&key.is_some()&&self.list.iter().any(|e|e.bookmark==key){return;}
        let row = PlaylistRow {
            name: name.into(),
            path: path.into(),
            provisional,
        };
        if append {
            self.playlist.push(row.clone());
        } else {
            self.stop();
            self.list.clear();
            self.index = 0;
            self.playlist.replace_with(row.clone());
        }
        self.list.push(Entry {
            row,
            row_id,
            group: None,
            deferred,
            direct,
            external: vec![],
            track_choices: [None, None, None],
            resume_at: self.bookmarks.get(key),bookmark:key,
        });
        if self.list.len() == 1 {
            self.load_index(0);
        } else if append && self.ended && self.index + 1 == self.list.len() - 1 && !self.awaiting_group_members() && self.archive_wait.is_none() {
            // The previous last item may have ended before a newly queued
            // network source finished probing. Continue once it is available.
            self.load_index(self.index + 1);
        }
    }
    pub(crate) fn current_resolution(&self) -> Option<&ResolutionRequest> {
        self.resolving.as_ref()
    }

    // Check both source epoch and the selected row's generation. A second
    // click on the same placeholder, Stop, or new source invalidates all
    // older completions without changing another playlist row.
    fn resolution_index(&self, request: &ResolutionRequest) -> Option<usize> {
        (self.source_current() && self.resolving.as_ref() == Some(request)
            && self.list.get(self.index).is_some_and(|e| e.row_id == request.row && e.deferred.is_some()))
            .then_some(self.index)
    }

    // Atomic splice before opening the first selected materialized member.
    // The caller must supply all verified rows in source order; no empty
    // archive or duplicate materialized bookmark can mutate the queue.
    fn splice_resolution(&mut self, request: &ResolutionRequest, rows: Vec<ResolvedQueueRow>) -> Option<usize> {
        let index = self.resolution_index(request)?;
        if rows.is_empty() { return None; }
        let mut seen = std::collections::HashSet::new();
        for row in &rows {
            if let Some(key) = row.bookmark {
                if !seen.insert(key) || self.list.iter().enumerate().any(|(i, e)| i != index && e.bookmark == Some(key)) {
                    return None;
                }
            }
        }
        let mut entries = Vec::with_capacity(rows.len());
        for (i, item) in rows.into_iter().enumerate() {
            let row_id = if i == 0 { request.row } else { self.next_queue_row_id() };
            entries.push(Entry {
                row: PlaylistRow { path: item.path.into(), name: item.name.into(), provisional: item.provisional },
                row_id,
                group: Some((request.row, request.selection)),
                deferred: None,
                direct: item.direct,
                external: vec![],
                track_choices: [None, None, None],
                resume_at: self.bookmarks.get(item.bookmark),
                bookmark: item.bookmark,
            });
        }
        // An externally queued Stop/Open can advance the source epoch
        // while allocation/bookmark lookups are in progress.
        if self.resolution_index(request) != Some(index) { return None; }
        self.playlist.splice_at(index, entries.iter().map(|e| e.row.clone()));
        self.list.splice(index..index+1, entries);
        self.resolving = None;
        Some(index)
    }

    pub(crate) fn complete_resolution(&mut self, request: &ResolutionRequest, rows: Vec<ResolvedQueueRow>,
        more_members: bool) -> bool {
        let held = self.resolution_hold;
        let Some(index) = self.splice_resolution(request, rows) else { return false; };
        if more_members { self.open_groups.insert((request.row, request.selection)); }
        self.load_index_fresh(index, true);
        // Loading has not pumped audio/video yet. Honor an explicit Pause
        // sent while the selected origin was still resolving.
        if held { let _ = self.command("set", "pause", "yes"); }
        true
    }

    fn group_key(request: &ResolutionRequest) -> (QueueRowId, u64) {
        (request.row, request.selection)
    }

    // A materialized archive may finish its remaining members while another
    // row plays. Insert only adjacent to its stable group, never at the
    // global queue tail, and adjust the current index without reopening it.
    fn insert_resolution_members(&mut self, request: &ResolutionRequest, rows: Vec<ResolvedQueueRow>) -> Option<usize> {
        let group = Self::group_key(request);
        if !self.source_current() || request.epoch != self.epoch || !self.open_groups.contains(&group) || rows.is_empty() {
            return None;
        }
        let at = self.list.iter().rposition(|entry| entry.group == Some(group))? + 1;
        let mut seen = std::collections::HashSet::new();
        for row in &rows {
            if let Some(key) = row.bookmark {
                if !seen.insert(key) || self.list.iter().any(|entry| entry.bookmark == Some(key)) {
                    return None;
                }
            }
        }
        let mut entries = Vec::with_capacity(rows.len());
        for row in rows {
            entries.push(Entry {
                row: PlaylistRow { name: row.name.into(), path: row.path.into(), provisional: row.provisional },
                row_id: self.next_queue_row_id(),
                group: Some(group),
                deferred: None,
                direct: row.direct,
                external: vec![],
                track_choices: [None, None, None],
                resume_at: self.bookmarks.get(row.bookmark),
                bookmark: row.bookmark,
            });
        }
        let count = entries.len();
        if !self.source_current() || self.epoch != request.epoch || !self.open_groups.contains(&group) {
            return None;
        }
        self.playlist.insert_many(at, entries.iter().map(|entry| entry.row.clone()));
        self.list.splice(at..at, entries);
        if self.index >= at { self.index += count; }
        Some(at)
    }

    pub(crate) fn append_resolution_members(&mut self, request: &ResolutionRequest,
        rows: Vec<ResolvedQueueRow>) -> bool {
        let Some(at) = self.insert_resolution_members(request, rows) else { return false; };
        if self.ended && self.index + 1 == at &&
            self.list[self.index].group == Some(Self::group_key(request)) {
            self.advance_archive_wait_if_ready();
        }
        true
    }

    fn awaiting_group_members(&self) -> bool {
        let Some(group) = self.list.get(self.index).and_then(|entry| entry.group) else { return false; };
        self.open_groups.contains(&group)
            && self.list.get(self.index + 1).is_none_or(|entry| entry.group != Some(group))
    }

    fn advance_archive_wait_if_ready(&mut self) {
        let Some(held) = self.archive_wait else { return; };
        if self.awaiting_group_members() { return; }
        if self.index + 1 >= self.list.len() {
            // The final member really ended and there is no later row.
            self.archive_wait = None;
            self.status.clear();
        } else if !held {
            self.load_index_fresh(self.index + 1, true);
        }
    }

    pub(crate) fn finish_resolution_group(&mut self, request: &ResolutionRequest) -> bool {
        let group = Self::group_key(request);
        if !self.source_current() || self.epoch != request.epoch || !self.open_groups.remove(&group) {
            return false;
        }
        if self.ended && self.list.get(self.index).is_some_and(|entry| entry.group == Some(group)) {
            self.advance_archive_wait_if_ready();
        }
        true
    }

    // Leave an unresolved failed row retryable rather than silently
    // skipping it or consuming a different source's selection.
    pub(crate) fn fail_resolution(&mut self, request: &ResolutionRequest, error: String) -> bool {
        if self.resolution_index(request).is_none() { return false; }
        self.resolving = None;
        self.resolution_hold = false;
        self.status = error;
        true
    }

    pub(crate) fn source_current(&self) -> bool {
        self.revision.load(Ordering::Acquire) == self.epoch
    }

    pub(crate) fn drained_archive_preview(&self) -> Option<&str> {
        if !self.ended || !self.source_current() {
            return None;
        }
        self.list
            .get(self.index)
            .filter(|item| item.row.provisional)
            .map(|item| &*item.row.path)
    }

    pub(crate) fn promote_archive_preview(&mut self, path: &str) {
        if let Some((i, item)) = self
            .list
            .iter_mut()
            .enumerate()
            .find(|(_, item)| item.row.provisional && &*item.row.path == path)
        {
            item.row.provisional = false;
            self.playlist.replace_at(i, item.row.clone());
        }
    }

    pub(crate) fn revoke_archive_preview(&mut self, path: &str, follow: bool) {
        let Some(removed) = self
            .list
            .iter()
            .position(|item| item.row.provisional && &*item.row.path == path)
        else {
            return;
        };
        let was_active = self.index == removed;
        if was_active {
            self.stop();
        }
        self.list.remove(removed);
        self.playlist.remove(removed);
        if was_active && follow && removed < self.list.len() && self.source_current() {
            self.load_index_fresh(removed,true);
        } else if removed < self.index {
            self.index -= 1;
        } else if was_active {
            self.index = removed.min(self.list.len().saturating_sub(1));
        }
    }

    pub(crate) fn current_entry_path(&self)->Option<&str>{self.list.get(self.index).map(|e|&*e.row.path)}
    pub(crate) fn restart_active_path(&mut self,path:&str,target:f64,direct:bool) {
        if !target.is_finite()||target<0.0{return;}
        let index=self.index;
        let Some(entry)=self.list.get_mut(index) else{return;};
        if entry.row.provisional{return;}
        let selections=["vid","aid","sid"].map(|key|(key,self.controls.get(key).cloned()));
        entry.row.path=path.into();entry.direct=direct;
        self.playlist.replace_at(index,entry.row.clone());
        self.load_index_fresh(index,false);
        self.paused=true;self.anchor=(Instant::now(),0.0);
        // A reclaimed adaptive row has preserved its own choices/external
        // tracks and load_index_fresh already restored those. Controls can
        // still describe the previously selected row; never overwrite the
        // recovered adaptive row with those stale selections.
        if !direct && self.file.is_some(){
            for (key,value) in selections{
                if let Some(value)=value {if self.controls.get(key)!=Some(&value){let _=self.select(key,&value);}}
            }
        }
        self.paused=true;self.anchor=(Instant::now(),target);
        let Some(file)=self.file.as_ref() else{self.restart_failed=true;self.status="Restart failed: could not open the new stream".into();return;};
        if file.duration>0.0&&target>file.duration+0.001{
            self.restart_failed=true;self.status="Restart failed: the replacement stream is shorter".into();return;
        }
        let control=self.seek_control.clone();
        let Some((request,_))=control.offer(self.epoch,self.serial,target,"absolute+exact",target,0.0,||{}) else {
            self.restart_failed=true;self.status="Restart failed: could not establish a fresh target".into();return;
        };
        if control.take(self.epoch,self.serial).is_none(){self.restart_failed=true;return;}
        // No input seek: decode/discard the new representation from the
        // beginning until its real PTS reaches the frozen previous position.
        self.invalidate_presented();self.floor=target;self.anchor=(Instant::now(),target);
        self.active_seek=Some(request);self.restart_scan=Some(request.ticket);self.preroll=None;
        self.status="Redownloading stream to the previous position…".into();
    }
    fn checkpoint_current(&mut self) {
        // A pending exact seek, scrub preview or initial preroll is not a
        // confirmed playback position. Never overwrite the saved row with it.
        if self.file.is_none() || self.ended || self.active_seek.is_some() || self.scrub_preview.is_some()
            || self.preroll.is_some() || self.resume_ticket.is_some() || self.restart_failed {return;}
        let at=self.position();
        if at.is_finite() && at>=0.0 {
            self.record_position(at);
        }
    }
    fn record_position(&mut self,at:f64){if let Some(entry)=self.list.get_mut(self.index){entry.resume_at=at;self.bookmarks.record(entry.bookmark,at);}}
    pub(crate) fn save_positions(&mut self){self.checkpoint_current();self.bookmarks.flush();self.last_bookmark=Instant::now();}
    pub(crate) fn bookmark_tick(&mut self){if !self.paused&&!self.ended&&self.last_bookmark.elapsed()>=Duration::from_secs(30){self.save_positions();}}
    pub fn load_index(&mut self, index: usize) {
        if index >= self.list.len() {return;}
        self.save_positions();
        self.load_index_fresh(index,true);
    }
    fn load_index_fresh(&mut self,index:usize,restore:bool){
        if index>=self.list.len(){return;}
        let next_serial=self.serial.wrapping_add(1).max(1);
        self.seek_control.begin_row(self.epoch,next_serial);
        self.stop();
        self.index = index;
        if let Some(source) = self.list[index].deferred.clone() {
            crate::transport::select_playback_cache(None);
            self.resolution_generation = self.resolution_generation.checked_add(1).expect("playlist selection generation exhausted");
            self.resolving = Some(ResolutionRequest {
                source,
                row: self.list[index].row_id,
                epoch: self.epoch,
                selection: self.resolution_generation,
            });
            self.serial = next_serial;
            self.status = "Opening queued source...".into();
            return;
        }
        let saved=if restore{self.list[index].resume_at}else{0.0};
        if crate::transport::select_playback_cache(Some(&self.list[index].row.path)) {
            // The previous nonseekable stream lost retained bytes only
            // when a different selected source needed the bounded pool.
            // Freeze the saved cursor and offer the existing explicit
            // restart action. Never silently issue a replacement GET.
            self.serial=next_serial;
            self.paused=true;
            self.anchor=(Instant::now(),if saved.is_finite(){saved.max(0.0)}else{0.0});
            self.restart_failed=true;
            self.status="Previous stream cache reclaimed; restart to redownload to the saved position.".into();
            return;
        }
        // Establish the restore ticket before opening; a newer seek from the
        // UI while open blocks supersedes this ticket, not the reverse.
        let resume=if saved.is_finite()&&saved>0.05 {
            let control=self.seek_control.clone();
            control.offer(self.epoch,next_serial,saved,"absolute+exact",0.0,0.0,||{}).and_then(|(request,_)|{
                control.take_row_restore(request).then_some(request)
            })
        }else{None};
        self.resume_ticket=resume.map(|r|r.ticket);
        self.force_rgba.reset_row();
        crate::transport::take_cold_range_refusal(&self.list[index].row.path);
        let result = self.open(index);
        let cold=crate::transport::take_cold_range_refusal(&self.list[index].row.path);
        if self.revision.load(Ordering::Relaxed) != self.epoch {
            return;
        }
        match result {
            Ok(file) => {
                self.status.clear();
                self.frame_id = 0;
                self.gpu_frames = 0;
                self.seek_count = 0;
                self.seek_forward_reused = 0;
                self.seek_nonref_prefix_packets = 0;
                self.network_pause_interrupts = 0;
                self.video_packets = 0;
                self.preroll_frames = 0;
                #[cfg(any(test, feature = "qa"))]
                { self.late_frames = Loss::default(); }
                #[cfg(any(test, feature = "qa"))]
                { self.overwritten_frames = Loss::default(); }
                #[cfg(any(test, feature = "qa"))]
                { self.send_time = WorkTime::default(); }
                #[cfg(any(test, feature = "qa"))]
                { self.read_time = WorkTime::default(); }
                self.vod_read_debt.clear();
                self.rebuffer_events=0;self.rebuffer_wall_ms=0.0;
                #[cfg(any(test, feature = "qa"))]
                { self.receive_time = WorkTime::default(); }
                if let Ok(mut frames) = self.frames.lock() {
                    frames.dequeued = 0;
                    frames.invalidated = 0;
                }
                self.audio_frames = 0;
                self.decoded_audio_frames = 0;
                self.discarded_caption_packets = 0;
                #[cfg(any(test, feature = "qa"))]
                {
                    self.audio_clock_probe = AudioClockProbe {
                        enabled: self.audio_clock_probe.enabled,
                        ..AudioClockProbe::default()
                    };
                }
                self.controls.insert(
                    "vid".into(),
                    file.video
                        .as_ref()
                        .map_or("no".into(), |v| (v.stream + 1).to_string()),
                );
                self.controls.insert(
                    "aid".into(),
                    file.audio
                        .as_ref()
                        .map_or("no".into(), |a| (a.stream + 1).to_string()),
                );
                self.controls.insert(
                    "sid".into(),
                    file.subtitle
                        .as_ref()
                        .map_or("no".into(), |s| (s.stream + 1).to_string()),
                );
                self.file = Some(file);
                self.paused = false;
                self.floor = 0.0;
                self.anchor = (Instant::now(), 0.0);
                self.serial = next_serial;
                self.begin_preroll();
                let external = self.list[index]
                    .external
                    .iter()
                    .filter(|e| e.selected && (e.kind != ffmpeg::media::Type::Subtitle ||
                        self.controls.get("sub-visibility").is_none_or(|v| v != "no")))
                    .map(|e| (e.id, e.kind))
                    .collect::<Vec<_>>();
                for (id, kind) in external {
                    if let Err(error) = self.select(
                        if kind == ffmpeg::media::Type::Audio {
                            "aid"
                        } else {
                            "sid"
                        },
                        &id.to_string(),
                    ) {
                        if kind == ffmpeg::media::Type::Subtitle {
                            self.list[index].forget_failed_external_subtitle(id);
                            self.subtitle_warning = format!("Subtitles unavailable: {error}");
                        }
                    }
                }
                let choices = self.list[index].track_choices.clone();
                for (key, choice) in ["vid", "aid", "sid"].into_iter().zip(choices) {
                    if let Some(choice) = choice {
                        let restore = if key == "vid" {
                            // Numeric video choices were already attempted
                            // during open, before allocating the decoder.
                            video_choice::needs_post_open_restore(
                                &choice, self.controls.get(key).map(String::as_str))
                        } else {
                            self.controls.get(key) != Some(&choice)
                        };
                        if restore {
                            if let Err(error) = self.select(key, &choice) {
                                if key == "sid" && choice.parse::<usize>().ok()
                                    .is_some_and(|id| self.list[index].forget_failed_external_subtitle(id))
                                {
                                    self.subtitle_warning = format!("Subtitles unavailable: {error}");
                                }
                            }
                        }
                    }
                }
                if self.list[index].external.is_empty() {
                    let path = self.list[index].row.path.clone();
                    let candidates = local_caption_paths(&path);
                    for path in candidates {
                        let select = self.can_auto_subtitle();
                        let _ = self.add_external(&path, ffmpeg::media::Type::Subtitle, select);
                    }
                }
                if let Some(request)=resume {
                    if self.seek_control.newer_than(request){self.resume_ticket=None;return;}
                    let duration=self.file.as_ref().map_or(0.0,|f|f.duration);
                    if duration>0.0 && saved>=duration-0.001 {
                        self.record_position(0.0);self.bookmarks.flush();self.resume_ticket=None;
                        self.seek_control.settle(request,Ok((None,self.present_epoch)));
                    }else{
                        let seekable=self.file.as_ref().is_some_and(|f| unsafe {
                            let pb=(*f.input.as_ptr()).pb;
                            f.regular_local||self.list[index].direct||pb.is_null()||((*pb).seekable&ffmpeg::ffi::AVIO_SEEKABLE_NORMAL)!=0
                        });
                        if seekable {
                            self.apply_seek(request);
                        }else if duration>0.0 {
                            // Selecting this row deliberately opened a fresh
                            // finite forward-only stream. Never seek an old
                            // unverified range; scan safely from its beginning.
                            self.invalidate_presented();self.floor=saved;self.anchor=(Instant::now(),saved);
                            self.active_seek=Some(request);self.resume_scan=true;self.preroll=None;
                            self.status="Restoring queued position…".into();
                        }else{
                            self.paused=true;self.status="Saved position cannot be restored on this live stream".into();
                            self.seek_control.settle(request,Err(()));
                        }
                    }
                }
            }
            Err(e) => {
                self.status = match e {
                    MediaOpenFailure::Input(e) if admitted_child_refused(&self.list[index].row.path,e) =>
                        ADAPTIVE_CHILD_REFUSED.into(),
                    MediaOpenFailure::Input(_) if cold =>
                        "Cannot open media: required metadata is outside the buffer and the server does not verify byte ranges".into(),
                    MediaOpenFailure::Input(e) => format!("Cannot open media: {e}"),
                    MediaOpenFailure::Decoder(e) => format!("Cannot open media: {e}"),
                };
                if let Some(request)=resume{self.seek_control.settle(request,Err(()));}
            },
        }
    }
    fn open(&self, index: usize) -> Result<File, MediaOpenFailure> {
        ffmpeg::init()?;
        let entry = &self.list[index];
        let input = open_input(
            &entry.row.path,
            entry.direct,
            &self.revision,
            self.epoch,
            &self.seek_control,
        )?;
        let duration = (input.duration() as f64 / 1_000_000.0).max(0.0);
        let start = unsafe { (*input.as_ptr()).start_time };
        let start = if start == ffmpeg::ffi::AV_NOPTS_VALUE {
            0.0
        } else {
            start as f64 / 1_000_000.0
        };
        let mut first_failure = None;
        let explicit_audio = entry.track_choices[1].as_deref();
        let audio = explicit_audio.and_then(|id| id.parse::<usize>().ok())
            .and_then(|n| n.checked_sub(1)).and_then(|n| input.stream(n))
            .filter(|s| s.parameters().medium() == ffmpeg::media::Type::Audio)
            .and_then(|s| attempt_initial_decoder(s, "audio", &mut first_failure, Audio::new))
            .or_else(|| preferred_track(&input, ffmpeg::media::Type::Audio)
                .and_then(|s| attempt_initial_decoder(s, "audio", &mut first_failure, Audio::new)))
            .or_else(|| input.streams().best(ffmpeg::media::Type::Audio)
                .and_then(|s| attempt_initial_decoder(s, "audio", &mut first_failure, Audio::new)));
        let hw = self.hw();
        let video = video_choice::open_initial_video(
            entry.track_choices[0].as_deref(),
            audio.is_some(),
            |index| input.stream(index)
                .is_some_and(|s| s.parameters().medium() == ffmpeg::media::Type::Video),
            || input.streams().best(ffmpeg::media::Type::Video).map(|s| s.index())
                // A demuxer can identify video without ranking a usable
                // default. If no audio can admit the row, try that real track
                // rather than misreporting that it does not exist.
                .or_else(|| audio.is_none().then(|| input.streams()
                    .find(|s| s.parameters().medium() == ffmpeg::media::Type::Video)
                    .map(|s| s.index())).flatten()),
            |index| input.stream(index).and_then(|s|
                attempt_initial_decoder(s, "video", &mut first_failure, |s| Video::new(s, &hw))),
        );
        if video.is_none() && audio.is_none() {
            return Err(first_failure.map_or_else(|| ffmpeg::Error::StreamNotFound.into(), MediaOpenFailure::Decoder));
        }
        // A successful independently usable track keeps the row playable;
        // a failed preferred decoder does not become a fatal open error.
        let explicit_sub = entry.track_choices[2].as_deref();
        let subtitle = if explicit_sub == Some("no")
            || self.controls.get("sub-visibility").is_some_and(|v| v == "no") {
            None
        } else if let Some(id) = explicit_sub {
            id.parse::<usize>().ok().and_then(|n| n.checked_sub(1)).and_then(|n| input.stream(n))
              .filter(|s| s.parameters().medium() == ffmpeg::media::Type::Subtitle)
              .and_then(|s| Subtitle::new(s).ok())
        } else {
            preferred_track(&input, ffmpeg::media::Type::Subtitle).and_then(|s| Subtitle::new(s).ok())
        };
        let metadata_title=input.metadata().get("title").filter(|s|!s.trim().is_empty()).map(str::to_owned);
        let title_is_metadata=metadata_title.is_some();
        let title = metadata_title
            .unwrap_or_else(|| {
                std::path::Path::new(&*entry.row.name)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&entry.row.name)
                    .to_owned()
            });
        let mut tracks: Vec<Value> = input
            .streams()
            .filter_map(|s| {
                let id = s.index() + 1;
                track(s, id, None)
            })
            .collect();
        tracks.extend(entry.external.iter().map(|e| e.info.clone()));
        let regular_local = !entry.direct
            && std::fs::metadata(&*entry.row.path).is_ok_and(|m| m.is_file());
        let mov = input.format().name().split(',').any(|format| format == "mov");
        let regular_local_mov = regular_local && mov;
        let progressive_mov = !entry.direct && !regular_local && mov;
        // A stable container's demux index belongs to this opened input
        // even when its bytes arrive through the progressive HTTP adapter.
        // Adaptive stream indexes are discontinuous; do not extend reuse there.
        let indexed_container = input.format().name().split(',').any(|f| matches!(f,"matroska" | "webm" | "mov"));
        let hls_interleave=entry.direct&&input.format().name().split(',').any(|f|f=="hls");
        Ok(File {
            input,
            duration,
            start,
            regular_local,
            regular_local_mov,
            progressive_mov,
            indexed_container,
            cache_observations:(!entry.direct&&!regular_local&&crate::transport::is_ram_cache_route(&entry.row.path)).then(Observations::default),
            video,
            audio,
            subtitle,
            external_audio: None,
            external_subtitle: None,
            tracks: tracks.into(),
            pending: None,
            deferred_audio: VecDeque::new(),
            deferred_audio_bytes: 0,
            hls_interleave,
            deferred_video: VecDeque::new(),
            deferred_video_bytes: 0,
            deferred_video_peak_bytes: 0,
            deferred_video_peak_packets: 0,
            eof: false,
            title,
            title_is_metadata,
        })
    }
    fn num(&self, k: &str, default: f64) -> f64 {
        self.controls
            .get(k)
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(default)
    }
    fn clock_running(&self) -> bool {
        !self.restart_failed && !self.paused && !self.hidden_hold && !self.ended && self.preroll.is_none()
            && self.active_seek.is_none() && self.scrub_preview.is_none()
    }
    fn unclamped_position(&self) -> f64 {
        if self.clock_running() {
            self.rate_clock.sample(self.anchor.1, self.anchor.0.elapsed().as_secs_f64()).0
        } else { self.anchor.1 }
    }
    fn position(&self) -> f64 {
        let base = self.unclamped_position();
        let duration = self.file.as_ref().map_or(0.0, |f| f.duration);
        if duration > 0.0 {
            base.clamp(0.0, duration)
        } else {
            base.max(0.0)
        }
    }
    fn seek(&mut self, time: f64) -> Result<(), ffmpeg::Error> {
        self.seek_with_kind(time, false)
    }
    fn seek_with_kind(&mut self, time: f64, preview: bool) -> Result<(), ffmpeg::Error> {
        self.retargetable_demux = false;
        self.scrub_preview = None;
        if !time.is_finite() {
            return Err(ffmpeg::Error::InvalidData);
        }
        let subtitle_delay=self.num("sub-delay",0.0);
        let Some(file) = self.file.as_mut() else {
            return Ok(());
        };
        // An interrupted/refused replacement seek must never leave the old
        // ticket's decoder-wide discard policy active.
        if let Some(v) = file.video.as_mut() { v.end_nonref_prefix(); }
        let at = if file.duration > 0.0 {
            time.clamp(0.0, file.duration)
        } else {
            time.max(0.0)
        };
        let abs = ((at + file.start) * 1_000_000.0) as i64;
        clear_interrupted_io(&mut file.input);
        // An explicitly requested new seek realigns the old parser, not
        // a silent continuation after the truncated child. A fresh failure
        // during this operation still earns its own independent receipt.
        dash_io::begin_seek(&file.input);
        let demux_seek = (|| if preview {
            let v = file.video.as_ref().filter(|v| v.time_base.is_finite() && v.time_base > 0.0)
                .ok_or(ffmpeg::Error::StreamNotFound)?;
            let ts = ((at + file.start) / v.time_base) as i64;
            let result = unsafe {
                ffmpeg::ffi::av_seek_frame(file.input.as_mut_ptr(), v.stream as i32, ts,
                    ffmpeg::ffi::AVSEEK_FLAG_BACKWARD)
            };
            if result < 0 { Err(result.into()) } else { Ok(()) }
        } else {
            file.input.seek(abs, ..abs.saturating_add(1))
        })();
        dash_io::end_seek(&file.input);
        dash_io::finish(&file.input, demux_seek)?;
        self.pause_read_cut = None;
        self.seek_count = self.seek_count.saturating_add(1);
        self.paused_target_ready = false;
        // The primary demuxer accepted a new timeline. Neither old GPU
        // surfaces nor subtitles may escape while an alternate track seeks.
        self.invalidate_presented();
        self.subtitle.clear();
        self.publish_bitmap(None);
        let file = self.file.as_mut().ok_or(ffmpeg::Error::StreamNotFound)?;
        // The primary demux seek must succeed first. For progressive HTTP
        // only admit an ordinary, verified RAM route with a seekable AVIO.
        let progressive_seek = file.progressive_mov && !preview
            && unsafe {
                let pb = (*file.input.as_ptr()).pb;
                !pb.is_null() && ((*pb).seekable & ffmpeg::ffi::AVIO_SEEKABLE_NORMAL) != 0
            }
            && self.list.get(self.index).is_some_and(|entry|
                crate::transport::verified_progressive_seek(&entry.row.path));
        if let Some(v) = file.video.as_mut() {
            v.end_nonref_prefix();
            v.nonref_prefix_open = !preview && v.progressive_nonref_codec
                && (file.regular_local_mov || progressive_seek);
            v.decoder.flush();
            v.corruption.consecutive = 0;
            v.discard_next();
            v.next_pts = at;
            v.snap_last_pts = None;
            v.last_due_pts = None;
            v.sealed = false;
            v.drained = false;
        }
        if let Some(a) = file.audio.as_mut() {
            a.reset()?;
        }
        if let Some(a) = file.external_audio.as_mut() {
            if preview {
                a.track.drop_output();
            } else {
                clear_interrupted_io(&mut a.input);
                if a.input.seek((at * 1_000_000.0) as i64, ..).is_err() {
                    if let Ok(input) = open_input(
                        &a.path,
                        false,
                        &self.revision,
                        self.epoch,
                        &self.seek_control,
                    ) {
                        a.input = input;
                    }
                }
                a.track.reset()?;
                a.end = false;
                a.pending = None;
            }
        }
        if let Some(s) = file.subtitle.as_mut() {
            // Same regular local input and selected stream only; no carry
            // on preview, live/network or a new track/source decoder.
            let known=(!preview&&file.regular_local).then_some(at-subtitle_delay);
            s.reset_for_seek(known);
        }
        if !preview {
            if let Some(s) = file.external_subtitle.as_mut() {
                clear_interrupted_io(&mut s.input);
                if s.input.seek((at * 1_000_000.0) as i64, ..).is_err() {
                    if let Ok(input) = open_input(
                        &s.path,
                        false,
                        &self.revision,
                        self.epoch,
                        &self.seek_control,
                    ) {
                        s.input = input;
                    }
                    // Reopening (or a failed seek) invalidates this owner's
                    // exact context qualification, even if the path matches.
                    s.regular_local=false;
                    s.track.reset();
                }else{
                    s.track.reset_for_seek(s.regular_local.then_some(at-subtitle_delay));
                }
                s.end = false;
            }
        }
        file.pending = None;
        file.deferred_audio.clear();
        file.deferred_audio_bytes = 0;
        file.deferred_video.clear();
        file.deferred_video_bytes=0;
        file.eof = false;
        self.archive_wait = None;
        self.ended = false;
        self.anchor = (Instant::now(), at);
        let rate = self.num("speed", 1.0);
        self.rate_clock.reset(rate);
        self.floor = if preview { f64::NEG_INFINITY } else { at };
        self.begin_preroll();
        Ok(())
    }
    // A seek that already moved the demuxer normally completes on the
    // first video PTS at its floor. Disabling that video track removes the
    // only producer of this receipt. Retire that presentation generation
    // and use the ordinary audio-only seek semantics instead of keeping
    // pump() in video preroll (which suppresses audio decoding).
    fn retire_disabled_video(&mut self, position: f64) -> Result<(), ffmpeg::Error> {
        self.release_preroll("video-disabled");
        self.invalidate_presented();
        self.retargetable_demux = false;
        // A restart/restore scan has not yet reached its target. It can
        // continue against real audio PTS; it must not be settled early.
        if self.restart_scan.is_some() || self.resume_scan {
            if self.file.as_ref().is_some_and(|f| f.audio.is_none() && f.external_audio.is_none()) {
                self.playback_error(ffmpeg::Error::StreamNotFound);
            }
            return Ok(());
        }
        let request = self.active_seek.take();
        let preview = self.scrub_preview.take();
        let was_preview = preview.is_some() || request.is_some_and(|r| r.preview);
        if request.is_some() || was_preview {
            self.anchor = (Instant::now(), position);
            // A backward keyframe preview may have left the floor at -inf.
            // Audio must start at the current media position, not at that
            // earlier decode cut. External tracks were deliberately not
            // moved for previews, and require the same realignment used
            // when the scrub preview expires.
            if was_preview {
                self.floor = position;
                if !request.is_some_and(|r| self.seek_control.newer_than(r))
                    && self.file.as_ref().is_some_and(|f| f.external_audio.is_some() || f.external_subtitle.is_some())
                {
                    if let Err(error) = self.seek(position) {
                        if let Some(request) = request { self.seek_control.settle(request, Err(())); }
                        self.playback_error(error);
                        return Err(error);
                    }
                }
            }
        }
        if let Some(request) = request.filter(|r| !self.seek_control.newer_than(*r)) {
            if self.resume_ticket == Some(request.ticket) {
                self.resume_ticket = None;
                self.record_position(position);
                self.status.clear();
            }
            self.seek_control.settle(request, if request.preview { Err(()) } else {
                Ok((None, self.present_epoch))
            });
        }
        self.paused_target_ready = self.paused;
        Ok(())
    }

    fn select(&mut self, key: &str, id: &str) -> Result<(), ffmpeg::Error> {
        let position = self.position();
        let hw = self.hw();
        let Some(file) = self.file.as_mut() else {
            return Ok(());
        };
        let kind = match key {
            "vid" => ffmpeg::media::Type::Video,
            "aid" => ffmpeg::media::Type::Audio,
            _ => ffmpeg::media::Type::Subtitle,
        };
        let disabling_video = kind == ffmpeg::media::Type::Video && id == "no" && file.video.is_some();
        if kind==ffmpeg::media::Type::Video {
            file.deferred_video.clear();file.deferred_video_bytes=0;
        }
        if id == "no" {
            match kind {
                ffmpeg::media::Type::Video => {
                    file.video = None;
                }
                ffmpeg::media::Type::Audio => {
                    file.audio = None;
                    file.external_audio = None;
                }
                _ => {
                    file.subtitle = None;
                    file.external_subtitle = None;
                    self.subtitle.clear();
                }
            }
        } else {
            let n = id
                .parse::<usize>()
                .map_err(|_| ffmpeg::Error::InvalidData)?;
            if let Some(ext) = self.list[self.index]
                .external
                .iter()
                .find(|x| x.id == n && x.kind == kind)
            {
                let local_path=kind==ffmpeg::media::Type::Subtitle
                    &&!ext.path.contains("://")&&std::fs::metadata(&ext.path).is_ok_and(|m|m.is_file());
                let input = open_input(
                    &ext.path,
                    false,
                    &self.revision,
                    self.epoch,
                    &self.seek_control,
                )?;
                let regular_local=local_path&&unsafe{
                    let pb=(*input.as_ptr()).pb;
                    !pb.is_null()&&((*pb).seekable&ffmpeg::ffi::AVIO_SEEKABLE_NORMAL)!=0
                };
                let stream = input
                    .streams()
                    .best(kind)
                    .ok_or(ffmpeg::Error::StreamNotFound)?;
                match kind {
                    ffmpeg::media::Type::Audio => {
                        let track = Audio::new(stream)?;
                        file.audio = None;
                        file.external_audio = Some(External {
                            path: ext.path.clone(),
                            input,
                            track,
                            end: false,
                            pending: None,
                            regular_local:false,
                        });
                    }
                    ffmpeg::media::Type::Subtitle => {
                        let track = Subtitle::new(stream)?;
                        file.subtitle = None;
                        file.external_subtitle = Some(External {
                            path: ext.path.clone(),
                            input,
                            track,
                            end: false,
                            pending: None,
                            regular_local,
                        });
                    }
                    _ => return Err(ffmpeg::Error::InvalidData),
                }
            } else {
                let stream = file
                    .input
                    .stream(n.checked_sub(1).ok_or(ffmpeg::Error::InvalidData)?)
                    .filter(|s| s.parameters().medium() == kind)
                    .ok_or(ffmpeg::Error::StreamNotFound)?;
                match kind {
                    ffmpeg::media::Type::Video => file.video = Some(Video::new(stream, &hw)?),
                    ffmpeg::media::Type::Audio => {
                        file.audio = Some(Audio::new(stream)?);
                        file.external_audio = None;
                    }
                    _ => {
                        file.subtitle = Some(Subtitle::new(stream)?);
                        file.external_subtitle = None;
                    }
                }
            }
        }
        let selected = id.parse::<usize>().ok();
        for e in self.list[self.index]
            .external
            .iter_mut()
            .filter(|e| e.kind == kind)
        {
            e.selected = selected == Some(e.id);
        }
        if kind == ffmpeg::media::Type::Subtitle {
            self.subtitle_warning.clear();
            self.subtitle.clear();
            self.publish_bitmap(None);
        }
        self.controls.insert(key.into(), id.into());
        if kind == ffmpeg::media::Type::Audio {
            self.anchor = (Instant::now(), position);
            let rate = self.num("speed", 1.0);
            self.rate_clock.reset(rate);
        }
        if disabling_video {
            self.retire_disabled_video(position)?;
        }
        if kind == ffmpeg::media::Type::Video && id != "no" && self.ended {
            // Keep the terminal playback state. Play/resume must still
            // restart at zero, not resume after an implicit seek to EOF.
            self.invalidate_presented();
        } else if position > 0.05 && id != "no" {
            // A successful seek already invalidates presentation. If the
            // newly selected video cannot seek (e.g. a live input), still
            // retire the old track's queued surfaces and renderer epoch.
            if self.seek(position).is_err() && kind == ffmpeg::media::Type::Video {
                self.invalidate_presented();
            }
        } else if kind == ffmpeg::media::Type::Video && id != "no" {
            self.invalidate_presented();
            self.begin_preroll();
        }
        Ok(())
    }
    pub(crate) fn can_auto_subtitle(&self) -> bool {
        self.list.get(self.index).is_some_and(|entry| entry.track_choices[2].is_none())
            && self.controls.get("sub-visibility").is_none_or(|v| v != "no")
            && self.controls.get("sid").is_none_or(|v| v == "no")
    }
    fn remember_track(&mut self, key: &str) {
        if let (Some(slot), Some(entry)) = (choice_index(key), self.list.get_mut(self.index)) {
            entry.track_choices[slot] = self.controls.get(key).cloned();
        }
    }
    fn select_user(&mut self, key: &str, id: &str) -> Result<(), ffmpeg::Error> {
        if self.file.is_none() { return Ok(()); }
        self.select(key, id)?;
        self.remember_track(key);
        if key == "sid" && id != "no" {
            self.controls.insert("sub-visibility".into(), "yes".into());
        }
        Ok(())
    }
    fn add_external(
        &mut self,
        path: &str,
        kind: ffmpeg::media::Type,
        select: bool,
    ) -> Result<(), ffmpeg::Error> {
        if self.file.is_none() {
            return Err(ffmpeg::Error::StreamNotFound);
        }
        if let Some(e) = self.list[self.index]
            .external
            .iter()
            .find(|e| e.path == path && e.kind == kind)
        {
            let id = e.id.to_string();
            if select {
                let key=if kind==ffmpeg::media::Type::Audio{"aid"}else{"sid"};
                if kind==ffmpeg::media::Type::Subtitle&&self.controls.get(key)==Some(&id)
                    &&self.file.as_ref().and_then(|f|f.external_subtitle.as_ref()).is_some_and(|s|s.path==path){return Ok(());}
                return self.select(key,&id);
            }
            return Ok(());
        }
        let input = open_input(path, false, &self.revision, self.epoch, &self.seek_control)?;
        let stream = input
            .streams()
            .best(kind)
            .ok_or(ffmpeg::Error::StreamNotFound)?;
        let id = self.external_id;
        let t = track(stream, id, Some(path)).ok_or(ffmpeg::Error::StreamNotFound)?;
        self.external_id += 1;
        self.list[self.index].external.push(ExternalTrack {
            id,
            path: path.into(),
            kind,
            info: t.clone(),
            selected: false,
        });
        self.file.as_mut().unwrap().tracks.push(t);
        if select {
            self.select(
                if kind == ffmpeg::media::Type::Audio {
                    "aid"
                } else {
                    "sid"
                },
                &id.to_string(),
            )?;
        }
        Ok(())
    }
    pub fn command(&mut self, a: &str, b: &str, c: &str) -> Result<(), ffmpeg::Error> {
        match a {
            "stop" => {self.save_positions();self.stop();},
            "playlist-next" => self.load_index(self.index.saturating_add(1)),
            "playlist-prev" => {
                if self.index > 0 {
                    self.load_index(self.index - 1)
                }
            }
            "playlist-play-index" => {
                if let Ok(i) = b.parse::<usize>() {
                    // A CRC failure may remove a visible index before the
                    // queued click arrives. Do not select a different row.
                    if self
                        .list
                        .get(i)
                        .is_some_and(|entry| c.is_empty() || &*entry.row.path == c)
                    {
                        self.load_index(i);
                    }
                }
            }
            "seek" => {
                if self.restart_failed{return Err(ffmpeg::Error::InvalidData);}
                let n = b.parse::<f64>().map_err(|_| ffmpeg::Error::InvalidData)?;
                let at = if c.starts_with("absolute-percent") {
                    self.file.as_ref().map_or(0.0, |f| f.duration) * n / 100.0
                } else if c.starts_with("absolute") {
                    n
                } else {
                    self.position() + n
                };
                self.seek(at)?;
            }
            "cycle" => {
                let kind = match b {
                    "vid" => "video",
                    "aid" => "audio",
                    "sid" => "sub",
                    _ => return Ok(()),
                };
                let mut ids = self
                    .file
                    .as_ref()
                    .map(|f| {
                        f.tracks
                            .iter()
                            .filter(|t| t["type"] == kind)
                            .filter_map(|t| t["id"].as_u64().map(|id| id.to_string()))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                ids.push("no".into());
                let next = ids
                    .iter()
                    .position(|id| self.controls.get(b) == Some(id))
                    .map_or(0, |i| (i + 1) % ids.len());
                self.select_user(b, &ids[next])?;
            }
            "set" => match b {
                "pause" => {
                    let pause = c == "yes";
                    if self.resolving.is_some() {
                        self.resolution_hold = pause;
                        return Ok(());
                    }
                    if let Some(held) = self.archive_wait.as_mut() {
                        // Play during an unfinished archive means resume
                        // waiting/advance, not replay the drained member.
                        *held = pause;
                        if !pause { self.advance_archive_wait_if_ready(); }
                        return Ok(());
                    }
                    if self.restart_failed{return Ok(());}
                    if (self.restart_scan.is_some()||self.resume_scan)&&!pause{return Ok(());}
                    if !pause&&self.resume_ticket.is_some()&&self.active_seek.is_none(){self.resume_ticket=None;}
                    if pause != self.paused || (!pause && self.pause_read_cut.is_some()) {
                        let now = self.pause_read_cut.unwrap_or_else(|| self.position());
                        if !pause && self.pause_read_cut.is_some() {
                            // A cancelled demux callback may have returned a
                            // partial packet or cached EIO/EOF. Re-establish
                            // the last media position before resuming output.
                            let control = Arc::clone(&self.seek_control);
                            let resume_io = control.begin_pause_read();
                            let request = self.active_seek;
                            let target = request.and_then(|r| {
                                r.at(self.file.as_ref().map_or(0.0, |f| f.duration))
                            }).unwrap_or(now);
                            if let Err(error) = self.seek_with_kind(target, request.is_some_and(|r| r.preview)) {
                                self.anchor = (Instant::now(), now);
                                self.pause_read_cut = Some(now);
                                self.paused = true;
                                if resume_io.fired() {
                                    return Ok(());
                                }
                                return Err(error);
                            }
                            self.status.clear();
                        } else if !pause && self.ended {
                            self.seek(0.0)?;
                        } else {
                            self.anchor = (Instant::now(), now);
                        }
                        if !pause {
                            self.paused_target_ready = false;
                        }
                        self.paused = pause;
                        let mut sink_failed = false;
                        if let Some(file) = self.file.as_mut() {
                            if let Some(audio) = file.audio.as_mut() {
                                sink_failed |= audio.cork(pause);
                            }
                            if let Some(audio) = file.external_audio.as_mut() {
                                sink_failed |= audio.track.cork(pause);
                            }
                        }
                        if sink_failed { let rate=self.num("speed", 1.0);self.rate_clock.reset(rate); }
                    }
                }
                "vid" | "aid" | "sid" => self.select_user(b, c)?,
                "volume" => {
                    let value = c
                        .parse::<f64>()
                        .ok()
                        .filter(|n| n.is_finite())
                        .ok_or(ffmpeg::Error::InvalidData)?;
                    self.controls.insert(
                        b.into(),
                        value
                            .clamp(0.0, if qa_bool!(self.quiet) { 5.0 } else { 200.0 })
                            .to_string(),
                    );
                }
                "speed" => {
                    let speed = c
                        .parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite())
                        .ok_or(ffmpeg::Error::InvalidData)?
                        .clamp(0.25, 4.0);
                    if (speed - self.num("speed", 1.0)).abs() < 1e-8 {
                        return Ok(());
                    }
                    let position = self.position();
                    let old_audio = !qa_bool!(self.silent) && !self.ended && self.active_seek.is_none()
                        && self.preroll.is_none()
                        && self.file.as_ref().and_then(|f| f.external_audio.as_ref().map(|a| &a.track).or(f.audio.as_ref()))
                            .is_some_and(|a| a.processor.is_some() || a.next.is_some() || a.last_write.is_some());
                    self.controls.insert(b.into(), speed.to_string());
                    if !old_audio {
                        // No audible old-rate PCM owns this interval.
                        self.anchor = (Instant::now(), position);
                        self.rate_clock.reset(speed);
                    }
                    // Otherwise the normal decoder/pump drains old-rate
                    // PCM and admits the new rate at its first audible
                    // media boundary. No seek, flush, epoch or preroll.
                }
                "sub-delay" | "sub-visibility" | "sub-scale" | "sub-ass-override" => {
                    if b=="sub-delay" && !c.parse::<f64>().is_ok_and(|v|v.is_finite()) {
                        return Err(ffmpeg::Error::InvalidData);
                    }
                    if b=="sub-scale" {
                        let value=c.parse::<f64>().ok().filter(|v|v.is_finite())
                            .ok_or(ffmpeg::Error::InvalidData)?.clamp(0.25,4.0);
                        self.controls.insert(b.into(),value.to_string());
                    } else {
                        if b=="sub-ass-override" && !matches!(c,"scale"|"force") {
                            return Err(ffmpeg::Error::InvalidData);
                        }
                        self.controls.insert(b.into(),c.into());
                    }
                    self.refresh_subtitle_projection(true);
                }
                _ => {
                    self.controls.insert(b.into(), c.into());
                }
            },
            "audio-add" | "sub-add" => {
                let kind = if a == "audio-add" { ffmpeg::media::Type::Audio } else { ffmpeg::media::Type::Subtitle };
                let select = c == "select" || (a == "sub-add" && c == "auto-select" && self.can_auto_subtitle());
                self.add_external(b, kind, select)?;
                if c == "select" {
                    self.remember_track(if a == "audio-add" { "aid" } else { "sid" });
                    if a == "sub-add" { self.controls.insert("sub-visibility".into(), "yes".into()); }
                }
            },
            "show-text" => {}
            _ => return Err(ffmpeg::Error::InvalidData),
        }
        if a=="set"&&b=="pause"&&c=="yes"{self.save_positions();}
        Ok(())
    }
    pub(crate) fn set_frame_waker(&mut self, writer: Option<std::os::unix::net::UnixStream>) {
        // Sole playback producer owns this existing readiness writer.
        self.frame_waker=writer;
    }
    pub fn use_seek_control(&mut self, seek_control: Arc<SeekControl>) {
        self.seek_control = seek_control;
    }
    pub fn has_media(&self) -> bool {
        self.file.is_some()
    }
    pub(crate) fn requires_explicit_restart(&self)->bool{self.restart_failed}
    // Keep the decoder and final presentation while a settled local still
    // sleeps. Pending seeks, preroll, previews, and visible frame delivery
    // still require pump progress.
    pub(crate) fn can_park(&self) -> bool {
        if self.resolving.is_some() { return false; }
        self.file.is_none() || ((self.paused || self.ended || self.hidden_hold)
            && self.active_seek.is_none() && self.preroll.is_none()
            && self.scrub_preview.is_none()
            && !self.seek_control.waiting(self.epoch)
            && !self.seek_control.pause_waiting()
            && (!self.visible_renderer.load(Ordering::Acquire)
                || self.frames.lock().is_ok_and(|f| !f.is_some())))
    }
    /// Only video-only sources are held while genuinely unexposed. Audio
    /// (including muted audio) keeps its existing clock; explicit pause and
    /// the seek/recovery machinery remain independent of the internal hold.
    pub(crate) fn note_visibility(&mut self){
        self.visibility_seen=true;
        // The existing Work::Visibility delivery is the producer-side cleanup
        // when either GUI try-lock was busy, including a dormant paused source.
        park_hidden_actor(&self.frames, &self.present_revision, &self.visible_renderer);
    }
    pub(crate) fn sync_visibility(&mut self){
        let hold=self.visibility_seen&&!qa_bool!(self.headless)&&!self.visible_renderer.load(Ordering::Acquire)
            &&!self.paused&&!self.ended
            &&self.file.as_ref().is_some_and(|f|f.video.is_some()&&f.audio.is_none()&&f.external_audio.is_none())
            &&self.preroll.is_none()&&self.active_seek.is_none()
            &&self.scrub_preview.is_none()&&self.restart_scan.is_none()&&!self.resume_scan
            &&self.pause_read_cut.is_none()&&!self.seek_control.waiting(self.epoch);
        if hold!=self.hidden_hold{
            let at=self.position();
            self.hidden_hold=hold;
            self.anchor=(Instant::now(),at);
        }
        // The existing event-driven visibility transition retires or
        // restores every selected subtitle projection, including paused
        // ordinary text, forced-style ASS and decoded bitmap cues.
        let visible=!self.visibility_seen||self.visible_renderer.load(Ordering::Acquire);
        if visible!=self.subtitle_projection_visible {
            self.subtitle_projection_visible=visible;
            self.refresh_subtitle_projection(true);
        }
    }
    pub(crate) fn use_subtitle_viewport(&mut self,demand:Arc<ViewportDemand>){
        self.subtitle_viewport=demand;
    }
    pub(crate) fn sync_subtitle_viewport(&mut self){
        let receipt=self.subtitle_viewport.receipt();
        if self.last_subtitle_viewport==receipt{return}
        self.last_subtitle_viewport=receipt;
        // No resize work for ordinary text, forced style or native bitmap.
        // A hidden/empty authored track consumes the new limit when it
        // next becomes visible/active, through existing projection paths.
        if self.source_current()&&self.subtitle_projection_visible
            &&self.controls.get("sub-visibility").is_none_or(|v|v!="no")
            &&self.controls.get("sub-ass-override").is_none_or(|v|v!="force")
            &&self.file.as_ref().and_then(|f|f.external_subtitle.as_ref().map(|s|&s.track).or(f.subtitle.as_ref()))
                .is_some_and(|s|s.ass_active!=0&&s.has_ass()){
            self.refresh_subtitle_projection(false);
        }
    }
    fn refresh_subtitle_projection(&mut self, force:bool) {
        let at=self.position()-self.num("sub-delay",0.0);
        let scale=self.num("sub-scale",1.0);
        let override_style=self.controls.get("sub-ass-override").is_some_and(|v|v=="force");
        let visible=self.controls.get("sub-visibility").is_none_or(|v|v!="no");
        let render_visible=self.subtitle_projection_visible;
        let receipt=self.subtitle_viewport.receipt();
        let shown=self.subtitle.as_str();
        let (text,bitmap,authored)=self.file.as_mut().map_or((subtitle_clear_delta(shown),None,false),|f|{
            let viewport=subtitle_viewport(f);
            let track=if let Some(s)=f.external_subtitle.as_mut(){Some((&mut s.track,&s.input))}
                else {f.subtitle.as_mut().map(|s|(s,&f.input))};
            track.map_or((subtitle_clear_delta(shown),None,false),|(s,input)|{
                if visible {
                    let authored=render_visible&&!override_style&&s.has_ass();
                    let (text,bitmap)=s.projected(at,viewport,receipt,scale,override_style,render_visible,force,shown,input);
                    (text,bitmap,authored)
                } else {s.clear_ass_picture();(subtitle_clear_delta(shown),None,false)}
            })
        });
        if authored&&!self.subtitle_viewport.current(receipt){return}
        if let Some(text)=text{self.subtitle=text;}
        self.publish_bitmap(bitmap);
    }
    pub fn source_epoch(&self) -> u64 {
        self.epoch
    }
    pub fn apply_seek(&mut self, request: SeekRequest) {
        if request.source != self.epoch || self.seek_control.newer_than(request) {
            return;
        }
        if request.serial != self.serial || self.restart_failed {
            self.seek_control.settle(request,Err(()));
            return;
        }
        self.checkpoint_current();
        // If a settled indexed stream supplies an exact keyframe byte
        // position, refuse an unavailable unverified cut before FFmpeg
        // changes its packet/sample cursor or the decoder timeline.
        if self.active_seek.is_none()&&self.scrub_preview.is_none(){
            let unavailable=self.file.as_ref().and_then(|f|request.at(f.duration).and_then(|target|f.indexed_cut(target)))
                .is_some_and(|(pos,_)|self.list.get(self.index).is_some_and(|entry|
                    crate::transport::unavailable_unverified_cut(&entry.row.path,pos as u64)));
            if unavailable{
                if self.seek_control.newer_than(request){return;}
                // The frontend already retired the previous presentation
                // epoch when it accepted the ticket. Rebase frame delivery
                // without touching the existing demux/decoder cursor.
                self.invalidate_presented();
                if self.resume_ticket==Some(request.ticket){self.paused=true;}
                self.status=UNVERIFIED_COLD_SEEK.into();
                self.seek_control.settle(request,Err(()));
                return;
            }
        }
        if self.resume_ticket!=Some(request.ticket){self.resume_ticket=None;self.resume_scan=false;}
        self.restart_scan=None;self.restart_failed=false;
        let previous = self.active_seek.take();
        let Some(file) = self.file.as_ref() else {
            self.seek_control.settle(request, Err(()));
            return;
        };
        let Some(target) = request.at(file.duration) else {
            self.seek_control.settle(request, Err(()));
            return;
        };
        let seekable_video = file
            .video
            .as_ref()
            .is_some_and(|video| !video.attached_picture);
        if request.preview && !seekable_video {
            self.seek_control.settle(request, Err(()));
            return;
        }
        let reuse_allowed = seekable_video
            && !request.preview
            && self.pause_read_cut.is_none()
            && file.external_audio.is_none()
            && file.external_subtitle.is_none();
        let from_preview = reuse_allowed && self.scrub_preview.as_ref().is_some_and(|p| {
            p.pts + 0.0001 < target && (file.regular_local || target - p.pts <= 8.0)
                && file.same_seek_cut(p.target, target)
        });
        let from_pending = reuse_allowed
            && file.regular_local
            && self.retargetable_demux
            && previous.is_some_and(|prior| {
                !prior.preview && prior.source == request.source && target >= self.floor
                    && file.same_seek_cut(self.floor, target)
            });
        let can_retarget_again = file.regular_local;
        if from_preview || from_pending {
            // The current decoder cannot have passed the new floor: either
            // it is parked at a real earlier preview frame, or the previous
            // forward target has not yet consumed its exact first frame.
            // Keep the same codec/DPB state but publish only in a fresh epoch.
            if from_pending {
                self.seek_forward_reused = self.seek_forward_reused.saturating_add(1);
            }
            self.scrub_preview = None;
            self.invalidate_presented();
            self.floor = target;
            self.anchor = (Instant::now(), target);
            self.begin_preroll();
            self.active_seek = Some(request);
            self.retargetable_demux = can_retarget_again;
            return;
        }
        if let Some(entry)=self.list.get(self.index){crate::transport::take_cold_range_refusal(&entry.row.path);}
        let result=self.seek_with_kind(target, request.preview);
        let cold=self.list.get(self.index).is_some_and(|entry|crate::transport::take_cold_range_refusal(&entry.row.path));
        match result {
            Ok(()) if !self.seek_control.newer_than(request) => {
                self.status.clear();
                if seekable_video {
                    self.active_seek = Some(request);
                    self.retargetable_demux = !request.preview;
                } else {
                    if self.resume_ticket.take()==Some(request.ticket){self.record_position(target);}
                    self.seek_control.settle(request, Ok((None, self.present_epoch)));
                }
            }
            Ok(()) => {}
            Err(_) if self.seek_control.newer_than(request) => {}
            Err(e) => {
                // A refused seek must not leave an old preview generation
                // active. Let the original timeline produce fresh frames.
                self.invalidate_presented();
                if self.file.as_ref().is_some_and(|f| dash_io::enabled(&f.input)||dash_io::hls_child_cut(&f.input)) {
                    // Adaptive demux may have partially moved its fragment state
                    // during a failed seek. Stop instead of publishing from
                    // the wrong timeline; the next seek/resume starts fresh.
                    self.playback_error(e);
                }
                if self.resume_ticket==Some(request.ticket){self.paused=true;self.status=if cold{UNVERIFIED_COLD_SEEK.into()}else{format!("Could not restore queued position: {e}")};}
                else{self.status = if cold{UNVERIFIED_COLD_SEEK.into()}else{format!("Cannot seek: {e}")};}
                self.seek_control.settle(request, Err(()));
            }
        }
    }
    pub fn pump(&mut self) -> Result<(), ffmpeg::Error> {
        if self.revision.load(Ordering::Acquire) != self.epoch
            || self.ended
            || self.hidden_hold
            || self.seek_control.waiting(self.epoch)
            || self.seek_control.pause_waiting()
            || self.pause_read_cut.is_some()
        {
            self.vod_read_debt.clear();
            return Ok(());
        }
        // A successful GL upload is not yet visible. The exact Qt swap
        // releases the frozen clock before the first Pulse write.
        if self.check_preroll() {
            self.vod_read_debt.clear();
            return Ok(());
        }
        if let Some(preview) = self.scrub_preview.as_ref() {
            if Instant::now() < preview.expires {
                self.vod_read_debt.clear();
                return Ok(());
            }
            let pts = preview.pts;
            self.scrub_preview = None;
            if self.file.as_ref().is_some_and(|f| f.external_audio.is_some() || f.external_subtitle.is_some()) {
                // A lost release callback may not leave an external track on
                // its pre-scrub timeline. Realign once before resuming.
                self.seek(pts)?;
            } else {
                self.anchor = (Instant::now(), pts);
                self.paused_target_ready = self.paused;
            }
        }
        let seeking = self.active_seek;
        let warming = self.preroll.is_some() || seeking.is_some();
        if warming || self.paused {self.vod_read_debt.clear();}
        if self.clock_running() {
            self.rate_clock.advance(&mut self.anchor, Instant::now());
        }
        let mut position = self.position();
        let mut overwrite_clock = if !warming
            && !self.paused
            && self.file.as_ref().is_some_and(|f|f.duration>0.0&&position>=f.duration)
        {
            // Keep the public timeline clamped. A stalled exposed renderer
            // can otherwise leave the final frame permanently less than two
            // frames late, blocking decoder drain and the next queue row.
            // Give visible consumers the usual 160 ms late-frame grace.
            let clock = self.unclamped_position();
            if self.visible_renderer.load(Ordering::Acquire) && clock - position < 0.160 {
                position
            } else {
                clock
            }
        } else { position };
        let requested_speed = self.num("speed", 1.0);
        let speed = self.rate_clock.rate;
        let pitch = self
            .controls
            .get("audio-pitch-correction")
            .is_some_and(|s| s == "yes");
        let gain = if self.controls.get("mute").is_some_and(|s| s == "yes") {
            0.0
        } else {
            self.num("volume", 100.0) as f32 / 100.0
        };
        let audio_delay = self.num("audio-delay", 0.0);
        let sub_position = position - self.num("sub-delay", 0.0);
        let sub_scale=self.num("sub-scale",1.0);
        let sub_override=self.controls.get("sub-ass-override").is_some_and(|v|v=="force");
        let sub_render_visible=self.subtitle_projection_visible;
        let Some(file) = self.file.as_mut() else {
            return Ok(());
        };
        if self.paused && !warming {
            return Ok(());
        }
        let restart_audio=(self.restart_scan.is_some()||self.resume_scan)&&file.video.as_ref().is_none_or(|v|v.attached_picture);
        let viewport = file
            .video
            .as_ref()
            .map_or((0, 0), |v| (v.decoder.width(), v.decoder.height()));
        let nonref_cut = seeking.filter(|r| !r.preview)
            .filter(|_| file.external_audio.is_none() && file.external_subtitle.is_none())
            .and_then(|_| file.video.as_ref())
            .and_then(|v| {
                let cuda = v.backend == "cuda" && self.gpu_frames != 0;
                #[cfg(test)]
                let cuda = cuda || std::env::var_os("MYVID_TEST_AVC_NONREF_CPU").is_some();
                (v.nonref_prefix_open && v.progressive_nonref_codec && cuda
                    && decoder_worker_count(&v.decoder) == 1
                    && v.time_base.is_finite() && v.time_base > 0.0)
                    .then(|| ((self.floor + file.start - 0.250) / v.time_base).floor() as i64)
            });
        let mut release_preroll = None;
        let mut seek_result = None;
        for _ in 0..if seeking.is_some() { 128 } else { 24 } {
            if self.seek_control.waiting(self.epoch) || self.seek_control.pause_waiting() {
                return Ok(());
            }
            let mut activity = false;
            if let Some(v) = file.video.as_mut() {
                #[cfg(any(test, feature = "qa"))]
                let before = Instant::now();
                let decoded = v.receive(file.start)?;
                #[cfg(any(test, feature = "qa"))]
                self.receive_time.record(before);
                if decoded {
                    self.frame_id = self.frame_id.saturating_add(1);
                    if v.next.as_ref().is_some_and(|(frame, _)| {
                        matches!(
                            frame.format(),
                            ffmpeg::format::Pixel::CUDA | ffmpeg::format::Pixel::VAAPI
                        )
                    }) {
                        self.gpu_frames = self.gpu_frames.saturating_add(1);
                    }
                    activity = true;
                }
                if warming&&!restart_audio {
                    if seeking.is_some_and(|s| s.preview)
                        && v.next.as_ref().is_some_and(|(frame, _)| frame.timestamp().or(frame.pts()).is_none())
                    {
                        // An approximate image still needs a real native timestamp.
                        v.discard_next();
                        continue;
                    }
                    if let Some((_, pts)) = v
                        .next
                        .as_ref()
                        .filter(|(_, pts)| *pts + 0.0001 >= self.floor)
                    {
                        if seeking.is_none() && *pts > position + PRESENT_PREVIEW_LEAD {
                            // A real audio intro/large video edit offset still starts normally.
                            release_preroll = Some("video-offset");
                            break;
                        }
                        if self.present_revision.load(Ordering::Acquire) == self.present_epoch
                            && self.revision.load(Ordering::Relaxed) == self.epoch
                        {
                            if let Ok(mut out) = self.frames.lock() {
                                let (frame, pts) = v.next.take().unwrap();
                                v.last_due_pts=Some(pts);
                                let candidate=PresentedFrame::from_decoder(self.present_epoch,pts,frame,v.decoder.aspect_ratio());
                                if !self.visibility_seen||self.visible_renderer.load(Ordering::Acquire){
                                    // Publish, unlock, then wake immediately, before
                                    // releasing any evicted driver-backed frame.
                                    let writer=&mut self.frame_waker;
                                    let evicted=crate::frame_publication::publish_then_wake(out,
                                        |queue|queue.submit(candidate),
                                        ||{if let Some(waker)=writer.as_mut(){crate::signal_readiness(waker);}});
                                    #[cfg(any(test, feature = "qa"))]
                                    if let Some(evicted)=evicted{self.overwritten_frames.at(evicted.pts);}
                                    #[cfg(not(any(test, feature = "qa")))]
                                    drop(evicted);
                                }else{let retired=out.park_latest(Some(candidate),self.present_epoch);drop(out);drop(retired);}
                                if let Some(preroll) = self.preroll.as_mut() {
                                    preroll.submitted = true;
                                }
                                if seeking.is_some() {
                                    v.end_nonref_prefix();
                                    // Even if a newer ticket races this submission,
                                    // the candidate frame has already left the decoder.
                                    self.retargetable_demux = false;
                                    seek_result = Some(Ok(pts));
                                }
                            }
                        }
                        // One exact candidate only, even if the renderer is slow to register.
                        break;
                    }
                    if v.drained {
                        self.retargetable_demux = false;
                        release_preroll = Some("no-video-frame");
                        if seeking.is_some() {
                            seek_result = Some(Err(()));
                        }
                        break;
                    }
                }
                if restart_audio{v.discard_next();}
                if v.next
                    .as_ref()
                    .is_some_and(|(_, pts)| *pts + 0.0001 < self.floor || *pts <= position + FRAME_LEAD)
                {
                    let (_, pts) = v.next.as_ref().unwrap();
                    let pts = *pts;
                    if pts + 0.0001 < self.floor {
                        v.discard_next();
                        self.preroll_frames = self.preroll_frames.saturating_add(1);
                        activity = true;
                    } else if qa_bool!(self.headless) {
                        v.discard_next();
                        activity = true;
                    } else if self.present_revision.load(Ordering::Acquire) == self.present_epoch
                        && self.revision.load(Ordering::Relaxed) == self.epoch
                    {
                        if let Ok(mut out) = self.frames.lock() {
                            if self.visibility_seen&&!self.visible_renderer.load(Ordering::Acquire){
                                let (frame,pts)=v.next.take().unwrap();
                                v.last_due_pts=Some(pts);
                                let retired=out.park_latest(Some(PresentedFrame::from_decoder(self.present_epoch,pts,frame,v.decoder.aspect_ratio())),self.present_epoch);
                                drop(out);drop(retired);
                                activity=true;
                            }else if position-pts>=0.160{
                                drop(out);
                                v.discard_next();
                                #[cfg(any(test, feature = "qa"))]
                                self.late_frames.at(pts);
                                activity=true;
                            }else{
                            // Keep a due frame pending while the renderer catches
                            // a short stall. After two actual frame durations,
                            // newest content replaces only the oldest queued one.
                            let late = overwrite_clock - pts > (2.0 / v.rate).clamp(0.024, 0.080);
                            if !out.full() || late {
                                let (frame, pts) = v.next.take().unwrap();
                                v.last_due_pts=Some(pts);
                                let candidate=PresentedFrame::from_decoder(
                                    self.present_epoch,pts,frame,v.decoder.aspect_ratio(),
                                );
                                // Wake after the queue is available, before
                                // a possible blocking demux or surface unref.
                                let writer=&mut self.frame_waker;
                                let evicted=crate::frame_publication::publish_then_wake(out,
                                    |queue|queue.submit(candidate),
                                    ||{if let Some(waker)=writer.as_mut(){crate::signal_readiness(waker);}});
                                #[cfg(any(test, feature = "qa"))]
                                if let Some(evicted)=evicted {
                                    self.overwritten_frames.at(evicted.pts);
                                }
                                #[cfg(not(any(test, feature = "qa")))]
                                drop(evicted);
                                activity = true;
                            }
                            }
                        }
                    }
                }
            }
            if !warming && !file.deferred_video.is_empty() {
                if let Some(v)=file.video.as_mut().filter(|v|v.next.is_none()) {
                    let (packet,bytes)=file.deferred_video.pop_front().unwrap();
                    #[cfg(any(test, feature = "qa"))]
                    let before=Instant::now();
                    let result=v.decoder.send_packet(&packet);
                    #[cfg(any(test, feature = "qa"))]
                    self.send_time.record(before);
                    match result {
                        Ok(())=>{self.video_packets=self.video_packets.saturating_add(1);file.deferred_video_bytes-=bytes;activity=true;}
                        Err(e) if decoder_empty(e)=>file.deferred_video.push_front((packet,bytes)),
                        Err(e)=>{v.corruption.recover(e)?;file.deferred_video_bytes-=bytes;activity=true;}
                    }
                } else if file.video.is_none(){
                    file.deferred_video.clear();file.deferred_video_bytes=0;activity=true;
                }
            }
            if !warming||restart_audio {
                if let Some(a) = file.audio.as_mut() {
                    activity |= a.receive(file.start, requested_speed, pitch, gain, self.floor)?;
                    if restart_audio{
                        if let Some((_,pts))=a.next.as_ref(){seek_result=Some(Ok(*pts));break;}
                        if a.drained{seek_result=Some(Err(()));break;}
                    }else if qa_bool!(self.silent) || self.rate_clock.can_admit(a.next_rate) {
                        if let Some(write) = a.write(!qa_bool!(self.silent), position-audio_delay, 0.055,
                            qa_bool!(self.audio_clock_probe.enabled))? {
                            self.audio_frames += write.played;
                            self.decoded_audio_frames += write.decoded;
                            if write.played != 0 {
                                self.rate_clock.admit(&mut self.anchor, write.start+audio_delay,
                                    write.rate, Instant::now());
                            } else if !qa_bool!(self.silent) && a.sink.is_none() {
                                let (at, _) = self.rate_clock.advance(&mut self.anchor, Instant::now());
                                self.anchor = (Instant::now(), at);
                                self.rate_clock.reset(requested_speed);
                            }
                            activity = true;
                        }
                    }
                }
                if let Some(a) = file.external_audio.as_mut() {
                    activity |= a.track.receive(0.0, requested_speed, pitch, gain, self.floor)?;
                    if restart_audio{
                        if let Some((_,pts))=a.track.next.as_ref(){seek_result=Some(Ok(*pts));break;}
                        if a.track.drained{seek_result=Some(Err(()));break;}
                    }else if qa_bool!(self.silent) || self.rate_clock.can_admit(a.track.next_rate) {
                        if let Some(write) = a.track.write(!qa_bool!(self.silent), position-audio_delay, 0.055,
                            qa_bool!(self.audio_clock_probe.enabled))? {
                            self.audio_frames += write.played;
                            self.decoded_audio_frames += write.decoded;
                            if write.played != 0 {
                                self.rate_clock.admit(&mut self.anchor, write.start+audio_delay,
                                    write.rate, Instant::now());
                            } else if !qa_bool!(self.silent) && a.track.sink.is_none() {
                                let (at, _) = self.rate_clock.advance(&mut self.anchor, Instant::now());
                                self.anchor = (Instant::now(), at);
                                self.rate_clock.reset(requested_speed);
                            }
                            activity = true;
                        }
                    }
                    if a.end {
                        a.track.finish_packets()?;
                    }
                    if !a.end && a.track.next.is_none() {
                        if a.pending.is_none() {
                            let mut packet = ffmpeg::Packet::empty();
                            let (read, interrupted) = read_pack(&mut packet, &mut a.input, &self.seek_control);
                            if interrupted {
                                self.pause_read_cut = Some(position);
                                self.network_pause_interrupts = self.network_pause_interrupts.saturating_add(1);
                                self.anchor = (Instant::now(), position);
                                return Ok(());
                            }
                            match read {
                                Ok(()) => {
                                    if packet.stream() == a.track.stream {
                                        a.pending = Some(packet);
                                    }
                                    activity = true;
                                }
                                Err(ffmpeg::Error::Eof) => {
                                    a.end = true;
                                }
                                Err(e) if decoder_empty(e) => {}
                                Err(e) => return Err(e),
                            }
                        }
                        if let Some(packet) = a.pending.take() {
                            match a.track.decoder.send_packet(&packet) {
                                Ok(()) => activity = true,
                                Err(e) if decoder_empty(e) => a.pending = Some(packet),
                                Err(e) => return Err(e),
                            }
                        }
                    }
                }
                // Earlier interleaved packets were parked without decoding
                // or contacting Pulse. Their original order precedes the next
                // packet from the demuxer.
                if let Some((packet, bytes)) = file.deferred_audio.pop_front() {
                    if let Some(audio) = file.audio.as_mut().filter(|a| a.stream == packet.stream())
                    {
                        if audio.next.is_some() {
                            file.deferred_audio.push_front((packet, bytes));
                        } else {
                            match audio.decoder.send_packet(&packet) {
                                Ok(()) => {
                                    file.deferred_audio_bytes -= bytes;
                                    activity = true;
                                }
                                Err(e) if decoder_empty(e) => {
                                    file.deferred_audio.push_front((packet, bytes))
                                }
                                Err(e) => return Err(e),
                            }
                        }
                    } else {
                        file.deferred_audio_bytes -= bytes;
                        activity = true;
                    }
                    // A future audio packet must not prevent demuxing due
                    // video packets. Retain FIFO order and enforce its cap
                    // when admitting a later audio packet below.
                }
            }
            if let Some(s) = file.external_subtitle.as_mut() {
                if !s.end
                    && s.track
                        .cues
                        .back()
                        .is_none_or(|cue| cue.at < sub_position + 5.0)
                {
                    let mut packet = ffmpeg::Packet::empty();
                    let (read, interrupted) = read_pack(&mut packet, &mut s.input, &self.seek_control);
                    if interrupted {
                        self.pause_read_cut = Some(position);
                        self.network_pause_interrupts = self.network_pause_interrupts.saturating_add(1);
                        self.anchor = (Instant::now(), position);
                        return Ok(());
                    }
                    let mut subtitle_failure = None;
                    match read {
                        Ok(()) => {
                            if packet.stream() == s.track.stream {
                                match s.track.feed(&packet, 0.0, viewport) {
                                    Ok(dropped) => self.discarded_caption_packets =
                                        self.discarded_caption_packets.saturating_add(u64::from(dropped)),
                                    Err(e) => {
                                        self.discarded_caption_packets =
                                            self.discarded_caption_packets.saturating_add(1);
                                        subtitle_failure = Some(e);
                                    }
                                }
                            }
                            activity = true;
                        }
                        Err(ffmpeg::Error::Eof) => s.end = true,
                        Err(e) if decoder_empty(e) => {}
                        Err(e) => {
                            if self.seek_control.waiting(self.epoch)
                                || self.revision.load(Ordering::Acquire) != self.epoch
                            {
                                return Ok(());
                            }
                            subtitle_failure = Some(e);
                        }
                    }
                    if let Some(error) = subtitle_failure {
                        file.external_subtitle = None;
                        // Keep the listed track retryable, but do not restore
                        // this failed selection when revisiting the playlist row.
                        if let Some(id) = self.controls.get("sid").and_then(|id| id.parse::<usize>().ok()) {
                            self.list[self.index].forget_failed_external_subtitle(id);
                        }
                        self.controls.insert("sid".into(), "no".into());
                        self.subtitle_warning = format!("Subtitles unavailable: {error}");
                    }
                }
            }
            // Do not read ahead into a blocking origin while both tracks
            // already have work to drain. The compressed FIFO is to escape
            // interleave head-of-line blocking, not a second read-ahead cache.
            let video_ready=file.video.as_ref().is_none_or(|v|v.drained||v.next.is_some()||!file.deferred_video.is_empty());
            let audio_ready=file.audio.as_ref().is_none_or(|a|a.drained||a.next.is_some()||!file.deferred_audio.is_empty()
                ||a.last_write.is_some_and(|(_,end)|end>=position-audio_delay+0.025*speed));
            if file.pending.is_none() && !file.eof && (warming||!video_ready||!audio_ready) {
                let mut packet = ffmpeg::Packet::empty();
                let before=Instant::now();
                let (read, interrupted) = read_pack(&mut packet, &mut file.input, &self.seek_control);
                // TEST ONLY: impose a deterministic minimum call duration on
                // successful actual remote VOD demux reads. This is a clock-
                // accounting stimulus, not a replacement transport or decoder.
                #[cfg(test)]
                if std::env::var_os("MYVID_TEST_SHORT_VOD_READ_CHILD").is_some()
                    && std::env::var_os("MYVID_TEST_SHORT_VOD_READ_ARMED").is_some()
                    && read.is_ok() && !interrupted && !warming && !self.paused
                    && !file.regular_local && file.duration > 0.0
                    && file.video.as_ref().is_some_and(|v|!v.attached_picture && v.last_due_pts.is_some())
                    && file.audio.is_none() && file.external_audio.is_none()
                {
                    std::thread::sleep(Duration::from_millis(40).saturating_sub(before.elapsed()));
                    let elapsed=before.elapsed();
                    let now=Instant::now();
                    let at_read=self.rate_clock.sample(self.anchor.1,before.saturating_duration_since(self.anchor.0).as_secs_f64()).0;
                    let after=self.rate_clock.sample(self.anchor.1,now.saturating_duration_since(self.anchor.0).as_secs_f64()).0;
                    let video=file.video.as_ref().unwrap();
                    let horizon=video.last_due_pts.unwrap()+1.0/video.rate;
                    let lost=(after-at_read.max(horizon).min(after))/speed;
                    eprintln!("SHORT_VOD_READ ms={:.3} at={at_read:.6} after={after:.6} horizon={horizon:.6} lost_ms={:.3} packet_pts={:?}",
                        elapsed.as_secs_f64()*1000.0,lost*1000.0,packet.pts());
                }
                #[cfg(any(test, feature = "qa"))]
                self.read_time.record(before);
                if !interrupted && !warming && !self.paused && !file.regular_local && file.duration>0.0 {
                    // A VOD transport cannot deliver frames while blocked. Let
                    // accepted A/V finish, then exclude accumulated uncovered
                    // read time. A single isolated sub-threshold gap is not a
                    // rebuffer; recovery discards old unserved time.
                    let video_end=file.video.as_ref().filter(|v|!v.attached_picture)
                        .and_then(|v|v.last_due_pts.map(|p|p+1.0/v.rate));
                    let audio_end=file.external_audio.as_ref().map(|a|&a.track).or(file.audio.as_ref())
                        .and_then(|a|a.last_write.map(|(_,p)|p+audio_delay));
                    if let Some(horizon)=video_end.into_iter().chain(audio_end).reduce(f64::max) {
                        let now=Instant::now();
                        if let Some((resume,lost_wall))=self.vod_read_debt.account(
                            self.anchor,&self.rate_clock,before,now,horizon) {
                            self.anchor=(now,resume);position=resume;overwrite_clock=resume;
                            self.rebuffer_events=self.rebuffer_events.saturating_add(1);
                            self.rebuffer_wall_ms+=lost_wall*1000.0;
                        }
                    }else{self.vod_read_debt.clear();}
                }else if self.vod_read_debt.anchor.is_some(){self.vod_read_debt.clear();}
                if interrupted {
                    self.pause_read_cut = Some(position);
                    self.network_pause_interrupts = self.network_pause_interrupts.saturating_add(1);
                    self.anchor = (Instant::now(), position);
                    return Ok(());
                }
                match read {
                    Ok(()) => {
                        file.observe_packet(&packet);
                        file.pending = Some(packet);
                        activity = true;
                    }
                    Err(ffmpeg::Error::Eof) => {
                        file.eof = true;
                    }
                    Err(e) if decoder_empty(e) => {}
                    Err(e) => return Err(e),
                }
            }
            if file.eof {
                if file.deferred_video.is_empty() {
                    if let Some(v) = file.video.as_mut() { v.finish_packets()?; }
                }
                if (!warming||restart_audio) && file.deferred_audio.is_empty() {
                    if let Some(a) = file.audio.as_mut() {
                        a.finish_packets()?;
                    }
                }
            }
            if let Some(packet) = file.pending.take() {
                let stream = packet.stream();
                if warming&&!restart_audio {
                    if let Some(audio) = file.audio.as_ref().filter(|a| a.stream == stream) {
                        let packet_bytes = packet_retained_bytes(&packet);
                        if seeking.is_some() {
                            // No wall pacing or PCM processing before the requested PTS.
                            let end = packet
                                .pts()
                                .or(packet.dts())
                                .filter(|_| packet.duration() > 0)
                                .map(|start| {
                                    start.saturating_add(packet.duration()) as f64 * audio.time_base
                                        - file.start
                                });
                            if end.is_some_and(|end| end <= self.floor) {
                                continue;
                            }
                            // Keep at most the nearest bounded audio packets if an unusually
                            // sparse video or missing audio timestamps precedes the target.
                            if packet_bytes > PREROLL_PACKET_BYTES {
                                continue;
                            }
                            while file.deferred_audio.len() >= PREROLL_PACKET_COUNT
                                || file.deferred_audio_bytes.saturating_add(packet_bytes)
                                    > PREROLL_PACKET_BYTES
                            {
                                let Some((_, bytes)) = file.deferred_audio.pop_front() else {
                                    break;
                                };
                                file.deferred_audio_bytes -= bytes;
                            }
                        } else if file.deferred_audio.len() >= PREROLL_PACKET_COUNT
                            || file.deferred_audio_bytes.saturating_add(packet_bytes)
                                > PREROLL_PACKET_BYTES
                        {
                            file.pending = Some(packet);
                            release_preroll = Some("audio-buffer-limit");
                            break;
                        }
                        file.deferred_audio_bytes += packet_bytes;
                        file.deferred_audio.push_back((packet, packet_bytes));
                        continue;
                    }
                }
                let is_video=file.video.as_ref().is_some_and(|v|v.stream==stream);
                let queue_video=!warming&&file.audio.is_some()&&is_video;
                let queue_audio=!warming&&file.video.is_some()&&file.audio.as_ref().is_some_and(|a|a.stream==stream);
                let blocked = if let Some(v) = file.video.as_mut().filter(|v| v.stream == stream) {
                    if v.next.is_some() || !file.deferred_video.is_empty() {
                        true
                    } else {
                        let nonref = v.prepare_nonref(&packet, nonref_cut);
                        #[cfg(any(test, feature = "qa"))]
                        let before = Instant::now();
                        let result = v.decoder.send_packet(&packet);
                        #[cfg(any(test, feature = "qa"))]
                        self.send_time.record(before);
                        match result {
                            Ok(()) => {
                                self.video_packets = self.video_packets.saturating_add(1);
                                if nonref {
                                    self.seek_nonref_prefix_packets =
                                        self.seek_nonref_prefix_packets.saturating_add(1);
                                }
                                false
                            }
                            Err(e) if decoder_empty(e) => true,
                            Err(e) => {
                                // An isolated malformed packet is not a decoder
                                // reset. Preserve interframe state and move to
                                // the next packet; sustained/fatal errors stop.
                                v.corruption.recover(e)?;
                                false
                            }
                        }
                    }
                } else if let Some(a) = file.audio.as_mut().filter(|a| a.stream == stream) {
                    if a.next.is_some() || !file.deferred_audio.is_empty() {
                        true
                    } else {
                        match a.decoder.send_packet(&packet) {
                            Ok(()) => false,
                            Err(e) if decoder_empty(e) => true,
                            Err(e) => return Err(e),
                        }
                    }
                } else {
                    if let Some(s) = file.subtitle.as_mut().filter(|s| s.stream == stream) {
                        match s.feed(&packet, file.start, viewport) {
                            Ok(dropped) => self.discarded_caption_packets =
                                self.discarded_caption_packets.saturating_add(u64::from(dropped)),
                            Err(error) => {
                                self.discarded_caption_packets =
                                    self.discarded_caption_packets.saturating_add(1);
                                file.subtitle = None;
                                self.controls.insert("sid".into(), "no".into());
                                self.subtitle_warning = format!("Subtitles unavailable: {error}");
                            }
                        }
                    }
                    false
                };
                if blocked {
                    if queue_video {
                        let bytes=packet_retained_bytes(&packet);
                        if file.deferred_video.len()<HLS_VIDEO_PACKET_COUNT
                            && bytes<=HLS_VIDEO_PACKET_BYTES.saturating_sub(file.deferred_video_bytes) {
                            file.deferred_video_bytes+=bytes;
                            file.deferred_video.push_back((packet,bytes));
                            file.deferred_video_peak_bytes=file.deferred_video_peak_bytes.max(file.deferred_video_bytes);
                            file.deferred_video_peak_packets=file.deferred_video_peak_packets.max(file.deferred_video.len());
                            activity=true;
                        }else{file.pending=Some(packet);}
                    }else if queue_audio {
                        let bytes=packet_retained_bytes(&packet);
                        if file.deferred_audio.len()<PREROLL_PACKET_COUNT
                            && bytes<=PREROLL_PACKET_BYTES.saturating_sub(file.deferred_audio_bytes) {
                            file.deferred_audio_bytes+=bytes;file.deferred_audio.push_back((packet,bytes));activity=true;
                        }else{file.pending=Some(packet);}
                    }else{file.pending=Some(packet);}
                } else {
                    activity = true;
                }
            }
            if !activity {
                break;
            }
        }
        let audio = file.external_audio.as_ref().map(|a| &a.track).or(file.audio.as_ref());
        if !warming && !self.paused && audio.is_some_and(|a| a.drained && a.next.is_none())
            && self.rate_clock.can_admit(requested_speed)
        {
            // Audio ended before a video tail, or the requested rate
            // changed after the last frame was decoded.
            let end=audio.and_then(|a|a.last_write.map(|(_,end)|end+audio_delay)).unwrap_or(position);
            self.rate_clock.admit(&mut self.anchor,end,requested_speed,Instant::now());
        }
        // A single-rate Pulse latency estimate is valid only when no mixed
        // rate boundary is queued. Diagnostics stay passive.
        #[cfg(any(test, feature = "qa"))]
        if self.rate_clock.cuts.is_empty() && (self.rate_clock.rate-requested_speed).abs()<1e-8 {
            self.audio_clock_probe.observe(audio,self.anchor,self.rate_clock.rate,audio_delay);
        }
        if let Some(track)=file.external_subtitle.as_mut().map(|s|&mut s.track).or(file.subtitle.as_mut()){
            if !self.paused {track.prune(position,sub_position);}
        }
        let authored_viewport=subtitle_viewport(file);
        let receipt=self.subtitle_viewport.receipt();
        let authored=sub_render_visible&&!sub_override
            &&self.controls.get("sub-visibility").is_none_or(|v|v!="no")
            &&file.external_subtitle.as_ref().map(|s|&s.track).or(file.subtitle.as_ref()).is_some_and(Subtitle::has_ass);
        let shown=self.subtitle.as_str();
        let (text, bitmap) = if self
            .controls
            .get("sub-visibility")
            .is_some_and(|v| v == "no")
        {
            (subtitle_clear_delta(shown), None)
        } else if let Some(s) = file.external_subtitle.as_mut() {
            s.track.projected(sub_position,authored_viewport,receipt,sub_scale,sub_override,sub_render_visible,false,shown,&s.input)
        } else if let Some(s) = file.subtitle.as_mut() {
            s.projected(sub_position,authored_viewport,receipt,sub_scale,sub_override,sub_render_visible,false,shown,&file.input)
        } else {
            (subtitle_clear_delta(shown), None)
        };
        if !authored||self.subtitle_viewport.current(receipt){
            if let Some(text)=text{self.subtitle=text;}
            publish_subtitle_bitmap(&self.bitmaps,&mut self.shown_bitmap,&mut self.shown_viewport,&self.subtitle_viewport,bitmap);
        }
        if file.eof
            && file.pending.is_none()
            && file.deferred_video.is_empty()
            && file
                .video
                .as_ref()
                .is_none_or(|v| v.drained && v.next.is_none())
            && file
                .audio
                .as_ref()
                .is_none_or(|a| a.drained && a.next.is_none())
            && file
                .external_audio
                .as_ref()
                .is_none_or(|a| a.end && a.track.drained && a.track.next.is_none())
        {
            if self.restart_scan.is_some()||self.resume_scan{if seek_result.is_none(){seek_result=Some(Err(()));}}
            else if file.duration == 0.0 || position + 0.03 >= file.duration {
                // A known duration is the canonical final media clock.
                // The 30ms drain tolerance must not leave an ended timeline
                // permanently short of its endpoint (particularly when
                // hidden presentation no longer delays the final due frame).
                let eof_position=if file.duration>0.0{file.duration}else{position};
                // The file borrow ends before touching the bookmark store.
                self.list[self.index].resume_at=0.0;self.bookmarks.record(self.list[self.index].bookmark,0.0);self.bookmarks.flush();
                let waiting = self.awaiting_group_members();
                if self.index + 1 < self.list.len() && !waiting {
                    self.load_index_fresh(self.index + 1,true);
                } else {
                    self.anchor = (Instant::now(), eof_position);
                    self.ended = true;
                    self.paused = true;
                    if waiting {
                        self.archive_wait = Some(false);
                        self.status = "Waiting for the next archive member...".into();
                    }
                }
            }
        }
        if let (Some(request), Some(result)) = (seeking, seek_result) {
            if !self.seek_control.newer_than(request) {
                self.active_seek = None;
                let restarted=self.restart_scan.take()==Some(request.ticket);
                let resumed=self.resume_ticket==Some(request.ticket);
                self.resume_scan=false;
                match result {
                    Ok(pts) => {
                        self.floor = self.floor.max(pts);
                        self.anchor = (Instant::now(), pts);
                        self.paused_target_ready = self.paused;
                        if !request.preview {self.record_position(pts);if self.paused{self.bookmarks.flush();}}
                        if resumed{self.resume_ticket=None;self.status.clear();}
                        if restarted{self.status.clear();self.restart_failed=false;}
                        if request.preview {
                            self.scrub_preview = Some(ScrubPreview {
                                target: request.at(self.file.as_ref().map_or(0.0, |f| f.duration)).unwrap_or(pts),
                                pts,
                                expires: Instant::now() + SCRUB_HOLD_MAX,
                            });
                        }
                        self.seek_control
                            .settle(request, Ok((Some(pts), self.present_epoch)));
                    }
                    Err(()) => {
                        self.anchor.0 = Instant::now();
                        self.status=if restarted{self.restart_failed=true;"Restart failed: the new stream ended before the target".into()}else if resumed{self.paused=true;"Could not restore queued position: no decodable frame".into()}else{"The target contains no decodable video frame".into()};
                        self.seek_control.settle(request, Err(()));
                    }
                }
            }
        }
        if let Some(reason) = release_preroll {
            self.release_preroll(reason);
        }
        Ok(())
    }
    // Frame/cue publication and terminal invalidation share one wake
    // observation without moving a frame or granting a new renderer epoch.
    pub(crate) fn display_wakeup_enabled(&self)->bool{
        !self.visibility_seen||self.visible_renderer.load(Ordering::Acquire)
    }
    pub(crate) fn display_activity(&self) -> (u64, u64, u64) {
        (
            // A retagged same Arc may have been rejected by the renderer
            // before it became current. Wake even without a new pixel id.
            self.shown_viewport,
            self.shown_bitmap,
            self.present_revision.load(Ordering::Acquire),
        )
    }
    fn publish_bitmap(&mut self, bitmap: Option<Arc<BitmapCue>>) {
        publish_subtitle_bitmap(&self.bitmaps,&mut self.shown_bitmap,&mut self.shown_viewport,&self.subtitle_viewport,bitmap);
    }
    fn begin_preroll(&mut self) {
        self.preroll_result = "bypassed";
        self.preroll_wait_ms = 0.0;
        if !qa_bool!(self.headless)
            && self.visible_renderer.load(Ordering::Acquire)
            && self.file.as_ref().is_some_and(|file| {
                file.video
                    .as_ref()
                    .is_some_and(|video| !video.attached_picture)
            })
        {
            self.preroll = Some(PresentationPreroll {
                epoch: self.present_epoch,
                since: Instant::now(),
                submitted: false,
            });
            self.preroll_result = "pending";
        }
    }
    fn release_preroll(&mut self, result: &'static str) {
        if let Some(preroll) = self.preroll.take() {
            self.preroll_wait_ms = preroll.since.elapsed().as_secs_f64() * 1000.0;
            self.preroll_result = result;
            self.anchor.0 = Instant::now();
        }
    }
    /// True only while one exact candidate is awaiting a real swap.
    fn check_preroll(&mut self) -> bool {
        let Some(preroll) = self.preroll.as_ref() else {
            return false;
        };
        let outcome = if self.present_revision.load(Ordering::Acquire) != preroll.epoch {
            Some("superseded")
        } else if preroll.submitted
            && self.presented_revision.load(Ordering::Acquire) == preroll.epoch
        {
            Some("presented")
        } else if !self.visible_renderer.load(Ordering::Acquire) {
            Some("not-visible")
        } else if preroll.since.elapsed() >= PRESENT_PREROLL_MAX {
            Some("timeout")
        } else {
            None
        };
        if let Some(outcome) = outcome {
            self.release_preroll(outcome);
            false
        } else {
            preroll.submitted
        }
    }

    fn invalidate_presented(&mut self) {
        self.vod_read_debt.clear();
        self.preroll = None;
        self.present_epoch = self
            .present_revision
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        if let Ok(mut frames) = self.frames.lock() {
            let retired=frames.clear();
            drop(frames);
            drop(retired);
        }
    }
    // Demux, decode or publishing a snapshot can cross a frame deadline
    // after pump sampled the clock. Give that frame one immediate turn.
    // A frame already due at entry (e.g. a full queue) must never spin.
    fn frame_became_due(&self, pumped_at: Instant, now: Instant) -> bool {
        if !self.clock_running() || !self.display_wakeup_enabled() {
            return false;
        }
        let Some(file) = self.file.as_ref() else { return false };
        let Some((_, pts)) = file.video.as_ref().and_then(|v| v.next.as_ref()) else {
            return false;
        };
        if file.duration > 0.0 && *pts > file.duration + FRAME_LEAD {
            return false;
        }
        let due = self.rate_clock.wall_between(self.anchor.1, pts - FRAME_LEAD);
        due > pumped_at.saturating_duration_since(self.anchor.0).as_secs_f64()
            && due <= now.saturating_duration_since(self.anchor.0).as_secs_f64()
    }
    pub fn pump_interval(&self, pumped_at: Instant) -> u64 {
        if self.active_seek.is_some() {
            return 1;
        }
        if self.scrub_preview.is_some() {
            return 20;
        }
        if self.file.is_some() && (!self.paused || self.preroll.is_some()) {
            if self.frame_became_due(pumped_at, Instant::now()) {
                return 0;
            }
            5
        } else {
            20
        }
    }
    pub fn playback_error(&mut self, e: ffmpeg::Error) {
        if self.revision.load(Ordering::Acquire) != self.epoch
            || self.seek_control.waiting(self.epoch)
        {
            return;
        }
        let position = self.position();
        let pending_seek=self.active_seek.is_some();
        self.release_preroll("failed");
        if self.restart_scan.take().is_some(){self.restart_failed=true;}
        self.resume_scan=false;
        if let Some(request) = self.active_seek.take() {
            self.invalidate_presented();
            self.seek_control.settle(request, Err(()));
        }
        self.retargetable_demux = false;
        self.scrub_preview = None;
        self.paused_target_ready = false;
        let mut hls_cut=false;
        if let Some(file) = self.file.as_mut() {
            if let Some(v) = file.video.as_mut() { v.end_nonref_prefix(); }
            hls_cut=dash_io::take_hls_child_cut(&file.input);
            if dash_io::enabled(&file.input) || hls_cut {
                // A child error may be swallowed by the demuxer after
                // incrementing its segment index. Do not resume that parser
                // state until an explicit seek has realigned the timeline.
                self.pause_read_cut = Some(position);
            }
            if let Some(a) = file.audio.as_mut() {
                a.cork(true);
            }
            if let Some(a) = file.external_audio.as_mut() {
                a.track.cork(true);
            }
        }
        let cold=self.list.get(self.index).is_some_and(|entry|crate::transport::take_cold_range_refusal(&entry.row.path));
        self.status = if self.list.get(self.index).is_some_and(|entry|admitted_child_refused(&entry.row.path,e)){
            ADAPTIVE_CHILD_REFUSED.into()
        }else if hls_cut{
            if e==(ffmpeg::Error::Other{errno:ffmpeg::error::ETIMEDOUT}) {
                "Stream interrupted (response timed out)".into()
            } else if e==ffmpeg::Error::InvalidData {
                "Stream interrupted (response changed)".into()
            } else { "Stream interrupted (incomplete response)".into() }
        }else if cold&&pending_seek{UNVERIFIED_COLD_SEEK.into()}else{format!("Playback failed: {e}")};
        self.anchor = (Instant::now(), position);
        self.paused = true;
    }
    pub fn subtitle_path(&self) -> &str {
        if self.file.is_some() {
            self.list
                .get(self.index)
                .map(|e| e.row.path.as_ref())
                .unwrap_or_default()
        } else {
            ""
        }
    }
    // A reclaimed row has no demuxer yet, but still has a real route
    // and saved position for the explicit restart action/telemetry.
    pub(crate) fn cache_report_path(&self)->&str {
        if self.restart_failed {self.current_entry_path().unwrap_or_default()}else{self.subtitle_path()}
    }
    pub(crate) fn cache_seek_generation(&self)->u64{self.seek_count}
    pub(crate) fn cache_probe(&self)->Option<Observation>{
        self.file.as_ref()?.cache_probe(self.position())
    }
    pub(crate) fn cache_projection(&self,probe:Option<Observation>,cursor:Option<Bytes>,media:Option<Bytes>,length:Option<u64>)->Projection{
        self.file.as_ref().map_or_else(Projection::default,|file|file.cache_projection(self.position(),probe,cursor,media,length))
    }

    pub(crate) fn write_properties(&self, p: &mut impl PropertySink) {
        #[cfg(test)]
        if std::env::var_os("MYVID_TEST_ADAPTIVE_RESTART_ROW").is_some(){
            if let Some(entry)=self.list.get(self.index){
                p.put("test-active-row-id",entry.row_id.0);
                if let Some((row,selection))=entry.group{
                    p.put("test-active-group-row",row.0);
                    p.put("test-active-group-selection",selection);
                }
            }
        }
        for (key, val) in &self.controls { p.put(key, val); }
        let active = self.file.is_some();
        for (k, v) in [
            ("pause", if self.paused { "yes" } else { "no" }),
            ("idle-active", if active { "no" } else { "yes" }),
            ("sub-text", self.subtitle.as_str()),
            ("sub-bitmap-active", if self.shown_bitmap != 0 {"yes"} else {"no"}),
        ] {
            p.put(k, v);
        }
        p.put("playlist-count", self.list.len());
        if active || self.resolving.is_some() || self.restart_failed { p.put("playlist-pos", self.index); }
        else { p.put("playlist-pos", "-1"); }
        p.put("present-preroll", self.preroll_result);
        p.put("present-preroll-wait-ms", self.preroll_wait_ms);
        p.put("time-pos", self.position());
        if self.restart_scan.is_some(){p.put("restart-state", "scanning");}
        else if self.restart_failed{p.put("restart-state", "failed");}
        if self.discarded_caption_packets != 0 {
            p.put("discarded-caption-packets", self.discarded_caption_packets);
        }
        p.put("decoded-video-frames", self.frame_id);
        p.put("video-preroll-frames", self.preroll_frames);
        p.put("video-packets", self.video_packets);
        if let Some(v) = self.file.as_ref().and_then(|f| f.video.as_ref()) {
            p.put("corrupt-video-errors", v.corruption.discarded);
        }
        p.put("seek-count", self.seek_count);
        if qa_bool!(self.buffer_diagnostics) {
            p.put("video-hidden-hold", if self.hidden_hold{"yes"}else{"no"});
            p.put("seek-forward-reused", self.seek_forward_reused);
            p.put("seek-nonref-prefix-packets", self.seek_nonref_prefix_packets);
        }
        p.put("network-pause-interrupts", self.network_pause_interrupts);
        p.put("rebuffer-events", self.rebuffer_events);
        p.put("rebuffer-wall-ms", self.rebuffer_wall_ms);
        #[cfg(any(test, feature = "qa"))]
        {
        let probe = &self.audio_clock_probe;
        if probe.enabled {
            p.put("effective-speed", self.rate_clock.sample(self.anchor.1,
                if self.clock_running(){self.anchor.0.elapsed().as_secs_f64()}else{0.0}).1);
            p.put("audio-rate-boundaries", self.rate_clock.cuts.len());
            if let Some(a)=self.file.as_ref().and_then(|f|f.external_audio.as_ref().map(|a|&a.track).or(f.audio.as_ref())){
                p.put("audio-sink-creations",a.sink_creations);
                if let Some((rate,sample,media))=a.diagnostic_rate_boundary {
                    p.put("audio-rate-boundary-speed",rate);
                    p.put("audio-rate-boundary-sample",sample);
                    p.put("audio-rate-boundary-media",media);
                }
                if let Some(index)=a.sink.as_ref().and_then(|sink|sink.underflow_index()){
                    p.put("audio-underflow-index",index);
                }
                if let Some(time)=a.sink.as_ref().and_then(|sink|sink.playback_time_us()){
                    p.put("audio-device-played-samples", (u128::from(time)*48_000/1_000_000).min(u128::from(u64::MAX)));
                }
            }
            p.put("audio-clock-samples", probe.samples);
            if probe.samples > 0 {
                for (key, value) in [
                    ("audio-clock-min-drift-ms", probe.min_ms),
                    ("audio-clock-max-drift-ms", probe.max_ms),
                    ("audio-clock-first-drift-ms", probe.first_ms),
                    ("audio-clock-last-drift-ms", probe.last_ms),
                    ("audio-clock-last-latency-ms", probe.latency_ms),
                ] {
                    p.put(key, value);
                }
            }
        }
        }
        p.put("played-audio-frames", self.audio_frames);
        #[cfg(any(test, feature = "qa"))]
        {
        p.put("dropped-video-frames", self.late_frames
                .count
                .saturating_add(self.overwritten_frames.count)
                );
        for (count, first, last, loss) in [
            ("late-video-frames", "first-late-video-pts", "last-late-video-pts", &self.late_frames),
            ("fifo-overwrite-video-frames", "first-fifo-overwrite-video-pts", "last-fifo-overwrite-video-pts", &self.overwritten_frames),
        ] {
            p.put(count, loss.count);
            if let Some(pts) = loss.first { p.put(first, pts); }
            if let Some(pts) = loss.last { p.put(last, pts); }
        }
        for (total, max, work) in [
            ("video-send-total-us", "video-send-max-us", &self.send_time),
            ("video-receive-total-us", "video-receive-max-us", &self.receive_time),
            ("video-read-total-us", "video-read-max-us", &self.read_time),
        ] {
            p.put(total, work.total_us);
            p.put(max, work.max_us);
        }
        }
        if let Ok(frames) = self.frames.lock() {
            p.put("dequeued-video-frames", frames.dequeued);
            if qa_bool!(self.buffer_diagnostics) {
                p.put("video-present-queued", frames.len());
                p.put("video-present-queue-limit", if self.visibility_seen&&!self.visible_renderer.load(Ordering::Acquire){1}else{frames.limit()});
            }
            p.put("invalidated-video-frames", frames.invalidated);
        }
        p.put("gpu-decoded-video-frames", self.gpu_frames);
        p.put("playback-eof", if self.ended && self.archive_wait.is_none() && !self.awaiting_group_members() { "yes" } else { "no" });
        p.put("decoded-audio-frames", self.decoded_audio_frames);
        p.put("path", self.subtitle_path());
        if self.file.is_some()
            && self.source_current()
            && self
                .list
                .get(self.index)
                .is_some_and(|item| item.row.provisional)
        {
            p.put("archive-crc-pending", "yes");
        }
        if let Some(f) = self.file.as_ref() {
            p.put("duration", f.duration);
            p.put("media-title", &f.title);
            p.put("media-title-is-metadata",if f.title_is_metadata{"yes"}else{"no"});
            if let Some(v)=f.video.as_ref(){
                p.put("video-fps", v.rate);
                if v.snap_cfr && v.snap_last_pts.is_some() {
                    p.put("video-frame-snap-fps", v.rate);
                    p.put("video-frame-timebase", v.time_base);
                }
            }
            p.put("track-list/count", f.tracks.len());
            if qa_bool!(self.buffer_diagnostics) {
                p.put("video-compressed-queued-bytes", f.deferred_video_bytes);
                p.put("audio-compressed-queued-bytes", f.deferred_audio_bytes);
                p.put("video-compressed-queued-count", f.deferred_video.len());
            }
            if f.hls_interleave {
                p.put("hls-video-queue-peak-bytes", f.deferred_video_peak_bytes);
                p.put("hls-video-queue-peak-packets", f.deferred_video_peak_packets);
                p.put("hls-video-queue-bytes", f.deferred_video_bytes);
            }
            let a = f
                .audio
                .as_ref()
                .or_else(|| f.external_audio.as_ref().map(|a| &a.track));
            if qa_bool!(self.buffer_diagnostics) {
                let pcm_capacity = a.map_or(0, |a| {
                    let resample = match a.processor.as_ref() {
                        Some(AudioProcessor::Resample(pcm)) => pcm.buffer_capacity(),
                        _ => 0,
                    };
                    a.adjusted.capacity().saturating_add(resample)
                });
                for (k, v) in [
                    ("audio-output-rust-capacity-bytes", pcm_capacity),
                    ("audio-preroll-retained-bytes", f.deferred_audio_bytes),
                    ("audio-preroll-packets", f.deferred_audio.len()),
                    ("video-decode-parked", usize::from(f.video.as_ref().is_some_and(|v| v.next.is_some()))),
                ] {
                    p.put(k, v);
                }
            }
            if let Some(a) = a {
                p.put("audio-codec", a.decoder.id().name());
            }
            if let Some(v) = f.video.as_ref() {
                if qa_bool!(self.buffer_diagnostics) {
                    p.put("video-decoder-workers", decoder_worker_count(&v.decoder));
                }
                let width = v.decoder.width();
                let height = v.decoder.height();
                let sar = f64::from(v.decoder.aspect_ratio());
                let aspect = if height > 0 {
                    f64::from(width) / f64::from(height)
                        * if sar.is_finite() && sar > 0.0 {
                            sar
                        } else {
                            1.0
                        }
                } else {
                    0.0
                };
                p.put("video-out-params/w", width);
                p.put("video-params/w", width);
                p.put("video-out-params/h", height);
                p.put("video-out-params/aspect", aspect);
                p.put("hwdec-current", v.backend);
            }
        }
    }
    pub(crate) fn snapshot_metadata(&self, status: &str, source: &str, snapshot: &mut Snapshot) -> bool {
        let changed = snapshot.serial != self.serial || snapshot.revision != self.epoch;
        snapshot.serial = self.serial;
        snapshot.revision = self.epoch;
        #[cfg(any(test, feature = "qa"))]
        {
        snapshot.video_memory = self.file.as_ref().and_then(|file| file.video.as_ref().map(|v| (file,v)))
            .map_or_else(|| crate::video_memory::CoreMemory {
                actor_snapshot_known: 1, ..Default::default()
            }, |(file,v)| {
                let mut m = crate::video_memory::CoreMemory::decoder(&v.decoder,v.frame_memory);
                m.actor_next_count = u64::from(v.next.is_some());
                m.actor_compressed_count = file.deferred_video.len() as u64;
                m.actor_compressed_bytes = file.deferred_video_bytes as u64;
                m
            });
        }
        replace_text(&mut snapshot.source, source, changed);
        replace_text(&mut snapshot.status, if !status.is_empty() {
            status
        } else if !self.status.is_empty() {
            &self.status
        } else if self.bookmarks.failed() {
            "Could not save playback position"
        } else {
            &self.subtitle_warning
        }, changed);
        snapshot.tracks = self.file.as_ref().map_or_else(|| self.empty_tracks.clone(), |f| f.tracks.clone());
        snapshot.playlist = self.playlist.clone();
        changed
    }
}

#[cfg(test)]
mod lazy_queue_tests {
    use super::*;

    fn controller() -> Playback {
        Playback::new(Default::default(), Default::default(), Default::default(),
            Default::default(), Default::default(), Default::default(), Default::default())
    }

    fn item(name: &str, key: u8) -> ResolvedQueueRow {
        ResolvedQueueRow {
            path: format!("/synthetic/{name}"),
            name: name.to_owned(),
            direct: false,
            provisional: false,
            bookmark: Some([key; 32]),
        }
    }

    #[test]
    fn selected_and_late_zip_previews_keep_stable_identity_and_crc_state() {
        let mut p = controller();
        p.add_deferred("http://127.0.0.1:9/archive", false);
        let request = p.current_resolution().unwrap().clone();
        p.add_deferred("http://127.0.0.1:9/future", true);
        let neighbor = p.list[1].row_id;
        // A preview first replaces its stable placeholder, not the adjacent
        // source. Promotion changes only verification state, not its route.
        let mut first = item("preview-first", 10);
        first.provisional = true;
        let path = first.path.clone();
        assert_eq!(p.splice_resolution(&request, vec![first]), Some(0));
        let group = Playback::group_key(&request);
        p.open_groups.insert(group);
        assert!(p.list[0].row.provisional);
        assert_eq!(p.list[0].row_id, request.row);
        let serial = p.serial;
        p.promote_archive_preview(&path);
        assert!(!p.list[0].row.provisional);
        assert_eq!(&*p.list[0].row.path, path);
        assert_eq!(p.list[0].row_id, request.row);
        assert_eq!(p.serial, serial);
        // A late provisional member is adjacent even while another source is
        // selected. Its bad CRC revokes that exact row, leaving the neighbor.
        p.index = 1;
        let mut late = item("preview-late", 11);
        late.provisional = true;
        let late_path = late.path.clone();
        assert_eq!(p.insert_resolution_members(&request, vec![late]), Some(1));
        assert!(p.list[1].row.provisional);
        assert_eq!(p.list[p.index].row_id, neighbor);
        p.revoke_archive_preview(&late_path, true);
        assert_eq!(p.list.len(), 2);
        assert_eq!(p.list[p.index].row_id, neighbor);
        assert_eq!(p.list[0].row_id, request.row);
        assert!(p.finish_resolution_group(&request));
    }

    #[test]
    fn reclaimed_row_ordinary_controls_keep_the_manual_restart_position() {
        let mut p=controller();
        // Model an admitted source, not the reserved epoch-zero idle
        // controller. SeekControl deliberately rejects source zero.
        p.revision.store(1,Ordering::Release);
        p.set_epoch(1);
        p.serial=1;
        p.seek_control.begin_row(p.epoch,p.serial);
        p.restart_failed=true;
        p.paused=true;
        p.anchor=(Instant::now()-Duration::from_secs(10),37.5);
        p.status="restart required".into();
        p.command("set","pause","no").unwrap();
        assert!(p.paused && p.requires_explicit_restart());
        assert_eq!(p.position(),37.5);
        assert!(p.command("seek","5","relative").is_err());
        let (request,_)=p.seek_control.offer(p.epoch,p.serial,50.0,"absolute+exact",37.5,100.0,||{}).unwrap();
        assert_eq!(p.seek_control.take(p.epoch,p.serial).unwrap().ticket,request.ticket);
        p.apply_seek(request);
        assert!(p.requires_explicit_restart());
        assert_eq!(p.status,"restart required");
        assert_eq!(p.position(),37.5);
    }

    #[test]
    fn unresolved_rows_gate_selection_and_reject_stale_completions() {
        let mut p = controller();
        p.add_deferred("http://127.0.0.1:9/one", false);
        let first = p.current_resolution().unwrap().clone();
        assert!(p.file.is_none());
        assert!(!p.can_park());
        p.add_deferred("http://127.0.0.1:9/two", true);
        p.add_deferred("http://127.0.0.1:9/two", true);
        assert_eq!(p.list.len(), 2);
        assert_eq!(p.current_resolution(), Some(&first));
        p.command("playlist-next", "", "").unwrap();
        let second = p.current_resolution().unwrap().clone();
        assert_ne!(first.row, second.row);
        assert!(p.splice_resolution(&first, vec![item("stale", 1)]).is_none());
        p.command("playlist-prev", "", "").unwrap();
        let retry = p.current_resolution().unwrap().clone();
        assert_eq!(retry.row, first.row);
        assert_ne!(retry.selection, first.selection);
        assert!(!p.fail_resolution(&first, "stale".into()));
        p.stop();
        assert!(p.splice_resolution(&retry, vec![item("cancelled", 1)]).is_none());
    }

    #[test]
    fn incremental_members_stay_adjacent_and_do_not_skip_other_selected_rows() {
        let mut p = controller();
        p.add_deferred("http://127.0.0.1:9/archive", false);
        p.add_deferred("http://127.0.0.1:9/next", true);
        let request = p.current_resolution().unwrap().clone();
        assert_eq!(p.splice_resolution(&request, vec![item("first.mkv", 1)]), Some(0));
        p.open_groups.insert(Playback::group_key(&request));
        assert!(p.awaiting_group_members());
        assert!(p.append_resolution_members(&request, vec![item("second.mkv", 2)]));
        assert!(!p.awaiting_group_members());
        p.load_index(2); // skip ahead explicitly while archive still extracts
        let next = p.current_resolution().unwrap().clone();
        assert_eq!(p.index, 2);
        assert!(p.append_resolution_members(&request, vec![item("third.mkv", 3)]));
        assert_eq!(p.index, 3);
        assert_eq!(p.resolution_index(&next), Some(3));
        assert_eq!(&*p.list[2].row.path, "/synthetic/third.mkv");
        assert!(!p.append_resolution_members(&request, vec![item("duplicate", 3)]));
        assert!(p.finish_resolution_group(&request));
        assert!(!p.append_resolution_members(&request, vec![item("late", 4)]));
        assert_eq!(p.list.len(), 4);
        let retained = p.current_resolution().unwrap().clone();
        assert_eq!(retained, next);
    }

    #[test]
    fn pause_while_resolving_is_selection_local_not_a_new_generation() {
        let mut p = controller();
        p.add_deferred("http://127.0.0.1:9/slow", false);
        let request = p.current_resolution().unwrap().clone();
        p.command("set", "pause", "yes").unwrap();
        assert!(p.resolution_hold);
        assert_eq!(p.current_resolution(), Some(&request));
        p.command("set", "pause", "no").unwrap();
        assert!(!p.resolution_hold);
        p.command("set", "pause", "yes").unwrap();
        p.add_deferred("http://127.0.0.1:9/next", true);
        p.command("playlist-next", "", "").unwrap();
        assert!(!p.resolution_hold);
        assert_ne!(p.current_resolution(), Some(&request));
    }

    #[test]
    fn waiting_group_play_does_not_replay_and_explicit_pause_holds_late_member() {
        let mut p = controller();
        p.add_deferred("http://127.0.0.1:9/archive", false);
        let request = p.current_resolution().unwrap().clone();
        assert_eq!(p.splice_resolution(&request, vec![item("first.mkv", 1)]), Some(0));
        p.open_groups.insert(Playback::group_key(&request));
        p.ended = true;
        p.paused = true;
        p.archive_wait = Some(false);
        // There is deliberately no decoder. Play must not seek to zero.
        p.command("set", "pause", "no").unwrap();
        assert_eq!(p.archive_wait, Some(false));
        assert!(p.ended && p.paused);
        p.command("set", "pause", "yes").unwrap();
        assert_eq!(p.archive_wait, Some(true));
        assert!(p.append_resolution_members(&request, vec![item("second.mkv", 2)]));
        assert_eq!(p.index, 0);
        assert!(p.ended && p.paused);
        assert_eq!(p.archive_wait, Some(true));
        assert!(p.finish_resolution_group(&request));
        assert_eq!(p.index, 0);
        assert_eq!(p.archive_wait, Some(true));
        let mut props = std::collections::HashMap::new();
        p.write_properties(&mut props);
        assert_eq!(props.get("playback-eof").map(String::as_str), Some("no"));
        p.stop();
        assert!(p.archive_wait.is_none());
    }

    #[test]
    fn terminal_partial_archive_without_more_rows_releases_eof_fence() {
        let mut p = controller();
        p.add_deferred("http://127.0.0.1:9/archive", false);
        let request = p.current_resolution().unwrap().clone();
        assert_eq!(p.splice_resolution(&request, vec![item("first.mkv", 1)]), Some(0));
        p.open_groups.insert(Playback::group_key(&request));
        p.ended = true;
        p.paused = true;
        p.archive_wait = Some(true);
        assert!(p.finish_resolution_group(&request));
        assert!(p.archive_wait.is_none());
        assert_eq!(p.list.len(), 1);
        assert_eq!(p.list[0].bookmark, Some([1; 32]));
        let mut props = std::collections::HashMap::new();
        p.write_properties(&mut props);
        assert_eq!(props.get("playback-eof").map(String::as_str), Some("yes"));
    }

    #[test]
    fn selected_placeholder_splice_keeps_neighbors_and_stable_first_id() {
        let mut p = controller();
        p.add_deferred("http://127.0.0.1:9/before", false);
        p.add_deferred("http://127.0.0.1:9/archive", true);
        p.add_deferred("http://127.0.0.1:9/after", true);
        let before = p.list[0].row_id;
        let after = p.list[2].row_id;
        p.command("playlist-next", "", "").unwrap();
        let request = p.current_resolution().unwrap().clone();
        let snapshot = p.playlist.clone();
        assert!(p.splice_resolution(&request, vec![item("dupe", 1), item("dupe-again", 1)]).is_none());
        assert_eq!(p.list.len(), 3);
        assert_eq!(p.splice_resolution(&request, vec![item("first.mkv", 1), item("second.mp4", 2)]), Some(1));
        assert_eq!(p.list.len(), 4);
        assert_eq!(p.list[0].row_id, before);
        assert_eq!(p.list[1].row_id, request.row);
        assert_ne!(p.list[2].row_id, request.row);
        assert_eq!(p.list[3].row_id, after);
        assert_eq!(p.index, 1);
        assert_eq!(&*p.playlist[1].path, "/synthetic/first.mkv");
        assert_eq!(&*p.playlist[2].path, "/synthetic/second.mp4");
        assert_eq!(p.list[1].bookmark, Some([1; 32]));
        assert_eq!(p.list[2].bookmark, Some([2; 32]));
        assert_eq!(snapshot.len(), 3); // old immutable reader view survives splice
        assert!(p.current_resolution().is_none());
        assert!(p.splice_resolution(&request, vec![item("late", 3)]).is_none());
    }
}

#[cfg(test)]
mod presentation_preroll_tests {
    use super::*;

    #[test]
    fn failed_external_subtitle_only_retires_its_own_restore_choice() {
        let external = |id, kind, selected| ExternalTrack {
            id, path: format!("{id}.srt"), kind, selected, info: Value::Null,
        };
        let mut entry = Entry {
            row: PlaylistRow { name: "fixture".into(), path: "fixture.mkv".into(), provisional: false },
            row_id: QueueRowId(1),
            group: None,
            deferred: None,
            direct: false,
            external: vec![
                external(1_000_000, ffmpeg::media::Type::Subtitle, true),
                external(1_000_001, ffmpeg::media::Type::Subtitle, false),
                external(1_000_002, ffmpeg::media::Type::Audio, true),
            ],
            track_choices: [Some("1".into()), Some("1000002".into()), Some("1000000".into())],
            resume_at: 0.0, bookmark: None,
        };
        assert!(!entry.forget_failed_external_subtitle(1_000_002));
        assert!(entry.forget_failed_external_subtitle(1_000_001));
        assert_eq!(entry.track_choices[2].as_deref(), Some("1000000"));
        assert!(entry.external[0].selected);
        assert!(entry.forget_failed_external_subtitle(1_000_000));
        assert_eq!(entry.track_choices[2], None);
        assert!(!entry.external[0].selected);
        assert_eq!(entry.external.len(), 3, "failed captions remain listed for manual retry");
        assert!(entry.external[2].selected);
        assert_eq!(entry.track_choices[0].as_deref(), Some("1"));
        assert_eq!(entry.track_choices[1].as_deref(), Some("1000002"));
    }

    fn synthetic_audio_actor() -> Audio {
        ffmpeg::init().unwrap();
        static ID:AtomicU64=AtomicU64::new(0);
        let path=std::env::temp_dir().join(format!("myvid-atempo-stage-{}-{}.wav",std::process::id(),ID.fetch_add(1,Ordering::Relaxed)));
        struct Remove(std::path::PathBuf);
        impl Drop for Remove{fn drop(&mut self){let _=std::fs::remove_file(&self.0);}}
        let _remove=Remove(path.clone());
        // Owned minimal PCM WAV metadata lets Audio::new use the real decoder.
        // The actual filter input below is separately generated float PCM.
        let mut wav=Vec::new();wav.extend_from_slice(b"RIFF");wav.extend_from_slice(&38u32.to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&48_000u32.to_le_bytes());wav.extend_from_slice(&96_000u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");wav.extend_from_slice(&2u32.to_le_bytes());wav.extend_from_slice(&[0,0]);
        std::fs::write(&path,wav).unwrap();
        let input=ffmpeg::format::input(&path).unwrap();
        let stream=input.streams().best(ffmpeg::media::Type::Audio).unwrap();
        Audio::new(stream).unwrap()
    }

    #[test]
    fn normal_speed_releases_drained_atempo_scratch() {
        let mut audio = synthetic_audio_actor();
        let format = ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Packed);
        const COUNT: usize = 2048;
        let rate = 4.0;
        audio.decoded = ffmpeg::frame::Audio::new(format, COUNT, ffmpeg::ChannelLayout::MONO);
        audio.decoded.set_rate(44_100);
        audio.format = Some((format, ffmpeg::ChannelLayout::MONO, 44_100, rate, true));
        audio.processor = Some(AudioProcessor::Stretch(AtempoPcm::from_frame(&audio.decoded, rate).unwrap()));
        let mut peak = 0;
        for block in 0..24 {
            for (i, word) in audio.decoded.data_mut(0)[..COUNT*4].chunks_exact_mut(4).enumerate() {
                let phase = (block * COUNT + i) as f64 * 440.0 * std::f64::consts::TAU / 44_100.0;
                word.copy_from_slice(&((0.3 * phase.sin()) as f32).to_ne_bytes());
            }
            let len = audio.process_pcm(true, 1.0).unwrap();
            audio.processor_has_output |= len != 0;
            peak = peak.max(audio.adjusted.capacity());
            audio.discard_pending_pcm();
        }
        // Returning to normal speed must drain the old rate before releasing
        // its storage. No decoder packet or audio device is needed afterwards.
        let mut drained = 0;
        for _ in 0..4 {
            if !audio.receive(0.0, 1.0, true, 1.0, 0.0).unwrap() { break; }
            let (range, _) = audio.next.as_ref().unwrap();
            assert_eq!(audio.next_rate, rate);
            let n = range.len();
            let AudioProcessor::Stretch(graph) = audio.processor.as_ref().unwrap() else { panic!() };
            assert_eq!(graph.buffered(&audio.adjusted, range.clone()).unwrap().len(), n);
            peak = peak.max(audio.adjusted.capacity());
            drained += n;
            audio.discard_pending_pcm();
        }
        println!("ATEMPO_TRANSITION drained_bytes={drained} peak={peak} retained={}", audio.adjusted.capacity());
        assert!(drained > 0 && peak > 0);
        assert!(audio.processor.is_none() && audio.next.is_none());
        assert_eq!(audio.adjusted.capacity(), 0);
    }

    #[test]
    fn atempo_actor_stage_floor_and_discard_release_exact_borrowed_pcm(){
        let mut audio = synthetic_audio_actor();
        let format=ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Packed);
        // Native twin actually observed 23 single blocks out of 25
        // batches at this packet size/rate. The 441/1.5 control never
        // produced a single block, so it did not exercise ownership.
        const COUNT:usize=2048;
        audio.decoded=ffmpeg::frame::Audio::new(format,COUNT,ffmpeg::ChannelLayout::MONO);
        audio.decoded.set_rate(44_100);
        let rate=1.25;
        audio.processor=Some(AudioProcessor::Stretch(AtempoPcm::from_frame(&audio.decoded,rate).unwrap()));
        let mut qualified=0usize;let mut zero=0usize;let mut multi=0usize;let mut small=0usize;
        for block in 0..128{
            for (i,word) in audio.decoded.data_mut(0)[..COUNT*4].chunks_exact_mut(4).enumerate(){
                let v=(0.3*((block*COUNT+i) as f64*440.*std::f64::consts::TAU/44_100.).sin()) as f32;
                word.copy_from_slice(&v.to_ne_bytes());
            }
            let len=audio.process_pcm(true,1.).unwrap();
            if len==0{zero+=1;audio.discard_pending_pcm();continue;}
            if !audio.adjusted.is_empty(){multi+=1;audio.discard_pending_pcm();continue;}
            if len<64{small+=1;audio.discard_pending_pcm();continue;}
            // Only a single borrowed frame qualifies for this ownership test.
            let initial=match audio.processor.as_ref().unwrap(){AudioProcessor::Stretch(p)=>p.buffered(&[],0..len).unwrap().to_vec(),_=>unreachable!()};
            let anchor=2.;let step=rate/48_000.;audio.next_at=Some(anchor);
            println!("ATEMPO_ACTOR_SINGLE case={qualified} count={COUNT} rate={rate} bytes={len}");
            match qualified{
                0=>{
                    audio.stage_pcm(len,anchor+2.5*step,rate);
                    let (range,pts)=audio.next.as_ref().unwrap();assert_eq!(range.clone(),24..len);
                    assert!((*pts-(anchor+3.*step)).abs()<1e-12);
                    assert!((audio.next_at.unwrap()-(anchor+len as f64/8.*step)).abs()<1e-12);
                    let p=match audio.processor.as_ref().unwrap(){AudioProcessor::Stretch(p)=>p,_=>unreachable!()};
                    assert_eq!(p.buffered(&audio.adjusted,range.clone()).unwrap(),&initial[24..]);
                    // Not-yet-due returns without retiring the owner.
                    assert!(audio.write(false,0.,0.,false).unwrap().is_none());
                    assert!(audio.next.is_some());
                    let dropped=audio.write(false,10.,0.,false).unwrap().unwrap();
                    assert_eq!((dropped.played,dropped.decoded,dropped.rate),(0,((len-24)/8) as u64,rate));
                    assert!((dropped.start-(anchor+3.*step)).abs()<1e-12);
                }
                1=>{
                    // A floor after the whole batch must release the borrowed
                    // output even though no pending range is ever installed.
                    audio.stage_pcm(len,anchor+10.,rate);assert!(audio.next.is_none());
                }
                2=>{
                    audio.stage_pcm(len,anchor,rate);
                    audio.reconnect_audio_at=Some(Instant::now()+Duration::from_secs(1));
                    let dropped=audio.write(true,10.,0.,false).unwrap().unwrap();
                    assert_eq!((dropped.played,dropped.decoded),(0,(len/8) as u64));
                    audio.reconnect_audio_at=None;
                }
                3=>{
                    audio.stage_pcm(len,anchor,rate);audio.reset().unwrap();
                    assert!(audio.processor.is_none());assert!(audio.next.is_none());
                    qualified+=1;break;
                }
                _=>unreachable!(),
            }
            assert!(audio.next.is_none());assert!(audio.adjusted.is_empty());
            if let Some(AudioProcessor::Stretch(p))=audio.processor.as_ref(){assert!(p.buffered(&[],0..len).is_none());}
            qualified+=1;
        }
        println!("ATEMPO_ACTOR_PRECONDITION qualified={qualified} zero={zero} multi={multi} small={small}");
        assert_eq!(qualified,4,"need four actual single-block output ownership cases");
        assert!(audio.sink.is_none(),"private ownership unit must not contact audio device");
        println!("ATEMPO_ACTOR_STAGE_DISCARD_CASES={qualified}");
    }

    #[test]
    fn rate_clock_keeps_old_pcm_slope_until_each_audible_boundary() {
        let mut clock=RateClock::default();
        let now=Instant::now();
        let mut anchor=(now,10.0);
        clock.admit(&mut anchor,10.1,2.0,now);
        clock.admit(&mut anchor,10.3,0.5,now+Duration::from_millis(20));
        let near=|x:f64,y:f64|assert!((x-y).abs()<1e-8,"{x} != {y}");
        near(clock.sample(10.0,0.05).0,10.05);
        near(clock.sample(10.0,0.15).0,10.2);
        near(clock.sample(10.0,0.25).0,10.325);
        let (position,rate)=clock.advance(&mut anchor,now+Duration::from_millis(250));
        near(position,10.325);near(rate,0.5);assert!(clock.cuts.is_empty());
        // A late cut cannot re-time already presented media.
        clock.admit(&mut anchor,10.0,1.5,now+Duration::from_millis(270));
        near(anchor.1,10.335);near(clock.rate,1.5);
        near(clock.sample(anchor.1,0.0).0,anchor.1); // pause anchor
        near(clock.sample(anchor.1,0.04).0,10.395);
        clock.reset(0.75);assert!(clock.cuts.is_empty());near(clock.rate,0.75);
        for i in 0..MAX_RATE_CUTS {
            clock.admit(&mut anchor,20.0+i as f64,if i%2==0{1.0}else{2.0},now+Duration::from_millis(270));
        }
        assert_eq!(clock.cuts.len(),MAX_RATE_CUTS);
        assert!(clock.can_admit(2.0));assert!(!clock.can_admit(1.0));
    }

    #[test]
    fn vod_read_debt_rebases_repeated_short_starvation_but_not_isolated_jitter() {
        let clock=RateClock::default();let zero=Instant::now();let anchor=(zero,0.0);
        let ms=|n|zero+Duration::from_millis(n);
        let mut debt=VodReadDebt::default();
        assert!(debt.account(anchor,&clock,ms(0),ms(40),0.025).is_none());
        assert!(debt.account(anchor,&clock,ms(45),ms(85),0.075).is_none());
        assert!(debt.account(anchor,&clock,ms(90),ms(130),0.100).is_none());
        let (resume,wall)=debt.account(anchor,&clock,ms(135),ms(176),0.120).unwrap();
        assert!((resume-0.120).abs()<1e-9,"resume {resume}");
        assert!((wall-0.056).abs()<1e-9,"wall {wall}");
        assert_eq!(debt.media,0.0);assert!(debt.anchor.is_none());
    }

    #[test]
    fn vod_read_debt_never_rewinds_before_accepted_horizon_and_resets_on_new_anchor() {
        let clock=RateClock::default();let zero=Instant::now();let a=(zero,0.0);
        let ms=|n|zero+Duration::from_millis(n);
        let mut debt=VodReadDebt::default();
        assert!(debt.account(a,&clock,ms(0),ms(40),0.015).is_none());
        let (resume,wall)=debt.account(a,&clock,ms(45),ms(90),0.035).unwrap();
        assert!((resume-0.035).abs()<1e-9);assert!((wall-0.055).abs()<1e-9);
        assert!(debt.account(a,&clock,ms(100),ms(140),0.110).is_none());
        let fresh=(ms(145),2.0);
        assert!(debt.account(fresh,&clock,ms(145),ms(185),2.0).is_none());
        assert!((debt.media-0.040).abs()<1e-9);
        assert!(debt.account(fresh,&clock,ms(190),ms(195),f64::NAN).is_none());
        assert_eq!(debt.media,0.0);
    }

    #[test]
    fn vod_read_debt_preserves_long_read_and_measures_across_rate_cuts() {
        let zero=Instant::now();let a=(zero,0.0);
        let ms=|n|zero+Duration::from_millis(n);
        let mut clock=RateClock::default();let mut debt=VodReadDebt::default();
        let (resume,wall)=debt.account(a,&clock,ms(0),ms(90),0.020).unwrap();
        assert!((resume-0.020).abs()<1e-9);assert!((wall-0.070).abs()<1e-9);
        clock.cuts.push_back((0.020,2.0));
        let (resume,wall)=debt.account(a,&clock,ms(0),ms(80),0.010).unwrap();
        assert!((resume-0.010).abs()<1e-9);assert!((wall-0.070).abs()<1e-9);
        // At 2x a 40ms isolated read is still below the wall threshold.
        clock.reset(2.0);debt.clear();
        assert!(debt.account(a,&clock,ms(0),ms(40),0.0).is_none());
    }

    #[test]
    fn english_language_tags_are_exact_and_case_insensitive() {
        for tag in ["en", "ENG", "en-US", "en_GB", " eng-Latn "] {
            assert!(english_tag(tag), "{tag}");
        }
        for tag in ["", "und", "enochian", "french", "ben", "england"] {
            assert!(!english_tag(tag), "{tag}");
        }
    }

    #[test]
    #[ignore = "requires isolated FFmpeg synthetic fixture environment"]
    fn frame_deadlines_crossed_during_worker_activity() {
        assert_eq!(std::env::var("MYVID_ISOLATED_TEST").as_deref(), Ok("1"));
        ffmpeg::init().unwrap();
        let directory = std::env::temp_dir().join(format!("myvid-deadlines-{}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("av.mp4");
        assert!(std::process::Command::new("ffmpeg").args([
            "-nostdin", "-loglevel", "error", "-f", "lavfi", "-i",
            "testsrc2=size=320x180:rate=60", "-f", "lavfi", "-i", "anullsrc=r=48000:cl=stereo",
            "-t", "1", "-c:v", "libx264", "-threads", "2", "-c:a", "aac",
        ]).arg(&path).status().unwrap().success());
        let mut p = Playback::new(Default::default(), Default::default(), Default::default(),
            Arc::new(AtomicU64::new(1)), Default::default(), Default::default(), Arc::new(AtomicBool::new(true)));
        p.silent = true;
        p.headless = false;
        p.set_epoch(1);
        p.add_identity(path.to_str().unwrap(), "av", false, false, None);
        p.visibility_seen = true;
        p.pump().unwrap();
        assert!(p.frames.lock().unwrap().take().is_some());
        p.release_preroll("timeout");
        p.pump().unwrap();
        let next = p.file.as_ref().unwrap().video.as_ref().unwrap().next.as_ref().unwrap().1;
        assert!((next - 1.0 / 60.0).abs() < 0.00001);
        let start = Instant::now();
        p.anchor = (start, 0.0);
        let at = |ms| start + Duration::from_millis(ms);
        assert!(!p.frame_became_due(at(10), at(13)));
        assert!(p.frame_became_due(at(10), at(14)));
        assert!(!p.frame_became_due(at(14), at(29)));
        p.paused = true;
        assert!(!p.frame_became_due(at(10), at(14)));
        p.paused = false;
        // The first 10 ms of queued PCM still plays at the old speed.
        p.rate_clock.cuts.push_back((0.010, 0.5));
        assert!(!p.frame_became_due(at(10), at(17)));
        assert!(p.frame_became_due(at(10), at(18)));
        p.rate_clock.reset(1.0);
        // A slow worker crosses the deadline. Simulate the elapsed work
        // on the actual media anchor, without a wall-clock sleep.
        p.anchor.0 -= Duration::from_millis(16);
        let entered = p.anchor.0 + Duration::from_millis(10);
        assert_eq!(p.pump_interval(entered), 0);
        assert_eq!(p.pump_interval(Instant::now()), 5);
        p.pump().unwrap();
        assert_eq!(p.frames.lock().unwrap().take().unwrap().pts, next);
        assert!(p.decoded_audio_frames > 0);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    #[ignore = "requires isolated FFmpeg synthetic fixture environment"]
    fn stalled_visible_consumer_cannot_block_queue_at_duration() {
        assert_eq!(std::env::var("MYVID_ISOLATED_TEST").as_deref(), Ok("1"));
        ffmpeg::init().unwrap();
        let path = std::env::temp_dir().join(format!("myvid-stalled-{}.mp4", std::process::id()));
        assert!(std::process::Command::new("ffmpeg").args([
            "-nostdin", "-loglevel", "error", "-f", "lavfi", "-i",
            "testsrc2=size=160x90:rate=24:duration=1", "-c:v", "libx264",
            "-preset", "ultrafast", "-threads", "1",
        ]).arg(&path).status().unwrap().success());
        let mut p = Playback::new(Default::default(), Default::default(), Default::default(),
            Arc::new(AtomicU64::new(1)), Default::default(), Default::default(), Arc::new(AtomicBool::new(true)));
        p.silent = true;
        p.headless = false;
        p.set_epoch(1);
        p.add_identity(path.to_str().unwrap(), "first", false, false, None);
        p.add_identity(path.to_str().unwrap(), "second", true, false, None);
        for row in 0..2 {
            assert_eq!(p.index, row);
            assert_eq!(p.file.as_ref().unwrap().duration, 1.);
            p.visibility_seen = true;
            p.pump().unwrap();
            p.release_preroll("timeout");
            // Model a still-exposed surface which stopped taking frames.
            // The media clock may advance but the public position must clamp.
            for _ in 0..48 {
                p.anchor.0 -= Duration::from_millis(42);
                p.pump().unwrap();
                assert!(p.position() <= 1.);
                if p.index != row || p.ended { break; }
            }
            assert!(p.index != row || p.ended, "row {row} stuck at {} with {} queued", p.position(), p.frames.lock().unwrap().len());
        }
        assert!(p.ended && p.paused);
        assert_eq!(p.position(), 1.);
        assert_eq!(p.frames.lock().unwrap().dequeued, 0);
        std::fs::remove_file(path).unwrap();
    }

    // Drive the real actor methods between seek admission and its first
    // pump. An asynchronous GUI command can legally arrive at precisely
    // this boundary; a sleep-based frontend race cannot prove it.
    #[test]
    #[ignore = "requires private synthetic media fixture environment"]
    fn disabling_video_retires_pending_presentation_and_resumes_audio() {
        assert_eq!(std::env::var("MYVID_ISOLATED_TEST").as_deref(), Ok("1"));
        assert_eq!(std::env::var("MYVID_HEADLESS_TEST").as_deref(), Ok("1"));
        ffmpeg::init().unwrap();
        let directory = std::env::temp_dir().join(format!("myvid-disable-video-{}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
        }
        let _cleanup = Cleanup(directory.clone());
        let path = directory.join("tracks.mp4");
        assert!(std::process::Command::new("ffmpeg").args([
            "-hide_banner", "-loglevel", "error", "-nostdin", "-f", "lavfi", "-i",
            "testsrc2=size=160x90:rate=24", "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
            "-t", "2.5", "-c:v", "libx264", "-preset", "ultrafast", "-threads", "1",
            "-c:a", "aac", path.to_str().unwrap(),
        ]).status().unwrap().success());
        let path = path.to_str().unwrap();
        let player = || {
            let mut p = Playback::new(Default::default(), Default::default(), Default::default(),
                Arc::new(AtomicU64::new(1)), Default::default(), Default::default(), Arc::new(AtomicBool::new(true)));
            p.silent = true; // Decode real PCM, never connect an audio sink.
            p.set_epoch(1);
            p.add_identity(path, path, false, false, None);
            assert!(p.file.as_ref().is_some_and(|f| f.video.is_some() && f.audio.is_some()), "{}", p.status);
            p.headless = false;
            p.begin_preroll();
            p
        };
        let request = |p: &mut Playback, mode| {
            let target = 0.6;
            let (request, _) = p.seek_control.offer(p.epoch, p.serial, target, mode,
                p.position(), p.file.as_ref().unwrap().duration, || {}).unwrap();
            assert_eq!(p.seek_control.take(p.epoch, p.serial).unwrap().ticket, request.ticket);
            p.apply_seek(request);
            assert_eq!(p.active_seek.unwrap().ticket, request.ticket);
            assert!(p.preroll.is_some());
            request
        };
        let receipt = |p: &Playback| {
            let mut props = crate::snapshot::PropertyMap::default();
            p.seek_control.project(p.epoch, p.serial, &mut props);
            props
        };
        let mut initial = player();
        let before = initial.present_epoch;
        assert!(initial.preroll.is_some());
        initial.command("set", "vid", "no").unwrap();
        assert!(initial.preroll.is_none() && initial.present_epoch != before);
        assert!(initial.clock_running());

        for paused in [false, true] {
            let mut p = player();
            let video = p.controls["vid"].clone();
            if paused { p.command("set", "pause", "yes").unwrap(); }
            request(&mut p, "absolute+exact");
            let before = p.present_epoch;
            let target = p.position();
            p.frames.lock().unwrap().submit(PresentedFrame {
                epoch: before, pts: target, sample_aspect: 1.0, frame: ffmpeg::frame::Video::empty(),
            });
            p.command("set", "vid", "no").unwrap();
            assert_eq!(p.paused, paused);
            assert!(p.active_seek.is_none() && p.preroll.is_none() && p.present_epoch != before);
            assert!(!p.frames.lock().unwrap().is_some());
            assert!((p.position() - target).abs() < 0.05);
            assert_eq!(receipt(&p).get("seek-pending").map(String::as_str), Some("no"));
            assert_eq!(receipt(&p).get("seek-outcome").map(String::as_str), Some("presented"));
            assert!(receipt(&p).get("seek-frame-pts").is_none(), "no fake video receipt");
            if paused {
                p.pump().unwrap();
                assert_eq!(p.decoded_audio_frames, 0);
                p.command("set", "pause", "no").unwrap();
            }
            let deadline = Instant::now() + Duration::from_secs(2);
            while p.decoded_audio_frames == 0 && Instant::now() < deadline {
                p.pump().unwrap();
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(p.decoded_audio_frames > 0, "audio kept waiting for a disabled video track");
            p.command("set", "pause", "yes").unwrap();
            let audio_epoch = p.present_epoch;
            // Force software initialization for the re-enabled decoder;
            // do not inherit hardware settings from the desktop.
            p.headless = true;
            p.command("set", "vid", &video).unwrap();
            assert!(p.file.as_ref().unwrap().video.is_some() && p.present_epoch != audio_epoch);
            assert!(p.paused && !p.frames.lock().unwrap().is_some() && p.active_seek.is_none());
        }
        let mut ended = player();
        let video = ended.controls["vid"].clone();
        ended.release_preroll("test-eof");
        ended.ended = true;
        ended.paused = true;
        ended.anchor = (Instant::now(), ended.file.as_ref().unwrap().duration);
        ended.command("set", "vid", "no").unwrap();
        ended.headless = true;
        ended.command("set", "vid", &video).unwrap();
        assert!(ended.ended && ended.paused, "track selection must not consume restart-at-EOF state");
        ended.command("set", "pause", "no").unwrap();
        assert!(!ended.ended && !ended.paused && ended.position() < 0.05);

        let mut preview = player();
        preview.command("audio-add", path, "select").unwrap();
        request(&mut preview, "absolute+preview");
        let preview_position = preview.position();
        let seeks = preview.seek_count;
        preview.command("set", "vid", "no").unwrap();
        assert!(preview.active_seek.is_none() && preview.scrub_preview.is_none());
        assert_eq!(receipt(&preview).get("seek-outcome").map(String::as_str), Some("failed"));
        assert_eq!(preview.seek_count, seeks + 1, "external preview audio must realign");
        assert!((preview.floor - preview_position).abs() < 0.05);

        let mut scanning = player();
        scanning.headless = true;
        scanning.restart_active_path(path, 0.6, false);
        assert!(scanning.restart_scan.is_some() && scanning.active_seek.is_some());
        scanning.command("set", "vid", "no").unwrap();
        assert!(scanning.restart_scan.is_some() && scanning.active_seek.is_some(), "forward-only scan cannot be reported complete before real audio PTS");
        let deadline = Instant::now() + Duration::from_secs(2);
        while scanning.active_seek.is_some() && Instant::now() < deadline { scanning.pump().unwrap(); }
        assert!(scanning.active_seek.is_none() && scanning.restart_scan.is_none());
        assert!(!scanning.restart_failed && scanning.paused);
        assert_eq!(receipt(&scanning).get("seek-outcome").map(String::as_str), Some("presented"));
    }

    #[test]
    fn stale_swap_cannot_unfreeze_a_new_generation() {
        let wanted = Arc::new(AtomicU64::new(43));
        let shown = Arc::new(AtomicU64::new(42));
        let pane = Arc::new(AtomicBool::new(true));
        let mut player = Playback::new(
            Default::default(),
            Default::default(),
            wanted,
            Default::default(),
            Default::default(),
            shown.clone(),
            pane,
        );
        player.present_epoch = 43;
        player.paused = false;
        player.anchor = (Instant::now() - Duration::from_millis(120), 3.25);
        player.preroll = Some(PresentationPreroll {
            epoch: 43,
            since: Instant::now() - Duration::from_millis(120),
            submitted: true,
        });

        assert!(player.check_preroll());
        assert_eq!(player.position(), 3.25);
        shown.store(43, Ordering::Release);
        assert!(!player.check_preroll());
        assert_eq!(player.preroll_result, "presented");
        assert!(player.preroll_wait_ms >= 120.0);
        assert!((3.25..3.35).contains(&player.position()));
    }

    #[test]
    fn timeout_and_hidden_renderer_release_without_faking_a_swap() {
        let wanted = Arc::new(AtomicU64::new(43));
        let shown = Arc::new(AtomicU64::new(0));
        let pane = Arc::new(AtomicBool::new(true));
        let mut player = Playback::new(
            Default::default(),
            Default::default(),
            wanted,
            Default::default(),
            Default::default(),
            shown.clone(),
            pane.clone(),
        );
        player.preroll = Some(PresentationPreroll {
            epoch: 43,
            since: Instant::now() - PRESENT_PREROLL_MAX,
            submitted: true,
        });
        assert!(!player.check_preroll());
        assert_eq!(player.preroll_result, "timeout");
        assert_eq!(shown.load(Ordering::Acquire), 0);
        pane.store(false, Ordering::Release);
        player.preroll = Some(PresentationPreroll {
            epoch: 43,
            since: Instant::now(),
            submitted: false,
        });
        assert!(!player.check_preroll());
        assert_eq!(player.preroll_result, "not-visible");
        assert_eq!(shown.load(Ordering::Acquire), 0);
    }
}

#[cfg(test)]
mod video_corruption_tests {
    use super::*;

    #[test]
    fn repeated_invalid_video_is_bounded_and_unrelated_errors_are_never_ignored() {
        let mut corruption = VideoCorruption::default();
        for _ in 0..MAX_CONSECUTIVE_CORRUPT_VIDEO_ERRORS {
            assert_eq!(corruption.recover(ffmpeg::Error::InvalidData), Ok(()));
        }
        assert_eq!(
            corruption.recover(ffmpeg::Error::InvalidData),
            Err(ffmpeg::Error::InvalidData)
        );
        assert_eq!(
            corruption.recover(ffmpeg::Error::Bug),
            Err(ffmpeg::Error::Bug)
        );
        corruption.consecutive = 0;
        assert_eq!(corruption.recover(ffmpeg::Error::InvalidData), Ok(()));
        assert_eq!(
            corruption.discarded,
            u64::from(MAX_CONSECUTIVE_CORRUPT_VIDEO_ERRORS) + 1
        );
    }
}


#[cfg(test)]
mod nonref_timestamp_tests {
    use super::*;
    #[test]
    fn nonref_prefix_refuses_unknown_corrupt_and_reordered_near_target_timestamps() {
        use ffmpeg::packet::Flags;
        let packet = |pts, dts, duration, flags| {
            let mut p = ffmpeg::Packet::copy(&[0]);
            p.set_pts(pts);
            p.set_dts(dts);
            p.set_duration(duration);
            p.set_flags(flags);
            p
        };
        assert!(packet_is_wholly_early(&packet(Some(75),Some(82),10,Flags::empty()),100));
        assert!(packet_is_wholly_early(&packet(Some(60),Some(40),12,Flags::KEY),100));
        for (pts, dts, duration, flags) in [
            (Some(80), None, 10, Flags::empty()),
            (None, Some(80), 10, Flags::empty()),
            (Some(85), Some(91), 10, Flags::empty()),
            (Some(91), Some(20), 10, Flags::empty()),
            (Some(90), Some(20), 10, Flags::empty()),
            (Some(25), Some(20), -1, Flags::empty()),
            (Some(25), Some(20), 0, Flags::empty()),
            (Some(i64::MAX), Some(20), 10, Flags::empty()),
            (Some(25), Some(20), 10, Flags::CORRUPT),
        ] {
            assert!(!packet_is_wholly_early(&packet(pts,dts,duration,flags),100));
        }
    }
}

#[cfg(test)]
#[test]
fn hidden_frame_slot_keeps_latest_epoch_without_visible_drop_receipts(){
    let frame=|epoch,pts|PresentedFrame{epoch,pts,sample_aspect:1.0,frame:ffmpeg::frame::Video::empty()};
    let mut queue=FrameQueue::default();
    assert!(queue.submit(frame(1,1.0)).is_none());
    assert!(queue.submit(frame(1,2.0)).is_none());
    let retired=queue.park_latest(Some(frame(1,0.5)),1);
    assert_eq!(retired.iter().flatten().map(|f|f.pts).collect::<Vec<_>>(),[0.5,1.0]);drop(retired);
    assert_eq!(queue.len(),1);
    assert_eq!(queue.due[0].as_ref().unwrap().pts,2.0);
    let retired=queue.park_latest(Some(frame(2,20.0)),1); // stale renderer epoch cannot win
    assert_eq!(retired.iter().flatten().map(|f|f.pts).collect::<Vec<_>>(),[20.0]);drop(retired);
    assert_eq!(queue.due[0].as_ref().unwrap().pts,2.0);
    let retired=queue.park_latest(Some(frame(1,3.0)),1);
    assert_eq!(retired.iter().flatten().map(|f|f.pts).collect::<Vec<_>>(),[2.0]);drop(retired);
    assert_eq!(queue.due[0].as_ref().unwrap().pts,3.0);
    let retired=queue.park_latest(Some(frame(2,0.0)),2); // source seek replaces old epoch
    assert_eq!(retired.iter().flatten().map(|f|f.pts).collect::<Vec<_>>(),[3.0]);drop(retired);
    assert_eq!(queue.len(),1);
    assert_eq!(queue.due[0].as_ref().unwrap().epoch,2);
    assert_eq!(queue.invalidated,0);
    assert_eq!(queue.dequeued,0);
    assert_eq!(queue.take().unwrap().pts,0.0);
}

#[cfg(test)]
#[test]
fn hidden_parking_returns_all_stale_surfaces_to_unlocked_owner(){
    let frame=|epoch,pts|PresentedFrame{epoch,pts,sample_aspect:1.0,frame:ffmpeg::frame::Video::empty()};
    let frames=Mutex::new(FrameQueue::default());
    let mut q=frames.lock().unwrap();
    assert!(q.submit(frame(1,1.0)).is_none());assert!(q.submit(frame(1,2.0)).is_none());
    let retired=q.park_latest(Some(frame(2,3.0)),3);
    assert!(!q.is_some());assert_eq!(q.dequeued,0);assert_eq!(q.invalidated,0);
    // All three owners remain live in the fixed return value. The mutex is
    // available before those AVFrames are released by the caller.
    drop(q);assert!(frames.try_lock().is_ok());
    assert_eq!(retired.iter().flatten().map(|f|(f.epoch,f.pts)).collect::<Vec<_>>(),[(2,3.0),(1,1.0),(1,2.0)]);
    drop(retired);
    // Equal PTS preserves the latest queued entry, not the renderer input.
    let marked=|marker|{let mut f=ffmpeg::frame::Video::empty();f.set_pts(Some(marker));PresentedFrame{epoch:4,pts:8.0,sample_aspect:1.0,frame:f}};
    let mut q=frames.lock().unwrap();
    assert!(q.submit(marked(1)).is_none());assert!(q.submit(marked(2)).is_none());
    let retired=q.park_latest(Some(marked(3)),4);
    assert_eq!(q.len(),1);assert_eq!(q.due[0].as_ref().unwrap().frame.pts(),Some(2));
    assert_eq!(q.dequeued,0);assert_eq!(q.invalidated,0);
    drop(q);
    assert_eq!(retired.iter().flatten().map(|f|f.frame.pts().unwrap()).collect::<Vec<_>>(),[3,1]);
    drop(retired);
}

#[cfg(test)]
mod authored_ass_projection_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64,Ordering};

    #[test]
    fn subtitle_delta_exact_old_join_parity_and_identity() {
        fn old_join(lines: &[&str]) -> String {
            let mut text=String::new();
            for line in lines.iter().filter(|line|!line.is_empty()) {
                if !text.is_empty(){text.push('\n');}
                text.push_str(line);
            }
            text
        }
        let fragments=["","x","y","é","😀","x\ny","\n","é😀"];
        let prior=["","x","y","é","😀","x\ny","\n","é😀","x\n","x\né😀","😀\nx","é😀\nextra"];
        for first in fragments {
            for second in fragments {
                for third in fragments {
                    let lines=[first,second,third];
                    let expected=old_join(&lines);
                    assert!(subtitle_text_delta(&expected,lines.into_iter()).is_none());
                    for shown in prior {
                        let result=subtitle_text_delta(shown,lines.into_iter());
                        assert_eq!(result.is_none(),shown==expected);
                        assert_eq!(result.as_deref().unwrap_or(shown),expected);
                    }
                }
            }
        }
        assert!(subtitle_clear_delta("").is_none());
        assert_eq!(subtitle_clear_delta("é😀").as_deref(),Some(""));
        // Longer held cue: 128 repeated projection calls produce no replacement
        // allocation, and the actor keeps the same published String.
        let long="é😀".repeat(4096);
        let shown=old_join(&[&long,"end"]);
        let old_allocations=crate::test_alloc::measure(|| {
            for _ in 0..128 {
                let old=std::hint::black_box(old_join(&[&long,"end"]));
                assert_eq!(old,shown);
                // Both nonempty buffers are alive simultaneously.
                assert_ne!(old.as_ptr(),shown.as_ptr());
            }
        });
        let new_allocations=crate::test_alloc::measure(|| {
            for _ in 0..128 {
                assert!(std::hint::black_box(subtitle_text_delta(&shown,[long.as_str(),"end"].into_iter())).is_none());
            }
        });
        assert!(old_allocations[0]>=128);
        assert_eq!(new_allocations,[0,0,0]);
        eprintln!("SUBTITLE_TEXT_ALLOCATIONS old={old_allocations:?} delta={new_allocations:?}");
    }

    #[test]
    fn real_ffmpeg_ass_records_keep_style_and_paused_projection_switches() {
        ffmpeg::init().unwrap();
        static NEXT:AtomicU64=AtomicU64::new(0);
        let dir=std::env::temp_dir().join(format!("myvid-ass-fixture-{}-{}",
            std::process::id(),NEXT.fetch_add(1,Ordering::Relaxed)));
        std::fs::create_dir(&dir).unwrap();
        struct Owned(std::path::PathBuf);
        impl Drop for Owned {fn drop(&mut self){let _=std::fs::remove_file(self.0.join("authored.ass"));let _=std::fs::remove_dir(&self.0);}}
        let owned=Owned(dir);
        let path=owned.0.join("authored.ass");
        let script=format!("{}Dialogue: 0,0:00:00.00,0:00:02.00,Default,,0,0,0,,{{\\an5\\pos(320,180)}}Sample\nDialogue: 0,0:00:02.00,0:00:04.00,Larger,,0,0,0,,{{\\an5\\pos(320,180)}}Sample\n",
            crate::native::ass::tests::HEADER);
        std::fs::write(&path,script).unwrap();
        let mut input=ffmpeg::format::input(&path).unwrap();
        let mut track=Subtitle::new(input.streams().best(ffmpeg::media::Type::Subtitle).unwrap()).unwrap();
        for (_,packet) in input.packets(){track.feed(&packet,0.,(640,360)).unwrap();}
        assert!(track.has_ass(),"native FFmpeg ASS header required");
        assert_eq!(track.ass_count,2);
        let viewport=(640,360,1.);
        let (plain,bitmap)=track.projected(1.,viewport,ViewportReceipt::default(),1.,false,true,true,"",&input);
        assert!(plain.is_none());let default=bitmap.expect("authored default");
        let (plain,bitmap)=track.projected(1.,viewport,ViewportReceipt::default(),1.5,false,true,true,"",&input);
        assert!(plain.is_none());let scaled=bitmap.expect("paused scale");
        assert!(scaled.width>default.width*13/10);assert_ne!(scaled.id,default.id);
        let (plain,bitmap)=track.projected(3.,viewport,ViewportReceipt::default(),1.5,false,true,true,"",&input);
        assert!(plain.is_none());assert!(bitmap.unwrap().width>scaled.width*14/10);
        let (plain,bitmap)=track.projected(1.,viewport,ViewportReceipt::default(),1.5,true,true,true,"",&input);
        assert_eq!(plain.as_deref(),Some("Sample"));assert!(bitmap.is_none(),"explicit player style is plain text");
        let shown=plain.unwrap();
        for _ in 0..64 {
            let (text,bitmap)=track.projected(1.,viewport,ViewportReceipt::default(),1.5,true,true,false,&shown,&input);
            assert!(text.is_none()&&bitmap.is_none(),"stable forced-style cue must not allocate a text replacement");
        }
        let (plain,bitmap)=track.projected(1.,viewport,ViewportReceipt::default(),1.5,true,false,true,&shown,&input);
        assert_eq!(plain.as_deref(),Some(""));assert!(bitmap.is_none(),"hidden forced-style ASS must retire text");
        let (plain,bitmap)=track.projected(1.,viewport,ViewportReceipt::default(),1.5,true,true,true,"",&input);
        assert_eq!(plain.as_deref(),Some("Sample"));assert!(bitmap.is_none(),"visible forced style restores exact text");
        let (plain,bitmap)=track.projected(1.,viewport,ViewportReceipt::default(),1.5,false,false,true,"",&input);
        assert!(plain.is_none()&&bitmap.is_none(),"no hidden native raster");
        let (plain,bitmap)=track.projected(1.,viewport,ViewportReceipt::default(),1.5,false,true,true,"",&input);
        assert!(plain.is_none()&&bitmap.is_some(),"paused visibility restores authored style");
        // The same real FFmpeg-authored cue at a paused timestamp. The
        // viewport-only height change is entirely letterbox space.
        let demand=ViewportDemand::default();
        let source=(3840,2160,1.);
        assert!(demand.update(320,180));let one=demand.receipt();demand.consume_wake();
        let first=track.projected(1.,source,one,1.5,false,true,false,"",&input).1.unwrap();
        let bitmaps:Bitmaps=Default::default();
        let(mut shown_id,mut shown_viewport)=(0,0);
        publish_subtitle_bitmap(&bitmaps,&mut shown_id,&mut shown_viewport,&demand,Some(first.clone()));
        assert_eq!((shown_id,shown_viewport),(first.id,one.raw()));
        assert!(demand.update(320,240));let two=demand.receipt();demand.consume_wake();
        assert!(!first.viewport_current(&demand));
        let second=track.projected(1.,source,two,1.5,false,true,false,"",&input).1.unwrap();
        assert!(Arc::ptr_eq(&first,&second),"letterbox-only resize allocated new pixels");
        assert!(second.viewport_current(&demand));
        publish_subtitle_bitmap(&bitmaps,&mut shown_id,&mut shown_viewport,&demand,Some(second.clone()));
        assert_eq!((shown_id,shown_viewport),(first.id,two.raw()),"same pixel id still has exact new receipt");
        assert!(demand.update(640,360));let three=demand.receipt();demand.consume_wake();
        let third=track.projected(1.,source,three,1.5,false,true,false,"",&input).1.unwrap();
        assert!(third.rgba.len()>first.rgba.len()*3);
        assert!(demand.update(400,225));let four=demand.receipt();demand.consume_wake();
        publish_subtitle_bitmap(&bitmaps,&mut shown_id,&mut shown_viewport,&demand,Some(third.clone()));
        assert_eq!((shown_id,shown_viewport),(first.id,two.raw()),"superseded result published");
        assert!(Arc::ptr_eq(bitmaps.lock().unwrap().as_ref().unwrap(),&first));
        let fourth=track.projected(1.,source,four,1.5,false,true,false,"",&input).1.unwrap();
        publish_subtitle_bitmap(&bitmaps,&mut shown_id,&mut shown_viewport,&demand,Some(fourth.clone()));
        assert_eq!((shown_id,shown_viewport),(fourth.id,four.raw()));
        assert!(Arc::ptr_eq(bitmaps.lock().unwrap().as_ref().unwrap(),&fourth));
        // A native ASS frame can coexist with already-decoded plain text.
        // The delta must not remove that plain cue or duplicate styled text.
        track.cues.push_back(Cue { at:0.,until:2.,text:"Plain é😀".into(),bitmap:None,
            ass_events:Vec::new(),ass_animated:false,seek_stamp:None,seek_carried:false });
        let (plain,mixed)=track.projected(1.,source,four,1.5,false,true,false,"",&input);
        assert_eq!(plain.as_deref(),Some("Plain é😀"));assert!(mixed.is_some());
        let plain=plain.unwrap();
        let (stable,mixed)=track.projected(1.,source,four,1.5,false,true,false,&plain,&input);
        assert!(stable.is_none()&&mixed.is_some());
        let (forced,bitmap)=track.projected(1.,source,four,1.5,true,true,false,&plain,&input);
        assert_eq!(forced.as_deref(),Some("Sample\nPlain é😀"));assert!(bitmap.is_none());
        let (native,bitmap)=track.projected(1.,source,four,1.5,false,true,false,forced.as_deref().unwrap(),&input);
        assert_eq!(native.as_deref(),Some("Plain é😀"));assert!(bitmap.is_some());
        track.reset();
        assert_eq!(track.ass_count,0);assert_eq!(track.ass_bytes,0);
        assert!(track.projected(1.,viewport,ViewportReceipt::default(),1.5,false,true,true,"",&input).1.is_none());
    }

    #[test]
    fn same_local_ass_seek_retains_spanning_without_duplicate_replay() {
        ffmpeg::init().unwrap();
        static NEXT:AtomicU64=AtomicU64::new(0);
        let path=std::env::temp_dir().join(format!("myvid-ass-warm-seek-{}-{}.ass",
            std::process::id(),NEXT.fetch_add(1,Ordering::Relaxed)));
        struct Owned(std::path::PathBuf);
        impl Drop for Owned{fn drop(&mut self){let _=std::fs::remove_file(&self.0);}}
        let owned=Owned(path);
        let script=format!("{}Dialogue: 0,0:00:00.00,0:00:02.00,Default,,0,0,0,,Sample\nDialogue: 0,0:00:02.00,0:00:04.00,Larger,,0,0,0,,Other\n",
            crate::native::ass::tests::HEADER);
        std::fs::write(&owned.0,script).unwrap();
        let mut input=ffmpeg::format::input(&owned.0).unwrap();
        let mut track=Subtitle::new(input.streams().best(ffmpeg::media::Type::Subtitle).unwrap()).unwrap();
        let mut packets:Vec<_>=input.packets().map(|(_,packet)|packet).collect();
        assert_eq!(packets.len(),2);
        // Exact synthetic packet stamps exercise the identity boundary
        // even if the raw ASS demuxer reports unknown byte positions. The
        // native MKV regression separately uses actual FFmpeg positions.
        packets[0].set_position(101);packets[1].set_position(203);
        for packet in &packets{track.feed(packet,0.,(640,360)).unwrap();}
        let viewport=(640,360,1.);
        let before=track.projected(1.,viewport,ViewportReceipt::default(),1.,false,true,true,"",&input).1.unwrap();
        let ptr=track.cues[0].ass_events[0].as_ptr();
        let revision=track.ass_revision;
        let allocations=crate::test_alloc::measure(||track.reset_for_seek(Some(1.)));
        assert_eq!(&allocations[..2],&[0,0],"carry moves existing event bytes without allocation/reallocation");
        assert!(allocations[2]>0,"nonspanning retained data is actually released");
        assert_eq!(track.retained_ass,1);assert_eq!(track.ass_count,1);
        assert!(track.ass_bitmap.is_none()&&track.ass_active==0&&track.ass_revision!=revision);
        assert_eq!(track.cues[0].ass_events[0].as_ptr(),ptr);
        let after=track.projected(1.,viewport,ViewportReceipt::default(),1.,false,true,true,"",&input).1.unwrap();
        assert_eq!((after.width,after.height,after.rect,after.rgba.as_slice()),(before.width,before.height,before.rect,before.rgba.as_slice()));
        let bytes=track.ass_bytes;let revision=track.ass_revision;
        track.feed(&packets[0],0.,(640,360)).unwrap();
        assert_eq!((track.retained_ass,track.ass_count,track.ass_bytes,track.ass_revision),(1,1,bytes,revision));
        // A different packet with the same PTS is not a replay.
        let mut distinct=packets[0].clone();distinct.set_position(102);
        track.feed(&distinct,0.,(640,360)).unwrap();
        assert_eq!(track.ass_count,2);
        // Same source position/PTS/duration but changed decoded data
        // replaces the old carry rather than retaining stale text.
        let mut changed=packets[1].clone();
        changed.set_position(101);changed.set_pts(packets[0].pts());changed.set_duration(packets[0].duration());
        track.feed(&changed,0.,(640,360)).unwrap();
        assert_eq!(track.retained_ass,0);
        assert_eq!(track.ass_count,2);
        assert!(track.cues.iter().all(|c|!c.seek_carried));
        assert!(track.cues.iter().any(|c|c.text.contains("Other")));
        // Exact end boundary is no longer active and source/track reset
        // drops every event, with no stale raster or retained count.
        track.reset_for_seek(Some(2.));assert_eq!(track.retained_ass,0);assert_eq!(track.ass_count,0);
        let mut unknown=packets[0].clone();unknown.set_position(-1);
        track.feed(&unknown,0.,(640,360)).unwrap();
        assert_eq!(track.ass_count,1);
        track.reset_for_seek(Some(1.));assert_eq!(track.ass_count,0);
        track.feed(&packets[0],0.,(640,360)).unwrap();
        track.reset_for_seek(Some(f64::NAN));assert_eq!(track.ass_count,0);
        track.feed(&packets[0],0.,(640,360)).unwrap();
        track.reset();assert_eq!(track.retained_ass,0);assert_eq!(track.ass_count,0);assert_eq!(track.ass_bytes,0);
        assert!(track.projected(1.,viewport,ViewportReceipt::default(),1.,false,true,true,"",&input).1.is_none());
        // Replay may start before the carried active cue. Keep ordered
        // eviction/pruning despite the demux return order.
        track.feed(&packets[1],0.,(640,360)).unwrap();
        track.reset_for_seek(Some(3.));assert_eq!(track.retained_ass,1);
        track.feed(&packets[0],0.,(640,360)).unwrap();
        assert!(track.cues[0].at<track.cues[1].at);
        track.drop_front();assert_eq!(track.retained_ass,1);
        track.drop_front();assert_eq!(track.retained_ass,0);assert_eq!(track.ass_count,0);assert_eq!(track.ass_bytes,0);
        // Nonpositive durations can be native fallback, never known span.
        for duration in [0,-1] {
            let mut p=packets[0].clone();p.set_duration(duration);
            assert!(AssPacketStamp::from_packet(&p).is_none());
            track.feed(&p,0.,(640,360)).unwrap();
            track.reset_for_seek(Some(1.));assert_eq!(track.retained_ass,0);
        }
        // Real FFmpeg decode of replacement payloads with an identical
        // valid demux stamp. An empty packet may be no cue or a tolerated
        // invalid packet, but must never retain the stale authored cue.
        // Over-limit ReadOrder is valid plain text but invalid authored
        // metadata, so the actual decoder must admit only its plain text.
        for (payload,plain) in [(b"".as_slice(),false),
            (b"2000000,0,Default,,0,0,0,,Plain replacement".as_slice(),true)]{
            track.reset();
            track.feed(&packets[0],0.,(640,360)).unwrap();
            let mut other=packets[0].clone();other.set_position(104);
            track.feed(&other,0.,(640,360)).unwrap();
            track.reset_for_seek(Some(1.));assert_eq!(track.retained_ass,2);
            let mut replacement=if payload.is_empty(){ffmpeg::Packet::new(0)}else{ffmpeg::Packet::copy(payload)};
            replacement.set_position(101);replacement.set_pts(packets[0].pts());
            replacement.set_dts(packets[0].dts());replacement.set_duration(packets[0].duration());
            let stamp=AssPacketStamp::from_packet(&replacement);
            assert_eq!(stamp,AssPacketStamp::from_packet(&packets[0]));
            let dropped=track.feed(&replacement,0.,(640,360)).unwrap();
            assert_eq!(track.retained_ass,1);assert_eq!(track.ass_count,1);
            assert!(track.carried_for_stamp(stamp).is_none());
            assert_eq!(track.cues.iter().any(|c|c.text=="Plain replacement"),plain);
            assert!(!plain||!dropped,"real plain replacement is not a corrupted cue");
        }
        // Exercise the actual shared post-decode admission path, using
        // deliberately exact outcomes that FFmpeg can produce (the native
        // MKV test separately verifies actual authored decoding).
        for outcome in 0..3{
            track.reset();
            track.feed(&packets[0],0.,(640,360)).unwrap();
            let mut other=packets[0].clone();other.set_position(104);
            track.feed(&other,0.,(640,360)).unwrap();
            track.reset_for_seek(Some(1.));assert_eq!(track.retained_ass,2);
            let stamp=AssPacketStamp::from_packet(&packets[0]);
            let index=track.carried_for_stamp(stamp);assert!(index.is_some());
            let result=match outcome{
                0=>Ok(None),
                1=>Ok(Some(SubtitleCue{start:0.,end:2.,text:"Plain replacement".into(),
                    bitmaps:Vec::new(),ass_events:Vec::new()})),
                _=>Err(ffmpeg::Error::InvalidData),
            };
            assert_eq!(track.admit_decoded(result,stamp,index,0.,(640,360)).unwrap(),outcome==2);
            assert_eq!(track.retained_ass,1);assert_eq!(track.ass_count,1);
            assert!(track.cues.iter().any(|c|c.seek_stamp==AssPacketStamp::from_packet(&other)));
            assert!(track.carried_for_stamp(stamp).is_none());
            assert_eq!(track.consecutive_bad_captions,u8::from(outcome==2));
            assert_eq!(track.cues.iter().any(|c|c.text=="Plain replacement"),outcome==1);
        }
        // A new selected/source track has no inherited cue ownership.
        let fresh=Subtitle::new(input.streams().best(ffmpeg::media::Type::Subtitle).unwrap()).unwrap();
        assert_eq!(fresh.retained_ass,0);assert_eq!(fresh.ass_count,0);assert!(fresh.cues.is_empty());
    }

    #[test]
    fn paused_visibility_retires_and_restores_plain_text_and_bitmap_projection() {
        ffmpeg::init().unwrap();
        let path=std::env::temp_dir().join(format!("myvid-hidden-caption-{}.srt",std::process::id()));
        struct Owned(std::path::PathBuf);
        impl Drop for Owned {fn drop(&mut self){let _=std::fs::remove_file(&self.0);}}
        use std::io::Write;
        let mut fixture=std::fs::OpenOptions::new().write(true).create_new(true).open(&path).unwrap();
        let _owned=Owned(path.clone());
        fixture.write_all(b"1\n00:00:00,000 --> 00:00:02,000\nFirst cue\n\n2\n00:00:02,000 --> 00:00:04,000\nSecond cue\n\n").unwrap();
        drop(fixture);
        let mut input=ffmpeg::format::input(&path).unwrap();
        let mut track=Subtitle::new(input.streams().best(ffmpeg::media::Type::Subtitle).unwrap()).unwrap();
        assert!(!track.has_ass());
        for (_,packet) in input.packets(){track.feed(&packet,0.,(640,360)).unwrap();}
        assert_eq!(track.cues.len(),2);
        // A decoder-produced bitmap is represented by this same Arc in a
        // cue irrespective of PGS/DVD codec. Inject tiny synthetic already
        // decoded pictures to test projection ownership, not a decoder.
        let picture=|value| Arc::new(BitmapCue {
            id:BITMAP_ID.fetch_add(1,Ordering::Relaxed).wrapping_add(1),
            width:1,height:1,rect:[0.25,0.25,0.1,0.1],rgba:vec![value,0,0,255],authored_viewport:None,
        });
        let first=picture(42);let second=picture(99);
        track.cues[0].bitmap=Some(first.clone());track.cues[1].bitmap=Some(second.clone());
        track.bitmap_bytes=8;
        let pane=Arc::new(AtomicBool::new(true));
        let bitmaps:Bitmaps=Default::default();
        let mut p=Playback::new(Default::default(),bitmaps.clone(),Default::default(),
            Default::default(),Default::default(),Default::default(),pane.clone());
        // A paused actor already owns the decoded subtitle track; no video,
        // audio sink, clock advancement, demux or seek is needed in this test.
        p.file=Some(File {
            input,duration:4.,start:0.,regular_local:true,regular_local_mov:false,progressive_mov:false,
            indexed_container:false,cache_observations:None,video:None,audio:None,subtitle:Some(track),
            external_audio:None,external_subtitle:None,tracks:Default::default(),pending:None,
            deferred_audio:VecDeque::new(),deferred_audio_bytes:0,hls_interleave:false,
            deferred_video:VecDeque::new(),deferred_video_bytes:0,deferred_video_peak_bytes:0,
            deferred_video_peak_packets:0,eof:false,title:String::new(),title_is_metadata:false,
        });
        p.paused=true;p.anchor=(Instant::now(),1.0);
        p.refresh_subtitle_projection(true);
        assert_eq!(p.subtitle,"First cue");
        assert!(bitmaps.lock().unwrap().as_ref().is_some_and(|b|Arc::ptr_eq(b,&first)));
        assert_eq!(Arc::strong_count(&first),3,"cue, fixture and visual publication");
        let published=p.subtitle.as_ptr();
        let allocations=crate::test_alloc::measure(|| {
            for _ in 0..64 {
                p.refresh_subtitle_projection(false);
                assert_eq!(p.subtitle,"First cue");
                assert_eq!(p.subtitle.as_ptr(),published,"unchanged actual projection must retain its allocation");
                assert!(bitmaps.lock().unwrap().as_ref().is_some_and(|b|Arc::ptr_eq(b,&first)));
            }
        });
        assert_eq!(allocations,[0,0,0]);
        eprintln!("SUBTITLE_STABLE_ACTOR_ALLOCATIONS {allocations:?}");
        let (epoch,present,serial,seeks)=(p.epoch,p.present_epoch,p.serial,p.seek_count);
        // An actor with no actual visibility receipt (including headless
        // clients) still projects even when the renderer flag is false.
        pane.store(false,Ordering::Release);p.sync_visibility();
        assert_eq!(p.subtitle,"First cue");assert_eq!(Arc::strong_count(&first),3);
        p.note_visibility();p.sync_visibility();
        assert!(p.subtitle.is_empty()&&bitmaps.lock().unwrap().is_none());
        assert_eq!(p.shown_bitmap,0);
        assert_eq!(Arc::strong_count(&first),2,"hidden publication released, cue preserved");
        p.refresh_subtitle_projection(false);
        assert!(p.subtitle.is_empty()&&bitmaps.lock().unwrap().is_none());
        pane.store(true,Ordering::Release);p.sync_visibility();
        assert_eq!(p.subtitle,"First cue");
        assert!(bitmaps.lock().unwrap().as_ref().is_some_and(|b|Arc::ptr_eq(b,&first)));
        assert_eq!(Arc::strong_count(&first),3);
        pane.store(false,Ordering::Release);p.sync_visibility();
        // A delay changed while paused/hidden must restore the cue at the
        // new projected time, without consuming packets or changing epoch.
        p.controls.insert("sub-delay".into(),"-2".into());p.refresh_subtitle_projection(true);
        assert!(p.subtitle.is_empty()&&bitmaps.lock().unwrap().is_none());
        pane.store(true,Ordering::Release);p.sync_visibility();
        assert_eq!(p.subtitle,"Second cue");
        assert!(bitmaps.lock().unwrap().as_ref().is_some_and(|b|Arc::ptr_eq(b,&second)));
        assert_eq!(Arc::strong_count(&first),2);assert_eq!(Arc::strong_count(&second),3);
        assert!(p.paused&&p.position()==1.0);
        assert_eq!((p.epoch,p.present_epoch,p.serial,p.seek_count),(epoch,present,serial,seeks));
        let retained=p.file.as_ref().unwrap().subtitle.as_ref().unwrap();
        assert_eq!(retained.cues.len(),2);assert_eq!(retained.bitmap_bytes,8);
    }
}


#[cfg(test)]
#[test]
fn presentation_queue_never_allocates_on_first_publish_or_reselection() {
    for one_frame_probe in [false, true] {
        let mut queue = FrameQueue { one_frame_probe, ..Default::default() };
        let [a, b, c] = [1., 2., 3.].map(|pts| PresentedFrame {
            epoch: 1, pts, sample_aspect: 1., frame: ffmpeg::frame::Video::empty(),
        });
        let calls = crate::test_alloc::measure(|| {
            assert!(queue.submit(a).is_none());
            assert_eq!(queue.submit(b).map(|f| f.pts), one_frame_probe.then_some(1.));
            let retired = queue.park_latest(Some(c), 1);
            assert_eq!(retired.iter().flatten().count(), queue.limit());
            assert_eq!(queue.take().unwrap().pts, 3.);
            assert!(!queue.is_some());
        });
        assert_eq!(calls, [0, 0, 0]);
    }
}

#[cfg(test)]
#[test]
fn queue_eviction_and_invalidation_transfer_exact_surfaces() {
    let frame=|epoch,pts|PresentedFrame{epoch,pts,sample_aspect:1.0,frame:ffmpeg::frame::Video::empty()};
    let mut queue=FrameQueue::default();
    assert!(queue.submit(frame(1,1.0)).is_none());
    assert!(queue.submit(frame(1,2.0)).is_none());
    let old=queue.submit(frame(1,3.0)).unwrap();
    assert_eq!((old.epoch,old.pts),(1,1.0));
    assert_eq!(queue.memory_counts(),(2,2));
    let [first,second]=queue.clear();
    assert_eq!(first.unwrap().pts,2.0);
    assert_eq!(second.unwrap().pts,3.0);
    assert_eq!(queue.memory_counts(),(0,2));
    assert_eq!(queue.invalidated,2);
    assert_eq!(queue.dequeued,0);
    assert!(queue.submit(frame(2,4.0)).is_none());
    assert_eq!(queue.take().unwrap().pts,4.0);
}

#[cfg(test)]
#[test]
fn visible_frame_notification_follows_unlock_and_hidden_parking_is_silent() {
    use std::io::{Read,ErrorKind};
    let frame=|pts|PresentedFrame{epoch:1,pts,sample_aspect:1.0,frame:ffmpeg::frame::Video::empty()};
    let frames:Frames=Default::default();
    let (reader,writer)=crate::readiness_pair();
    let(mut reader,mut writer)=(reader.unwrap(),writer.unwrap());
    let mut initial=frames.lock().unwrap();
    assert!(initial.submit(frame(1.0)).is_none());
    assert!(initial.submit(frame(2.0)).is_none());
    let evicted=crate::frame_publication::publish_then_wake(initial,
        |queue|queue.submit(frame(3.0)),||{
            let queue=frames.try_lock().expect("notification must follow queue unlock");
            assert_eq!(queue.due.iter().flatten().map(|f|f.pts).collect::<Vec<_>>(),vec![2.0,3.0]);
            drop(queue);
            crate::signal_readiness(&mut writer);
        }).unwrap();
    let mut byte=[0];
    assert_eq!(reader.read(&mut byte).unwrap(),1);
    assert_eq!(byte,[1]);
    assert_eq!(evicted.pts,1.0);
    drop(evicted);
    let mut hidden=frames.lock().unwrap();
    let retired=hidden.park_latest(Some(frame(4.0)),1);
    drop(hidden);drop(retired);
    assert_eq!(reader.read(&mut byte).unwrap_err().kind(),ErrorKind::WouldBlock);
    assert_eq!(frames.lock().unwrap().take().unwrap().pts,4.0);
}

#[cfg(test)]
mod own_cache_io_tests {
    use super::*;
    use std::{
        io::{Read,Write},
        net::{TcpListener,TcpStream},
        sync::mpsc,
        thread,
    };

    // A tiny, anonymous YUV4MPEG2 source: no file, audio,
    // user media or external network. Unique pixel bytes per frame
    // detect loss, duplication and generation-crossed range splicing.
    const WIDTH:usize=64;
    const HEIGHT:usize=64;
    const FRAME_BYTES:usize=WIDTH*HEIGHT*3/2;
    const PREFIX:usize=64;
    const FRAMES:usize=128;
    const HEADER:&[u8]=b"YUV4MPEG2 W64 H64 F25:1 Ip A1:1 C420jpeg\n";
    fn frame_value(index:usize)->u8{(32+index) as u8}

    #[derive(Clone,Copy,Debug,PartialEq,Eq)]
    enum End{Resume,Terminal,Revision,Seek}
    #[derive(Debug)]
    struct ReadResult{frames:usize,terminal:ffmpeg::Error,longest:Duration}

    fn accept_origin(listener:&TcpListener)->TcpStream{
        listener.set_nonblocking(true).unwrap();
        let deadline=Instant::now()+Duration::from_secs(8);
        loop{
            match listener.accept(){
                Ok((stream,addr))=>{assert!(addr.ip().is_loopback());return stream;},
                Err(e) if e.kind()==std::io::ErrorKind::WouldBlock&&Instant::now()<deadline=>thread::sleep(Duration::from_millis(5)),
                Err(e)=>panic!("synthetic origin accept: {e}"),
            }
        }
    }
    fn serve_origin(listener:TcpListener,end:End,release:mpsc::Receiver<()>){
        let mut stream=accept_origin(&listener);
        stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        stream.set_write_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut request=Vec::new();
        while !request.ends_with(b"\r\n\r\n"){
            assert!(request.len()<16384);
            let mut b=[0];stream.read_exact(&mut b).unwrap();request.push(b[0]);
        }
        assert!(request.starts_with(b"GET /silent-cache.y4m HTTP/"));
        // No ETag: a deliberately truncated terminal fixture must not
        // retry against an unverified representation. For the successful
        // fixture the same admitted origin/socket survives the hiatus.
        let length=HEADER.len()+FRAMES*(6+FRAME_BYTES);
        write!(stream,"HTTP/1.1 200 OK\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n").unwrap();
        stream.write_all(HEADER).unwrap();
        let write_frames=|stream:&mut TcpStream,first:usize,last:usize|{
            let mut pixels=[0u8;FRAME_BYTES];
            for i in first..last{
                pixels.fill(frame_value(i));
                stream.write_all(b"FRAME\n").unwrap();
                stream.write_all(&pixels).unwrap();
            }
        };
        write_frames(&mut stream,0,PREFIX);
        if end==End::Resume{
            thread::sleep(Duration::from_millis(6500));
            write_frames(&mut stream,PREFIX,FRAMES);
        }else{
            // Always bound the fixture even if the interrupt is broken.
            // The main test asserts cancellation/EOF before releasing an
            // interrupted origin; only Terminal explicitly requests close.
            let _=release.recv_timeout(Duration::from_secs(10));
        }
    }

    fn read_route(path:&str,revision:&Arc<AtomicU64>,seek:&Arc<SeekControl>,
                  seen:mpsc::Sender<()>,result:mpsc::Sender<ReadResult>){
        ffmpeg::init().unwrap();
        let _io=seek.enable_io();
        let before=Instant::now();
        let mut input=open_input(path,false,revision,1,seek).expect("open admitted silent source");
        let mut longest=before.elapsed();
        let stream = input.streams().best(ffmpeg::media::Type::Video).unwrap();
        assert_eq!(stream.parameters().id(), ffmpeg::codec::Id::RAWVIDEO);
        let mut video = Video::new(stream, "software").unwrap();
        let mut header = None;
        let mut frames=0;
        let terminal=loop{
            let before=Instant::now();
            let mut packet=ffmpeg::Packet::empty();
            let (read,interrupted)=read_pack(&mut packet,&mut input,seek);
            assert!(!interrupted,"no pause command in this fixture");
            longest=longest.max(before.elapsed());
            match read{
                Ok(())=>{
                    assert!(frames<FRAMES);
                    let data=packet.data().expect("raw synthetic frame");
                    assert_eq!(data.len(),FRAME_BYTES);
                    assert!(data.iter().all(|&b|b==frame_value(frames)),"exact frame bytes/order at {frames}");
                    // Exercise the production receive/discard path through
                    // the actual cache hiatus and interrupted seek reads.
                    video.decoder.send_packet(&packet).unwrap();
                    assert!(video.receive(0.).unwrap());
                    let (frame, pts) = video.next.as_ref().unwrap();
                    assert!((*pts - frames as f64 / 25.).abs() < 1e-6);
                    for plane in 0..3 {
                        let side = if plane == 0 { WIDTH } else { WIDTH / 2 };
                        for row in frame.data(plane).chunks(frame.stride(plane)).take(side) {
                            assert!(row[..side].iter().all(|&v| v == frame_value(frames)));
                        }
                    }
                    let ptr = unsafe { frame.as_ptr() };
                    assert_eq!(*header.get_or_insert(ptr), ptr);
                    video.discard_next();
                    let scratch = video.receive_scratch.as_ref().unwrap();
                    unsafe {
                        assert_eq!(scratch.as_ptr(), ptr);
                        assert!(scratch.is_empty() && (*ptr).buf.iter().all(|p| p.is_null()));
                        assert!((*ptr).hw_frames_ctx.is_null());
                    }
                    frames+=1;
                    if frames==PREFIX-8{seen.send(()).unwrap();}
                },
                Err(e)=>break e,
            }
        };
        drop(input);
        result.send(ReadResult{frames,terminal,longest}).unwrap();
    }

    fn scenario(end:End){
        let listener=TcpListener::bind("127.0.0.1:0").unwrap();
        let url=format!("http://{}/silent-cache.y4m",listener.local_addr().unwrap());
        let route=crate::transport::progressive_ram(url.clone()).unwrap();
        assert!(owns_cache_read_policy(&route.url,false));
        assert!(!owns_cache_read_policy(&route.url,true),"direct/adaptive policy unchanged");
        assert!(!owns_cache_read_policy(&url,false),"arbitrary loopback is not owned");
        assert!(!owns_cache_read_policy(&format!("{}/lookalike",route.url),false));
        let revision=Arc::new(AtomicU64::new(1));
        let seek=Arc::new(SeekControl::default());seek.begin_row(1,1);
        let (release,hold)=mpsc::channel();
        let (seen,first)=mpsc::channel();
        let (result,done)=mpsc::channel();
        thread::scope(|scope|{
            scope.spawn(move||serve_origin(listener,end,hold));
            scope.spawn(||read_route(&route.url,&revision,&seek,seen,result));
            first.recv_timeout(Duration::from_secs(9)).expect("decoder reached prefix before hiatus");
            let generation=route.test_reader_generation();
            assert!(generation>0);
            match end{
                End::Resume=>{},
                End::Terminal=>{release.send(()).unwrap();},
                End::Revision|End::Seek=>{
                    // Give the reader time to drain its eight remaining
                    // raw packets and actually block in loopback AVIO.
                    thread::sleep(Duration::from_millis(250));
                    if end==End::Revision{revision.store(2,Ordering::Release);}
                    else{assert!(seek.offer(1,1,1.0,"absolute",0.0,5.12,||{}).is_some());}
                },
            }
            let report=done.recv_timeout(if end==End::Resume{Duration::from_secs(9)}else{Duration::from_secs(3)})
                .expect("own reader terminal/cancel must complete before origin hold expires");
            assert_eq!(route.test_reader_generation(),generation,"no autonomous FFmpeg reconnection");
            match end{
                End::Resume=>{
                    assert_eq!(report.frames,FRAMES);
                    assert_eq!(report.terminal,ffmpeg::Error::Eof);
                    assert!(report.longest>=Duration::from_millis(5200),"actual >5s blocked read/open");
                },
                End::Terminal=>{
                    assert_eq!(report.frames,PREFIX,"truncated entity must not fabricate tail");
                    assert!(matches!(route.transfer_health(),Some("restart-required")),"producer published terminal failure");
                },
                End::Revision|End::Seek=>{
                    assert_eq!(report.frames,PREFIX,"cancel only once prefix drained");
                    assert_eq!(report.terminal,ffmpeg::Error::Exit);
                    // Origin stays alive until the asynchronous reader exit.
                    release.send(()).unwrap();
                },
            }
        });
        drop(route);
    }

    #[test]
    fn owned_cache_survives_origin_hiatus_beyond_ffmpeg_timeout(){scenario(End::Resume);}
    #[test]
    fn owned_cache_terminal_failure_closes_reader(){scenario(End::Terminal);}
    #[test]
    fn owned_cache_revision_and_seek_interrupt_blocked_reader(){
        scenario(End::Revision);scenario(End::Seek);
    }
}
