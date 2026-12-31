#[cfg(test)]
mod test_alloc;
mod ui_subsearch;
mod ui_snapshot;
mod ui_presentation;
mod ui_model;
mod ui_controls;
mod adapter_notices;
mod lazy_resolution;
mod cache_view;
mod cache_time;
mod bookmarks;
mod cuda_gl;
mod native;
mod native_bridge;
#[cfg(any(test, feature = "qa"))]
mod video_memory;
mod playback;
mod frame_publication;
mod render_fallback;
mod seek_control;
mod snapshot;
mod transport;
mod subtitles;
mod subtitle_config;
use playback::{Bitmaps, Frames, Playback};
use snapshot::{Snapshot, PropertySink, PropertyWriter, RetiredSnapshot, publish_snapshot};
use seek_control::SeekControl;
use serde_json::Value;
use std::{
    ffi::{c_char, c_int, c_void, CStr, CString},
    io::{Read, Write},
    os::{fd::AsRawFd, unix::net::UnixStream},
    ptr,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender, SyncSender},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
fn cs(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap()
}
fn input(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}
struct TempLease(std::path::PathBuf);
impl Drop for TempLease {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
struct Adapter {
    streams: std::sync::Arc<std::sync::Mutex<Vec<transport::Progressive>>>,
    epoch: u64,
    rx: Receiver<String>,
    requests: Sender<(Vec<String>, bool)>,
    outstanding: usize,
    _temp: Arc<TempLease>,
    cancelled: Arc<AtomicBool>,
}
impl Adapter {
    fn can_park(&self) -> bool {
        // Local files, completed extracted archives and direct manifests
        // have no asynchronous byte-cache telemetry to poll.
        self.outstanding == 0 && self.streams.try_lock().is_ok_and(|streams| streams.is_empty())
    }
}
impl Drop for Adapter {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        self.streams.lock().unwrap().clear();
    }
}
struct LazyJob {
    worker: lazy_resolution::ResolutionWorker,
    materialized: bool,
    preview: Option<String>,
    preview_demand_released: bool,
    preview_revoked: bool,
}
// A user-authorized replacement manifest is resolved off the actor. The
// receipt owns cancellation and is never reusable by another row/source.
struct AdaptiveRestart {
    epoch: u64,
    serial: u64,
    old: String,
    origin: String,
    target: f64,
    cancelled: Arc<AtomicBool>,
}
impl AdaptiveRestart {
    fn current(&self, engine: &Playback)->bool{
        engine.source_current() && engine.source_epoch()==self.epoch
            && engine.serial==self.serial && engine.current_entry_path()==Some(self.old.as_str())
    }
}
impl Drop for AdaptiveRestart {
    fn drop(&mut self){self.cancelled.store(true,Ordering::Release);}
}
struct Player {
    engine: Playback,
    adaptive_restart: Option<AdaptiveRestart>,
    lazy_mode: bool,
    lazy_jobs: Vec<LazyJob>,
    lazy_leases: Vec<Arc<TempLease>>,
    adapter: Option<Adapter>,
    status: String,
    pending: Vec<String>,
    queued_sources: std::collections::HashSet<String>,
    row_roots: std::collections::HashMap<String,String>,
    provisional: std::collections::HashMap<String, u64>,
    names: std::collections::HashMap<String, String>,
    subtitles: std::collections::HashMap<String, Vec<String>>,
    loaded_subs: std::collections::HashSet<String>,
    loaded_path: String,
    cache_view: cache_view::CacheView,
}
enum Work {
    Open(Vec<String>, bool, u64),
    Enqueue(Vec<String>, bool, u64),
    Restart{epoch:u64,serial:u64,target:f64,reply:mpsc::Sender<Work>},
    AdaptiveRestartResolved{receipt:Arc<AtomicBool>,result:Result<transport::Progressive,String>},
    Command(String, String, String, Option<u64>),
    Loaded(u64),
    SubtitleAttach { path: String, serial: u64, epoch: u64 },
    Pause { source: u64, ticket: u64, paused: bool },
    SeekWake,
    Visibility,
    SubtitleViewport,
    Stop,
}
struct Frontend {
    frames: Frames,
    bitmaps: Bitmaps,
    present_revision: Arc<AtomicU64>,
    presented_revision: Arc<AtomicU64>,
    visible_renderer: Arc<AtomicBool>,
    subtitle_viewport: Arc<native::ass::ViewportDemand>,
    revision: Arc<AtomicU64>,
    shutdown: Arc<AtomicBool>,
    seeks: Arc<SeekControl>,
    force_rgba: Arc<render_fallback::RenderFallback>,
    tx: Sender<Work>,
    snapshot: Arc<Mutex<Snapshot>>,
    worker: Option<thread::JoinHandle<()>>,
    display_events: Option<UnixStream>,
    idle_ui_events: Option<UnixStream>,
}
fn frontend<'a>(p: *mut c_void) -> Option<&'a Frontend> {
    unsafe { p.cast::<Frontend>().as_ref() }
}
fn readiness_pair() -> (Option<UnixStream>, Option<UnixStream>) {
    UnixStream::pair()
        .ok()
        .filter(|(reader, writer)| {
            reader.set_nonblocking(true).is_ok() && writer.set_nonblocking(true).is_ok()
        })
        .map_or((None, None), |(reader, writer)| {
            (Some(reader), Some(writer))
        })
}

fn signal_readiness(writer: &mut UnixStream) {
    // A full nonblocking socket is already readable by its notifier.
    if writer
        .write(&[1])
        .is_err_and(|e| e.kind() == std::io::ErrorKind::Interrupted)
    {
        let _ = writer.write(&[1]);
    }
}

#[no_mangle]
pub extern "C" fn my_new() -> *mut c_void {
    // Keep actionable FFmpeg warnings/errors; routine informational
    // segment-opening messages can reveal complete signed media URLs.
    ffmpeg_next::log::set_level(ffmpeg_next::log::Level::Warning);
    let (tx, rx) = mpsc::channel();
    #[cfg(any(test, feature = "qa"))]
    let (display_events, mut display_waker) = if std::env::var_os("MYVID_HEADLESS_TEST").is_none() {
        readiness_pair()
    } else {
        (None, None)
    };
    #[cfg(not(any(test, feature = "qa")))]
    let (display_events, mut display_waker) = readiness_pair();
    // This readiness belongs to Window, not to the optionally hidden Video.
    let (idle_ui_events, mut idle_ui_waker) = readiness_pair();
    let frames: Frames = Default::default();
    // Same single duplicate as before, but the sole frame producer now
    // owns it and can notify only after releasing the shared queue mutex.
    let frame_waker=display_waker.as_ref().and_then(|w|w.try_clone().ok());
    let bitmaps: Bitmaps = Default::default();
    let out_bitmaps = bitmaps.clone();
    let present_revision = Arc::new(AtomicU64::new(0));
    let out_present_revision = present_revision.clone();
    let presented_revision = Arc::new(AtomicU64::new(0));
    let visible_renderer = Arc::new(AtomicBool::new(false));
    let subtitle_viewport=Arc::new(native::ass::ViewportDemand::default());
    let out_subtitle_viewport=subtitle_viewport.clone();
    let out_presented_revision = presented_revision.clone();
    let out_visible_renderer = visible_renderer.clone();
    let revision = Arc::new(AtomicU64::new(0));
    let seeks = Arc::new(SeekControl::default());
    let out_seeks = seeks.clone();
    let shutdown = Arc::new(AtomicBool::new(false));
    let out_shutdown = shutdown.clone();
    let force_rgba = Arc::new(render_fallback::RenderFallback::default());
    let snapshot = Arc::new(Mutex::new(Snapshot::default()));
    let (out_frames, out_revision, out_rgba, output) = (
        frames.clone(),
        revision.clone(),
        force_rgba.clone(),
        snapshot.clone(),
    );
    let worker = thread::spawn(move || {
        let mut p = Player {
            engine: Playback::new(
                out_frames,
                out_bitmaps,
                out_present_revision,
                out_revision,
                out_rgba,
                out_presented_revision,
                out_visible_renderer,
            ),
            adaptive_restart: None,
            // Production candidates use the common stable-row selection
            // gate. No user/test environment setting is needed to admit it.
            lazy_mode: true,
            lazy_jobs: vec![],
            lazy_leases: vec![],
            adapter: None,
            status: String::new(),
            pending: vec![],
            queued_sources: Default::default(),
            row_roots: Default::default(),
            provisional: Default::default(),
            names: Default::default(),
            subtitles: Default::default(),
            loaded_subs: Default::default(),
            loaded_path: String::new(),
            cache_view: cache_view::CacheView::default(),
        };
        p.engine.set_frame_waker(frame_waker);
        p.engine.use_subtitle_viewport(out_subtitle_viewport.clone());
        p.engine.use_seek_control(out_seeks.clone());
        let mut last_snapshot = Instant::now() - Duration::from_secs(1);
        let mut display_activity = p.engine.display_activity();
        let mut initialized = false;
        let mut pumped_at = Instant::now();
        let mut published_dormant = false;
        // Writer-owned retired snapshot, rebuilt in place while active.
        let mut retired_snapshot = RetiredSnapshot::default();
        #[cfg(test)]
        let mut producer_probe = test_alloc::ProducerProbe::new();
        #[cfg(test)]
        let verify_properties = std::env::var_os("MYVID_TEST_PROPERTY_PARITY").is_some();
        while !out_shutdown.load(Ordering::Acquire) {
            let dormant_before = p.adapter.as_ref().is_none_or(Adapter::can_park) && p.engine.can_park();
            let work = if !initialized || (dormant_before && !published_dormant) {
                // Publish new dormancy before blocking, including after renderer drain.
                rx.recv_timeout(Duration::ZERO)
            } else if dormant_before {
                // No demux/presentation work or out-of-band adapter notices
                // exist. All commands, including seeks and shutdown, wake rx.
                rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
            } else {
                rx.recv_timeout(Duration::from_millis(p.engine.pump_interval(pumped_at)))
            };
            initialized = true;
            let mut subtitle_resize=false;
            let changed = match work {
                Ok(Work::Open(raw, forward, epoch)) => {
                    p.engine.set_epoch(epoch);
                    open_player(&mut p, raw, forward);
                    true
                }
                Ok(Work::Enqueue(raw, forward, epoch)) => {
                    if p.engine.source_epoch() == epoch && p.engine.source_current() {
                        enqueue_player(&mut p, raw, forward);
                    }
                    true
                }
                Ok(Work::Restart{epoch,serial,target,reply}) => {
                    if p.engine.source_epoch()==epoch&&p.engine.serial==serial&&p.engine.source_current(){restart_player(&mut p,target,reply);}
                    true
                }
                Ok(Work::AdaptiveRestartResolved{receipt,result}) => {
                    apply_adaptive_restart(&mut p,receipt,result)
                }
                Ok(Work::Command(a, b, c, epoch)) => {
                    if let Some(epoch) = epoch {
                        p.engine.set_epoch(epoch);
                        retire_adapter(&mut p);
                    }
                    if let Err(e) = p.engine.command(&a, &b, &c) {
                        p.engine.status = format!("Playback command failed: {e}");
                    }
                    true
                }
                Ok(Work::SubtitleAttach {
                    path,
                    serial,
                    epoch,
                }) => {
                    if serial == p.engine.serial
                        && epoch == p.engine.source_epoch()
                        && p.engine.source_current()
                        && p.engine.has_media()
                    {
                        if let Err(e) = p.engine.command("sub-add", &path, "select") {
                            p.engine.status = format!("Subtitle could not be selected: {e}");
                        }
                        true
                    } else {
                        false
                    }
                }
                Ok(Work::Loaded(serial)) => {
                    if serial == p.engine.serial {
                        attach_subs(&mut p);
                        true
                    } else {
                        false
                    }
                }
                Ok(Work::Pause { source, ticket, paused }) => {
                    if out_seeks.is_latest_pause(ticket) && source == p.engine.source_epoch() {
                        let value = if paused { "yes" } else { "no" };
                        if let Err(e) = p.engine.command("set", "pause", value) {
                            p.engine.status = format!("Could not resume playback: {e}");
                        }
                    }
                    out_seeks.ack_pause(ticket);
                    true
                }
                Ok(Work::SeekWake) => true,
                Ok(Work::Visibility) => {p.engine.note_visibility();true},
                Ok(Work::SubtitleViewport) => {out_subtitle_viewport.consume_wake();subtitle_resize=true;true},
                Ok(Work::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => false,
            };
            poll_player(&mut p);
            if p.lazy_mode { poll_lazy_resolution(&mut p); }
            cancel_stale_adaptive_restart(&mut p);
            let sought = if p.engine.has_media() || p.adapter.is_none() {
                if let Some(request) = out_seeks.take(p.engine.source_epoch(),p.engine.serial) {
                    let _interrupt = out_seeks.enable_io();
                    p.engine.apply_seek(request);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            p.engine.sync_visibility();
            if subtitle_resize {p.engine.sync_subtitle_viewport();}
            {
                let _interrupt = out_seeks.enable_io();
                pumped_at = Instant::now();
                if let Err(e) = p.engine.pump() {
                    p.engine.playback_error(e);
                }
            }
            // EOF may have selected an unresolved next row inside pump.
            if p.lazy_mode { poll_lazy_resolution(&mut p); }
            cancel_stale_adaptive_restart(&mut p);
            // An exact hidden seek/source transition may have just settled.
            // Re-enter video-only hold before a new clock tick or snapshot.
            p.engine.sync_visibility();
            // Demuxers may legitimately finish without consuming trailing padding.
            // This grants only extraction demand, never verification authority.
            if let Some(path) = p.engine.drained_archive_preview() {
                if let Some(adapter) = &p.adapter {
                    if let Ok(streams) = adapter.streams.try_lock() {
                        if let Some(stream) = streams.iter().find(|stream| stream.url == path) {
                            stream.finish_consumed_zip_preview();
                        }
                    }
                }
            }
            if let Some(waker) = display_waker.as_mut() {
                let latest = p.engine.display_activity();
                if latest != display_activity {
                    display_activity = latest;
                    if p.engine.display_wakeup_enabled(){signal_readiness(waker);}
                }
            }
            let path = p.engine.subtitle_path();
            if path != p.loaded_path {
                p.loaded_path = path.to_owned();
                p.loaded_subs.clear();
                attach_subs(&mut p);
            }
            p.engine.bookmark_tick();
            let dormant_after = p.adapter.as_ref().is_none_or(Adapter::can_park) && p.engine.can_park();
            if changed || sought || published_dormant != dormant_after
                || last_snapshot.elapsed() >= Duration::from_millis(35)
            {
                let cache_path=p.engine.cache_report_path();
                let source = p.names.get(cache_path).map(String::as_str).unwrap_or(cache_path);
                #[cfg(test)]
                if let Some(probe) = &mut producer_probe { probe.begin(); }
                let mut next=retired_snapshot.take();
                let source_changed = p.engine.snapshot_metadata(&p.status, source, &mut next);
                let mut properties = PropertyWriter::new(&mut next.properties);
                #[cfg(test)]
                if verify_properties { properties.verify_with_fresh_map(); }
                p.engine.write_properties(&mut properties);
                #[cfg(test)]
                if std::env::var_os("MYVID_TEST_ADAPTIVE_RESTART_ROW").is_some(){
                    properties.put("test-adaptive-restart-pending",if p.adaptive_restart.is_some(){"yes"}else{"no"});
                }
                #[cfg(test)]
                if let Some(probe) = &mut producer_probe { probe.checkpoint(0); }
                if dormant_after {
                    properties.put("ui-dormant", "yes");
                }
                p.cache_view.update(
                    next.revision,
                    next.serial,
                    cache_path,
                    p.adapter.as_ref().map(|adapter| adapter.streams.as_ref()),
                    Some(&p.engine),
                    &mut properties,
                );
                properties.finish(source_changed);
                #[cfg(test)]
                let sampled = (!changed && !sought && !dormant_after &&
                    next.properties.get("pause").is_some_and(|v|v=="no") &&
                    next.properties.get("idle-active").is_some_and(|v|v=="no") &&
                    next.properties.get("time-pos").and_then(|v|v.parse::<f64>().ok()).is_some_and(|v|(1.0..5.0).contains(&v)),
                    next.properties.len(), next.properties.get("cache-kind").is_some_and(|v|v=="ram"));
                #[cfg(test)]
                if let Some(probe) = &mut producer_probe { probe.checkpoint(1); }
                publish_snapshot(&output, &mut next);
                retired_snapshot.recycle(next,dormant_after);
                #[cfg(test)]
                if let Some(probe) = &mut producer_probe { probe.finish(sampled.0,sampled.1,sampled.2); }
                if published_dormant || dormant_after {
                    if let Some(waker) = idle_ui_waker.as_mut() {
                        signal_readiness(waker);
                    }
                }
                published_dormant = dormant_after;
                last_snapshot = Instant::now();
            }
        }
        #[cfg(test)]
        if let Some(probe) = producer_probe { probe.report(); }
        p.engine.save_positions();p.engine.stop();
    });
    Box::into_raw(Box::new(Frontend {
        frames,
        bitmaps,
        present_revision,
        presented_revision,
        visible_renderer,
        subtitle_viewport,
        revision,
        shutdown,
        seeks,
        force_rgba,
        tx,
        snapshot,
        worker: Some(worker),
        display_events,
        idle_ui_events,
    }))
    .cast()
}
#[no_mangle]
pub extern "C" fn my_video_expect(p: *mut c_void, visible: bool) {
    if let Some(front) = frontend(p) {
        front.visible_renderer.store(visible,Ordering::Release);
        if !visible{
            playback::try_park_withdrawn(&front.frames, &front.present_revision, &mut None);
        }
        // Only actual UI transitions/open/hide call this, not paint or tick.
        // Wake parked video-only hold; initial headless actor remains unknown.
        let _=front.tx.send(Work::Visibility);
    }
}

// Actual visible Qt physical surface size, not a decoder or media size.
// Updating it never waits for the actor and repeated/queued resizes share
// one wake. A disconnected actor cannot leave a live sender obligation.
#[no_mangle]
pub extern "C" fn my_video_subtitle_viewport(p:*mut c_void,width:u32,height:u32){
    if let Some(front)=frontend(p){
        if front.subtitle_viewport.update(width,height)&&front.tx.send(Work::SubtitleViewport).is_err(){
            front.subtitle_viewport.consume_wake();
        }
    }
}

#[no_mangle]
pub extern "C" fn my_video_presented(p: *mut c_void, epoch: u64) -> bool {
    let Some(front) = frontend(p) else {
        return false;
    };
    if epoch == 0
        || !front.visible_renderer.load(Ordering::Acquire)
        || front.present_revision.load(Ordering::Acquire) != epoch
    {
        return false;
    }
    front.presented_revision.store(epoch, Ordering::Release);
    true
}

// No waiting, actor wake or user/media strings. The actor fields are
// from the latest existing publication; the due queue is sampled now.
#[cfg(any(test, feature = "qa"))]
#[no_mangle]
pub unsafe extern "C" fn my_video_memory_stats(p: *mut c_void, out: *mut video_memory::CoreMemory, size: usize) -> bool {
    if out.is_null() || size != std::mem::size_of::<video_memory::CoreMemory>() { return false; }
    let mut stats = video_memory::CoreMemory::default();
    let Some(front) = frontend(p) else { out.write(stats); return false; };
    stats = video_memory::CoreMemory::read(&front.snapshot,&front.frames,&front.revision);
    out.write(stats);
    true
}

// A display wake can also signal invalidation. Do not start the first
// remote GL surface for a withdrawn epoch, or consume a decoder owner.
#[no_mangle]
pub extern "C" fn my_video_frame_waiting(p: *mut c_void) -> bool {
    frontend(p).is_some_and(|front| {
        front.frames.try_lock().is_ok_and(|frames| {
            frames.has_epoch(front.present_revision.load(Ordering::Acquire))
        })
    })
}

#[no_mangle]
pub extern "C" fn my_display_fd(p: *mut c_void) -> c_int {
    frontend(p)
        .and_then(|front| front.display_events.as_ref())
        .map_or(-1, AsRawFd::as_raw_fd)
}
#[no_mangle]
pub extern "C" fn my_display_drain(p: *mut c_void) {
    drain_readiness(frontend(p).and_then(|front| front.display_events.as_ref()));
}
#[no_mangle]
pub extern "C" fn my_idle_ui_fd(p: *mut c_void) -> c_int {
    frontend(p)
        .and_then(|front| front.idle_ui_events.as_ref())
        .map_or(-1, AsRawFd::as_raw_fd)
}
#[no_mangle]
pub extern "C" fn my_idle_ui_drain(p: *mut c_void) {
    drain_readiness(frontend(p).and_then(|front| front.idle_ui_events.as_ref()));
}
fn drain_readiness(reader: Option<&UnixStream>) {
    let Some(mut reader) = reader else {
        return;
    };
    let mut pending = [0; 256];
    // Returning on a short read also bounds dispatcher work during a flood;
    // unread bytes remain visible to the Qt level-triggered notifier.
    for _ in 0..4 {
        if !reader.read(&mut pending).is_ok_and(|n| n == pending.len()) {
            break;
        }
    }
}
#[no_mangle]
pub extern "C" fn my_drop(p: *mut c_void) {
    if !p.is_null() {
        let mut p = unsafe { Box::from_raw(p.cast::<Frontend>()) };
        p.shutdown.store(true, Ordering::Release);
        p.revision.fetch_add(1, Ordering::AcqRel);
        p.present_revision.fetch_add(1, Ordering::AcqRel);
        let _ = p.tx.send(Work::Stop);
        // FFmpeg/CUDA teardown must complete before process-library unload.
        // The source interrupt is already visible to any blocked demuxer.
        if let Some(worker) = p.worker.take() {
            let _ = worker.join();
        }
    }
}
#[no_mangle]
pub extern "C" fn my_seek(player: *mut c_void, amount: *const c_char, mode: *const c_char) -> u64 {
    seek_request(player, amount, mode, None)
}
/// Scoped seek for a precise externally identified playback row. The caller's
/// UI snapshot may lag the actor's newer published snapshot.
#[no_mangle]
pub extern "C" fn my_seek_for_serial(player: *mut c_void, amount: *const c_char, mode: *const c_char, serial: u64) -> u64 {
    if serial == 0 { return 0; }
    seek_request(player, amount, mode, Some(serial))
}
fn seek_request(player: *mut c_void, amount: *const c_char, mode: *const c_char, expected: Option<u64>) -> u64 {
    let Some(front) = frontend(player) else {
        return 0;
    };
    let Ok(number) = input(amount).parse::<f64>() else {
        return 0;
    };
    let source = front.revision.load(Ordering::Acquire);
    let Some((serial,position,duration)) = front.snapshot.lock().ok()
        .filter(|s|s.revision==source && s.serial!=0 && s.properties.get("path").is_some_and(|p|!p.is_empty())
            && expected.is_none_or(|serial| serial==s.serial && s.properties.get("idle-active").is_some_and(|v|v=="no")))
        .map(|s|{
            let number=|key|s.properties.get(key).and_then(|n|n.parse::<f64>().ok()).unwrap_or(0.0);
            (s.serial,number("time-pos"),number("duration"))
        }) else { return 0; };
    // If a source replacement was queued while copying the published row,
    // don't establish any seek from its old duration/position.
    if front.revision.load(Ordering::Acquire)!=source { return 0; }
    let mode = input(mode);
    // MPRIS absolute positions outside the *current* track length are
    // ignored, rather than clamped to a different boundary after an update.
    if expected.is_some() && (mode!="absolute+exact" || !number.is_finite() || !duration.is_finite()
        || duration<=0. || number<0. || number>duration) { return 0; }
    let Some((request, wake)) =
        front
            .seeks
            .offer(source, serial, number, &mode, position, duration, || {
                front.present_revision.fetch_add(1, Ordering::AcqRel);
                if let Ok(mut bitmap) = front.bitmaps.lock() {
                    bitmap.take();
                }
            })
    else {
        return 0;
    };
    if wake && front.tx.send(Work::SeekWake).is_err() {
        front.seeks.settle(request, Err(()));
        return 0;
    }
    request.ticket
}
#[no_mangle]
pub extern "C" fn my_cmd(
    p: *mut c_void,
    a: *const c_char,
    b: *const c_char,
    c: *const c_char,
) -> c_int {
    let Some(p) = frontend(p) else {
        return -1;
    };
    let a = input(a);
    if a == "seek" {
        return if my_seek(p as *const Frontend as *mut c_void, b, c) != 0 {
            0
        } else {
            -1
        };
    }
    let b = input(b);
    let c = input(c);
    if a == "set" && b == "pause" {
        let source = p.revision.load(Ordering::Acquire);
        let queued = p.seeks.signal_pause(c == "yes", |ticket| {
            p.tx.send(Work::Pause { source, ticket, paused: c == "yes" }).is_ok()
        });
        return if queued { 0 } else { -1 };
    }
    let epoch = if a == "stop" {
        p.present_revision.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut bitmap) = p.bitmaps.lock() {
            bitmap.take();
        }
        Some(p.revision.fetch_add(1, Ordering::Relaxed).wrapping_add(1))
    } else {
        None
    };
    p.tx.send(Work::Command(a, b, c, epoch))
        .map_or(-1, |_| 0)
}
#[no_mangle]
pub extern "C" fn my_prop(p: *mut c_void, k: *const c_char) -> *mut c_char {
    let Some(p) = frontend(p) else {
        return cs("").into_raw();
    };
    let key = input(k);
    if key == "pause-intent" {
        return cs(p.seeks.pause_intent().map_or("", |v| if v { "yes" } else { "no" })).into_raw();
    }
    let Ok(s) = p.snapshot.lock() else {
        return cs("").into_raw();
    };
    if matches!(
        key.as_str(),
        "seek-ticket"
            | "seek-target"
            | "seek-pending"
            | "seek-outcome"
            | "seek-frame-pts"
            | "seek-frame-epoch"
    ) {
        if p.revision.load(Ordering::Acquire) != s.revision { return cs("").into_raw(); }
        let mut properties = s.properties.clone();
        p.seeks.project(s.revision, s.serial, &mut properties);
        return cs(properties.get(&key).map_or("", String::as_str)).into_raw();
    }
    cs(if key == "subtitle-source" {
        &s.source
    } else {
        s.properties.get(&key).map_or("", String::as_str)
    })
    .into_raw()
}
fn snapshot_json(p: *mut c_void, known: Option<[u64; 2]>) -> *mut c_char {
    let Some(p) = frontend(p) else {
        return cs("{}").into_raw();
    };
    let Some(mut snapshot) = p.snapshot.lock().ok().map(|s| s.clone()) else {
        return cs("{}").into_raw();
    };
    // Hold the lock for the immutable Arc acquisition and small property
    // clone only, never while serializing a playlist or track list.
    if p.revision.load(Ordering::Acquire) == snapshot.revision {
        p.seeks.project(snapshot.revision, snapshot.serial, &mut snapshot.properties);
    }
    CString::new(snapshot.encode(known))
        .expect("JSON escapes interior NUL")
        .into_raw()
}

#[no_mangle]
pub extern "C" fn my_snapshot(p: *mut c_void) -> *mut c_char {
    snapshot_json(p, None)
}

#[no_mangle]
pub extern "C" fn my_snapshot_delta(
    p: *mut c_void,
    known_tracks: u64,
    known_playlist: u64,
) -> *mut c_char {
    snapshot_json(p, Some([known_tracks, known_playlist]))
}

#[no_mangle]
pub extern "C" fn my_free(p: *mut c_char) {
    if !p.is_null() {
        unsafe { drop(CString::from_raw(p)) }
    }
}
fn normalize(s: &str) -> String {
    let s = s.trim().trim_matches(|c| c == '"' || c == '\'');
    if let Some(rest) = s.strip_prefix("https:/").filter(|r| !r.starts_with('/')) {
        return format!("https://{}", rest.replace(' ', "%20"));
    }
    if let Some(rest) = s.strip_prefix("http:/").filter(|r| !r.starts_with('/')) {
        return format!("http://{}", rest.replace(' ', "%20"));
    }
    if s.starts_with("www.") {
        format!("https://{}", s.replace(' ', "%20"))
    } else if s.starts_with("http://") || s.starts_with("https://") {
        s.replace(' ', "%20")
    } else {
        s.to_owned()
    }
}
fn legacy_sources(raw: *const c_char) -> Vec<String> {
    input(raw).lines().map(normalize).filter(|s| !s.is_empty()).collect()
}
/// Exact in-process UI list. Convert the complete pointer array before the
/// source revision or any player state changes. Local paths are absolute
/// and can contain newlines, quotes, spaces and other legal Linux names.
/// # Safety
/// The caller must keep a readable array of count pointers and every
/// non-null, NUL-terminated string alive through this synchronous call.
unsafe fn source_list(items: *const *const c_char, count: usize) -> Option<Vec<String>> {
    if items.is_null() || !items.is_aligned() || count == 0
        || count > isize::MAX as usize / std::mem::size_of::<*const c_char>() {
        return None;
    }
    let mut sources = Vec::new();
    sources.try_reserve_exact(count).ok()?;
    for &item in std::slice::from_raw_parts(items, count) {
        if item.is_null() { return None; }
        let wire=CStr::from_ptr(item);
        let value = wire.to_str().ok()?;
        if !value.starts_with('/') {
            let authority = value.strip_prefix("https://").or_else(|| value.strip_prefix("http://"))?
                .split(['/', '?', '#']).next()?;
            if authority.is_empty() || value.bytes().any(|b| b.is_ascii_control() || b == b' ')
                || !transport::valid_http_source(wire) {
                return None;
            }
        }
        sources.push(value.to_owned());
    }
    Some(sources)
}
fn dispatch_open(p: *mut c_void, sources: Vec<String>, forward: bool) -> c_int {
    let Some(p) = frontend(p) else { return -1; };
    if sources.is_empty() { return -1; }
    p.present_revision.fetch_add(1, Ordering::AcqRel);
    if let Ok(mut bitmap) = p.bitmaps.lock() { bitmap.take(); }
    let epoch = p.revision.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    // Publish cancellation before the actor can receive Open. If the
    // actor's receiver is disconnected, keep the monotonic cancellation
    // (rolling back across another command could revive a stale epoch).
    p.tx.send(Work::Open(sources, forward, epoch)).map_or(-2, |_| 0)
}
fn dispatch_enqueue(p: *mut c_void, sources: Vec<String>, forward: bool) -> c_int {
    let Some(p) = frontend(p) else { return -1; };
    if sources.is_empty() { return -1; }
    // Appending is not a source discontinuity. In particular, preserve
    // outstanding seeks, the current presentation and its compressed cache.
    let epoch=p.revision.load(Ordering::Acquire);
    if epoch==0&&p.revision.compare_exchange(0,1,Ordering::AcqRel,Ordering::Acquire).is_ok(){
        return p.tx.send(Work::Open(sources,forward,1)).map_or(-2,|_|0);
    }
    let epoch=p.revision.load(Ordering::Acquire);
    p.tx.send(Work::Enqueue(sources, forward, epoch)).map_or(-2, |_| 0)
}
/// # Safety
/// A live player and readable aligned pointer array with valid NUL-terminated
/// UTF-8 strings are required through the call (see source_list).
#[no_mangle]
pub unsafe extern "C" fn my_open_sources(p: *mut c_void, items: *const *const c_char, count: usize, forward: bool) -> c_int {
    source_list(items,count).map_or(-1,|s|dispatch_open(p,s,forward))
}
/// # Safety
/// Same synchronous player/array/string lifetime contract as my_open_sources.
#[no_mangle]
pub unsafe extern "C" fn my_enqueue_sources(p: *mut c_void, items: *const *const c_char, count: usize, forward: bool) -> c_int {
    source_list(items,count).map_or(-1,|s|dispatch_enqueue(p,s,forward))
}
// Legacy raw-text entry points for existing non-GUI ABI callers. The actual
// Qt file/URI/clipboard paths exclusively use the exact list above.
#[no_mangle]
pub extern "C" fn my_open(p: *mut c_void, raw: *const c_char, forward: bool) {
    let _ = dispatch_open(p,legacy_sources(raw),forward);
}
#[no_mangle]
pub extern "C" fn my_enqueue(p: *mut c_void, raw: *const c_char, forward: bool) -> c_int {
    dispatch_enqueue(p,legacy_sources(raw),forward)
}
#[no_mangle]
pub extern "C" fn my_restart(p:*mut c_void)->c_int{
    let Some(front)=frontend(p)else{return -1;};
    let Ok(snapshot)=front.snapshot.lock()else{return -1;};
    let failed=snapshot.properties.get("cache-health").is_some_and(|v|v=="restart-required")||
        snapshot.properties.get("restart-state").is_some_and(|v|v=="failed");
    if !failed||front.revision.load(Ordering::Acquire)!=snapshot.revision{return -1;}
    let target=snapshot.properties.get("time-pos").and_then(|s|s.parse::<f64>().ok()).unwrap_or(0.0);
    front.tx.send(Work::Restart{epoch:snapshot.revision,serial:snapshot.serial,target,reply:front.tx.clone()}).map_or(-1,|_|0)
}
fn cache_root() -> std::path::PathBuf {
    if let Some(path) = std::env::var_os("MYVID_CACHE_DIR") {
        return path.into();
    }
    if let Some(path) = std::env::var_os("XDG_CACHE_HOME") {
        return std::path::PathBuf::from(path).join("myvid");
    }
    std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache/myvid")
}
fn archive_subtitle(name: &str) -> bool {
    matches!(
        name.rsplit('.')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str(),
        "srt" | "ass" | "ssa" | "vtt"
    )
}

struct ArchiveItem {
    order: usize,
    path: std::path::PathBuf,
}

#[derive(Default)]
struct ArchiveEntries {
    origin: String,
    root_key: Option<bookmarks::Key>,
    media_ordinal: u64,
    media: std::collections::BTreeMap<String, Vec<ArchiveItem>>,
    subtitles: std::collections::BTreeMap<String, Vec<ArchiveItem>>,
    seen: usize,
    links: usize,
}
impl ArchiveEntries {
    fn publish(
        &mut self,
        name: &str,
        path: &std::path::Path,
        tx: &SyncSender<String>,
        cancelled: &AtomicBool,
    ) -> Result<(), String> {
        self.publish_identity(name, path, tx, cancelled, None)
    }

    fn publish_identity(
        &mut self,
        name: &str,
        path: &std::path::Path,
        tx: &SyncSender<String>,
        cancelled: &AtomicBool,
        preview: Option<u64>,
    ) -> Result<(), String> {
        // A pathological archive can make thousands of stems overlap. Preserve
        // normal dotted language-suffix matches without quadratic fanout.
        const MAX_SUBTITLE_LINKS: usize = 8192;
        let send = |value: Value| adapter_notices::send(tx, cancelled, value.to_string());
        let identity=if !archive_subtitle(name){self.media_ordinal+=1;self.root_key.and_then(|root|bookmarks::archive_key(root,name,self.media_ordinal)).map(bookmarks::hex)}else{None};
        let origin=&self.origin;
        if self.links == MAX_SUBTITLE_LINKS {
            return if archive_subtitle(name) {
                Ok(())
            } else {
                send(serde_json::json!({"url":path,"name":name,"zip-preview":preview,"identity":identity,"origin":origin}))
            };
        }
        let lower = name.to_ascii_lowercase();
        let links = &mut self.links;
        let mut link = |media: &std::path::Path, sub: &std::path::Path| {
            if *links == MAX_SUBTITLE_LINKS {
                return Ok(false);
            }
            send(serde_json::json!({"media":media,"sub":sub}))?;
            *links += 1;
            if *links == MAX_SUBTITLE_LINKS {
                send(
                    serde_json::json!({"error":"Archive subtitle match limit reached; additional links will be skipped"}),
                )?;
            }
            Ok::<_, String>(true)
        };
        let item = ArchiveItem {
            order: self.seen,
            path: path.to_owned(),
        };
        self.seen += 1;
        if archive_subtitle(name) {
            let mut candidates = Vec::new();
            for (dot, _) in lower.rmatch_indices('.') {
                if let Some(media) = self.media.get(&lower[..dot]) {
                    candidates.extend(media);
                }
            }
            candidates.sort_unstable_by_key(|item| item.order);
            for media in candidates {
                if !link(&media.path, path)? {
                    break;
                }
            }
            self.subtitles.entry(lower).or_default().push(item);
        } else {
            send(serde_json::json!({"url":path,"name":name,"zip-preview":preview,"identity":identity,"origin":origin}))?;
            let stem = lower
                .rsplit_once('.')
                .map_or(lower.as_str(), |(stem, _)| stem);
            let prefix = format!("{stem}.");
            use std::ops::Bound::{Included, Unbounded};
            let mut candidates = Vec::new();
            for (name, subtitles) in self
                .subtitles
                .range::<str, _>((Included(prefix.as_str()), Unbounded))
            {
                if !name.starts_with(&prefix) {
                    break;
                }
                candidates.extend(subtitles);
            }
            candidates.sort_unstable_by_key(|item| item.order);
            for sub in candidates {
                if !link(path, &sub.path)? {
                    break;
                }
            }
            self.media.entry(stem.to_owned()).or_default().push(item);
        }
        Ok(())
    }
}

fn revoke_preview(p: &mut Player, url: &str, epoch: u64, follow: bool) -> bool {
    if p.provisional.get(url) != Some(&epoch) {
        return false;
    }
    p.provisional.remove(url);
    p.pending.retain(|entry| entry != url);
    p.names.remove(url);
    p.row_roots.remove(url);
    p.subtitles.remove(url);
    if p.loaded_path == url {
        p.loaded_subs.clear();
    }
    p.engine.revoke_archive_preview(url, follow);
    true
}

fn retire_adapter(p: &mut Player) {
    if p.adaptive_restart.take().is_some() && p.status==ADAPTIVE_RESTART_STATUS{p.status.clear();}
    p.lazy_jobs.clear();
    p.lazy_leases.clear();
    if let Some(adapter) = p.adapter.take() {
        drop(adapter);
    }
    while let Some((url, epoch)) = p
        .provisional
        .iter()
        .next()
        .map(|(url, &epoch)| (url.clone(), epoch))
    {
        revoke_preview(p, &url, epoch, false);
    }
}

fn open_player(p: &mut Player, sources: Vec<String>, _forward: bool) {
    p.engine.save_positions();
    p.engine.stop();
    retire_adapter(p);
    p.pending.clear();
    p.queued_sources.clear();p.row_roots.clear();
    p.names.clear();
    p.subtitles.clear();
    p.loaded_subs.clear();
    p.loaded_path.clear();
    p.status.clear();
    submit_urls(p, sources, true);
}

fn enqueue_player(p: &mut Player, sources: Vec<String>, forward: bool) {
    if !p.engine.has_media() && !p.engine.requires_explicit_restart() && p.adapter.as_ref().is_none_or(Adapter::can_park)
        && !(p.lazy_mode && p.adapter.is_some()) {
        // Idle or explicitly stopped: the first new URL starts playback.
        open_player(p, sources, forward);
    } else {
        submit_urls(p, sources, false);
    }
}

// Queue placeholders synchronously in exact input
// order. Do not launch network workers until the common selection/EOF gate
// requests a particular stable row. The ordinary adapter is retained as an
// owner for the already-existing cache/restart telemetry API.
fn submit_lazy_urls(p: &mut Player, urls: Vec<String>, replace: bool) {
    if p.adapter.is_none() {
        let (_tx, rx) = mpsc::sync_channel(adapter_notices::BATCH);
        let (requests, _incoming) = mpsc::channel();
        let directory = cache_root().join(format!("lazy-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos()));
        p.adapter = Some(Adapter {
            streams: Arc::new(Mutex::new(vec![])),
            epoch: p.engine.source_epoch(),
            rx,
            requests,
            outstanding: 0,
            _temp: Arc::new(TempLease(directory)),
            cancelled: Arc::new(AtomicBool::new(false)),
        });
    }
    for (index, source) in urls.into_iter().enumerate() {
        p.engine.add_deferred(&source, !replace || index != 0);
    }
    poll_lazy_resolution(p);
}

// A cancelled/corrupt provisional row must never survive its worker.
// Release its exact route and lease only when no verified sibling remains.
fn revoke_lazy_preview(p: &mut Player, index: usize,
    streams: &Arc<Mutex<Vec<transport::Progressive>>>) {
    let Some(path) = p.lazy_jobs[index].preview.take() else { return; };
    let request = p.lazy_jobs[index].worker.request.clone();
    streams.lock().unwrap().retain(|stream| stream.url != path);
    if revoke_preview(p, &path, request.epoch, true) {
        p.lazy_jobs[index].preview_revoked = true;
        let root = bookmarks::canonical_source(&request.source);
        if !p.row_roots.values().any(|value| value == &root) {
            p.queued_sources.remove(&root);
            let lease = p.lazy_jobs[index].worker.lease();
            p.lazy_leases.retain(|value| !Arc::ptr_eq(value, &lease));
        }
    }
}

fn poll_lazy_resolution(p: &mut Player) {
    let Some(adapter) = p.adapter.as_ref() else { return; };
    if adapter.epoch != p.engine.source_epoch() || !p.engine.source_current() {
        retire_adapter(p);
        return;
    }
    let streams = adapter.streams.clone();
    let current = p.engine.current_resolution().cloned();
    // An unresolved, superseded selection is cancelled immediately. Once
    // the first verified member is materialized its group may continue in
    // the background; explicit selection of another row never waits on it.
    p.lazy_jobs.retain(|job| job.materialized || current.as_ref() == Some(&job.worker.request));
    if let Some(request) = current {
        if !p.lazy_jobs.iter().any(|job| job.worker.request == request) {
            p.status.clear();
            // A selected job owns its own directory; retiring the normal
            // adapter cannot unlink a file the cancelled worker is still
            // closing. Published rows hold that individual lease.
            let dir = cache_root().join(format!("lazy-resolution-{}-{}-{}-{}", std::process::id(),
                request.epoch, request.selection,
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos()));
            match lazy_resolution::ResolutionWorker::start(request.clone(), Arc::new(TempLease(dir))) {
                Ok(worker) => p.lazy_jobs.push(LazyJob { worker, materialized: false,
                    preview: None, preview_demand_released: false, preview_revoked: false }),
                Err(error) => { p.engine.fail_resolution(&request, error); }
            }
        }
    }
    let mut index = 0;
    let mut subtitles_changed = false;
    while index < p.lazy_jobs.len() {
        let request = p.lazy_jobs[index].worker.request.clone();
        // When the user selects a different stable row, no consumer remains
        // to demand the rest of a provisionally playable ZIP member. Drain
        // its extraction once, in its independent worker, without opening
        // another origin or waiting for it on the newly selected row.
        if !p.lazy_jobs[index].preview_demand_released {
            if let Some(path) = p.lazy_jobs[index].preview.as_deref() {
                if p.engine.current_entry_path() != Some(path) || !p.engine.has_media() {
                    if let Ok(routes) = streams.try_lock() {
                        if let Some(stream) = routes.iter().find(|stream| stream.url == path) {
                            stream.finish_consumed_zip_preview();
                            p.lazy_jobs[index].preview_demand_released = true;
                        }
                    }
                }
            }
        }
        let mut terminal = false;
        for _ in 0..adapter_notices::BATCH {
            let line = match p.lazy_jobs[index].worker.notices.try_recv() {
                Ok(line) => line,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    // Panic/early worker loss must release the EOF fence.
                    if p.lazy_jobs[index].materialized {
                        revoke_lazy_preview(p, index, &streams);
                        p.engine.finish_resolution_group(&request);
                        p.status = "Archive resolution worker stopped".into();
                    } else {
                        p.engine.fail_resolution(&request, "Source resolution worker stopped".into());
                    }
                    terminal = true;
                    break;
                }
            };
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue; };
            if let Some(path) = v["url"].as_str() {
                let name = v["name"].as_str().unwrap_or(path);
                let root = bookmarks::canonical_source(&request.source);
                let bookmark = v["identity"].as_str().and_then(bookmarks::unhex)
                    .or_else(|| bookmarks::source_key(name));
                let preview_epoch = v["zip-preview"].as_u64();
                let provisional = preview_epoch == Some(request.epoch);
                // Hold only the endpoint matching this notice during the
                // synchronous open. A stale/invalid preview cannot enter the
                // queue as an apparently verified file.
                let admitted = p.lazy_jobs[index].worker.take_stream_for(path);
                if preview_epoch.is_some_and(|epoch| epoch != request.epoch)
                    || (provisional && admitted.is_none()) {
                    if p.lazy_jobs[index].materialized {
                        revoke_lazy_preview(p, index, &streams);
                        p.engine.finish_resolution_group(&request);
                        p.status = "Invalid selected ZIP preview".into();
                    } else {
                        p.engine.fail_resolution(&request, "Invalid selected ZIP preview".into());
                    }
                    terminal = true;
                    break;
                }
                let row = playback::ResolvedQueueRow {
                    path: path.into(), name: name.into(), direct: v["direct"].as_bool().unwrap_or(false),
                    provisional, bookmark,
                };
                let accepted = if p.lazy_jobs[index].materialized {
                    p.engine.append_resolution_members(&request, vec![row])
                } else {
                    // The exact admitted endpoint remains alive during the
                    // synchronous FFmpeg open; the generation check is in
                    // complete_resolution before queue mutation.
                    p.engine.complete_resolution(&request, vec![row], true)
                };
                if !accepted {
                    if !p.lazy_jobs[index].materialized {
                        p.engine.fail_resolution(&request, "Source resolution was superseded or duplicated".into());
                    } else {
                        revoke_lazy_preview(p, index, &streams);
                        p.engine.finish_resolution_group(&request);
                        p.status = "Archive returned a duplicate or stale member".into();
                    }
                    terminal = true;
                    break;
                }
                if !p.lazy_jobs[index].materialized {
                    p.status.clear();
                    p.lazy_jobs[index].materialized = true;
                    p.lazy_leases.push(p.lazy_jobs[index].worker.lease());
                }
                // The local admitted endpoint stayed alive through opening.
                // Transfer it only with its accepted row; stale ones drop.
                if let Some(stream) = admitted {
                    streams.lock().unwrap().push(stream);
                }
                if provisional {
                    p.provisional.insert(path.into(), request.epoch);
                    p.lazy_jobs[index].preview = Some(path.into());
                    p.lazy_jobs[index].preview_demand_released = false;
                }
                p.names.insert(path.into(), name.into());
                p.row_roots.insert(path.into(), root);
                p.pending.push(path.into());
            } else if let Some(path) = v["zip-verified"].as_str() {
                if v["epoch"].as_u64() == Some(request.epoch)
                    && p.lazy_jobs[index].preview.as_deref() == Some(path)
                    && p.provisional.get(path) == Some(&request.epoch) {
                    p.lazy_jobs[index].preview = None;
                    p.provisional.remove(path);
                    p.engine.promote_archive_preview(path);
                }
            } else if let Some(path) = v["zip-revoked"].as_str() {
                if v["epoch"].as_u64() == Some(request.epoch)
                    && p.lazy_jobs[index].preview.as_deref() == Some(path) {
                    revoke_lazy_preview(p, index, &streams);
                    p.status = "ZIP member failed verification; preview stopped".into();
                }
            } else if let (Some(media), Some(sub)) = (v["media"].as_str(), v["sub"].as_str()) {
                p.subtitles.entry(media.into()).or_default().push(sub.into());
                subtitles_changed = true;
            } else if v["resolution-complete"].as_bool() == Some(true) {
                if p.lazy_jobs[index].materialized {
                    // Completion without a corresponding CRC promotion is
                    // not success, even if the worker's final error is empty.
                    let unconfirmed = p.lazy_jobs[index].preview.is_some();
                    if unconfirmed { revoke_lazy_preview(p, index, &streams); }
                    p.engine.finish_resolution_group(&request);
                    if unconfirmed { p.status = "ZIP preview completed without CRC confirmation".into(); }
                    else if !p.lazy_jobs[index].preview_revoked {
                        if let Some(error) = v["error"].as_str() { p.status = error.into(); }
                    }
                } else {
                    p.engine.fail_resolution(&request, v["error"].as_str().unwrap_or("No playable media").into());
                }
                terminal = true;
                break;
            } else if let Some(error) = v["error"].as_str() {
                p.status = error.into();
            }
        }
        if terminal { p.lazy_jobs.remove(index); }
        else { index += 1; }
    }
    // Selection may have changed while opening or completing a group.
    // The next pump pass will start it independently.
    if let Some(adapter) = &mut p.adapter { adapter.outstanding = p.lazy_jobs.len(); }
    if subtitles_changed { attach_subs(p); }
}

fn submit_urls(p: &mut Player, sources: Vec<String>, replace: bool) {
    let urls: Vec<_> = sources.into_iter().filter(|s|p.queued_sources.insert(bookmarks::canonical_source(s))).collect();
    if urls.is_empty() { return; }
    if p.lazy_mode {
        submit_lazy_urls(p, urls, replace);
        return;
    }
    // Preserve arrival order through a single adapter producer, including
    // when a preceding ZIP is still being extracted. Its leases are retained
    // for old playlist rows rather than discarding the active RAM cache.
    if let Some(adapter) = &mut p.adapter {
        if let Err(error)=adapter.requests.send((urls, false)) {
            for url in error.0.0{p.queued_sources.remove(&bookmarks::canonical_source(&url));}
            p.status = "Could not queue media".into();
        } else {
            adapter.outstanding += 1;
        }
        return;
    }
    // Filesystem signature checks must not run on the UI/playback actor.
    // The producer handles local and remote inputs in original queue order.
    let temp = cache_root().join(format!(
        "stream-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    {
        let (tx, rx) = mpsc::sync_channel(adapter_notices::BATCH);
        let (requests, incoming) = mpsc::channel::<(Vec<String>, bool)>();
        let epoch = p.engine.source_epoch();
        let temp = Arc::new(TempLease(temp));
        let directory = temp.clone();
        let streams = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let active = streams.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancel = cancelled.clone();
        thread::spawn(move || {
            let root = &directory.0;
            let send = |value: Value| adapter_notices::send(&tx, &cancel, value.to_string());
            let mut sequence = 0usize;
            while let Ok((urls, initial)) = incoming.recv() {
                for (i, url) in urls.iter().enumerate() {
                    sequence += 1;
                    if cancel.load(Ordering::Acquire) {
                        break;
                    }
                    let remote = url.starts_with("http://") || url.starts_with("https://");
                    use transport::RemoteKind::{Adaptive, Media, Zip};
                    const ARCHIVE_BYTES: u64 = 16 * 1024 * 1024 * 1024;
                    let mut admitted_media = None;
                    let mut admitted_archive = None;
                    let kind = if remote && initial && i == 0 {
                        // This source will start now. Classify the same first
                        // GET which playback/extraction consumes, irrespective
                        // of its extension or archive MIME/filename hints.
                        if transport::remote_hint(url) == Adaptive {
                            Adaptive
                        } else {
                            match transport::sniff_remote(url.clone(), &cancel, ARCHIVE_BYTES) {
                                Ok(transport::SniffedRemote::Media(stream)) => {
                                    admitted_media = Some(stream);
                                    Media
                                }
                                Ok(transport::SniffedRemote::Archive(archive)) => {
                                    admitted_archive = Some(archive);
                                    Zip
                                }
                                Err(error) => {
                                    if !cancel.load(Ordering::Acquire) {
                                        let _ = send(serde_json::json!({"error":error,"source-failed":url}));
                                    }
                                    continue;
                                }
                            }
                        }
                    } else if remote {
                        // Do not pre-open the bodies of ordinary future URLs:
                        // an idle one-shot live origin could expire before use.
                        transport::remote_kind(url)
                    } else if transport::local_archive(std::path::Path::new(url)) {
                        Zip
                    } else {
                        Media
                    };
                    if kind != Zip && (!remote || kind == Adaptive) {
                        let _ = send(serde_json::json!({"url":url,"name":url,"origin":url,"direct":remote}));
                        continue;
                    }
                    if remote && kind != Zip {
                        match admitted_media.map(Ok).unwrap_or_else(|| transport::progressive_ram(url.clone())) {
                            Ok(stream) => {
                                let notice = serde_json::json!({"url":stream.url,"name":url,"origin":url,"direct":stream.admitted_hls()});
                                {
                                    let mut active = active.lock().unwrap();
                                    if cancel.load(Ordering::Acquire) { break; }
                                    active.push(stream);
                                }
                                let _ = send(notice);
                            }
                            Err(e) => {
                                let _ = send(serde_json::json!({"error":e,"source-failed":url}));
                            }
                        }
                        continue;
                    }
                    let published = std::cell::RefCell::new(ArchiveEntries{origin:url.clone(),root_key:bookmarks::source_key(url),..Default::default()});
                    let revoked = std::cell::Cell::new(false);
                    let extract_root = root.join(sequence.to_string());
                    let announce = |name: &str, path: &std::path::Path| {
                        published.borrow_mut().publish(name, path, &tx, &cancel)
                    };
                    let opened = if let Some(archive) = admitted_archive {
                        // The admitted archive can start immediately: throttle
                        // its provisional ZIP preview on actual playback demand.
                        // Later queued archives stay CRC-first.
                        archive.extract_with_preview(
                            &extract_root,
                            &cancel,
                            directory.clone(),
                            announce,
                            |event| {
                                use transport::ZipPreviewEvent::*;
                                match event {
                                    Started { name, stream } => {
                                        published.borrow_mut().publish_identity(
                                            name,
                                            std::path::Path::new(&stream.url),
                                            &tx,
                                            &cancel,
                                            Some(epoch),
                                        )?;
                                        let mut streams = active.lock().unwrap();
                                        if cancel.load(Ordering::Acquire) {
                                            return Err("Archive was superseded".into());
                                        }
                                        streams.push(stream);
                                        Ok(())
                                    }
                                    Verified { url, .. } => {
                                        send(serde_json::json!({"zip-verified":url,"epoch":epoch}))
                                    }
                                    Revoked { url } => {
                                        active.lock().unwrap().retain(|stream| stream.url != url);
                                        revoked.set(true);
                                        send(serde_json::json!({"zip-revoked":url,"epoch":epoch}))
                                    }
                                }
                            },
                        )
                    } else if remote {
                        transport::extract_remote_streaming(
                            url,
                            &extract_root,
                            &cancel,
                            ARCHIVE_BYTES,
                            announce,
                        )
                    } else {
                        transport::extract_local_streaming(
                            std::path::Path::new(url),
                            &extract_root,
                            0,
                            &cancel,
                            ARCHIVE_BYTES,
                            announce,
                        )
                    };
                    if let Err(e) = opened {
                        if !cancel.load(Ordering::Acquire) {
                            if !revoked.get(){let _=send(serde_json::json!({"error":e,"source-failed":url}));}
                            else{let _=send(serde_json::json!({"source-failed":url}));}
                        }
                    }else if published.borrow().media_ordinal==0&&!cancel.load(Ordering::Acquire){let _=send(serde_json::json!({"error":"Archive contains no playable media","source-failed":url}));}
                }
                if cancel.load(Ordering::Acquire) { break; }
                if send(serde_json::json!({"request-complete":true})).is_err() { break; }
            }
        });
        // The receiver is live until this adapter is retired. Subsequent
        // Add URLs commands share exactly this producer and resource lease.
        let _ = requests.send((urls, replace));
        p.adapter = Some(Adapter {
            epoch,
            rx,
            requests,
            outstanding: 1,
            _temp: temp,
            streams,
            cancelled,
        });
        if replace { p.status = "Opening media...".into(); }
        return;
    }
}

const ADAPTIVE_RESTART_STATUS:&str="Opening adaptive manifest for restart…";
fn cancel_stale_adaptive_restart(p:&mut Player){
    if p.adaptive_restart.as_ref().is_some_and(|work|!work.current(&p.engine)){
        p.adaptive_restart=None;
        if p.status==ADAPTIVE_RESTART_STATUS{p.status.clear();}
    }
}
fn restart_player(p:&mut Player,target:f64,reply:mpsc::Sender<Work>){
    if !target.is_finite()||target<0.0{return;}
    cancel_stale_adaptive_restart(p);
    let Some(old)=p.engine.current_entry_path().map(str::to_owned) else{return;};
    let Some(origin)=p.names.get(&old).cloned().filter(|s|s.starts_with("http://")||s.starts_with("https://")) else{return;};
    if p.adapter.is_none(){return;}
    if transport::admitted_hls_origin(&old).is_some(){
        // The old adaptive root cannot go through the ordinary progressive
        // restart path. Only explicit Restart may admit a fresh root GET.
        if p.adaptive_restart.is_some(){return;}
        let cancelled=Arc::new(AtomicBool::new(false));
        let receipt=cancelled.clone();let source=origin.clone();
        let spawn=thread::Builder::new().name("myvid-adaptive-restart".into()).spawn(move||{
            const ARCHIVE_BYTES:u64=16*1024*1024*1024;
            let result=match transport::sniff_remote(source,&receipt,ARCHIVE_BYTES){
                Ok(transport::SniffedRemote::Media(stream)) if stream.admitted_hls()=>Ok(stream),
                Ok(_)=>Err("Replacement source is not an admitted stateless HLS manifest".into()),
                Err(error)=>Err(error),
            };
            if !receipt.load(Ordering::Acquire){
                let _=reply.send(Work::AdaptiveRestartResolved{receipt,result});
            }
        });
        if let Err(error)=spawn{p.status=format!("Restart failed: {error}");return;}
        // Actor serial/path ownership is captured before the next queued
        // command can run. The worker only publishes through this channel.
        p.adaptive_restart=Some(AdaptiveRestart{epoch:p.engine.source_epoch(),serial:p.engine.serial,
            old,origin,target,cancelled});
        p.status=ADAPTIVE_RESTART_STATUS.into();
        return;
    }
    let fresh=match transport::progressive_ram(origin.clone()){Ok(stream)=>stream,Err(e)=>{p.status=format!("Restart failed: {e}");return;}};
    replace_restart_route(p,&old,origin,target,fresh);
}
fn apply_adaptive_restart(p:&mut Player,receipt:Arc<AtomicBool>,result:Result<transport::Progressive,String>)->bool{
    if !p.adaptive_restart.as_ref().is_some_and(|pending|Arc::ptr_eq(&pending.cancelled,&receipt)){
        return false;
    }
    let pending=p.adaptive_restart.take().unwrap();
    if !pending.current(&p.engine){
        if p.status==ADAPTIVE_RESTART_STATUS{p.status.clear();}
        return false;
    }
    match result{
        Ok(fresh)=>replace_restart_route(p,&pending.old,pending.origin.clone(),pending.target,fresh),
        Err(error)=>p.status=format!("Restart failed: {error}"),
    }
    true
}
fn replace_restart_route(p:&mut Player,old:&str,origin:String,target:f64,fresh:transport::Progressive){
    let Some(adapter)=p.adapter.as_ref()else{return;};
    let path=fresh.url.clone();let direct=fresh.admitted_hls();
    // Preserve all queued routes, retiring only the failed current endpoint.
    let retired={
        let mut streams=adapter.streams.lock().unwrap();
        let found=streams.iter().position(|s|s.url==old);
        let retired=found.map(|i|streams.swap_remove(i));streams.push(fresh);retired
    };
    drop(retired);
    p.names.remove(old);p.names.insert(path.clone(),origin);if let Some(root)=p.row_roots.remove(old){p.row_roots.insert(path.clone(),root);}
    if let Some(subs)=p.subtitles.remove(old){p.subtitles.insert(path.clone(),subs);}
    for entry in &mut p.pending{if *entry==old{*entry=path.clone();}}
    p.loaded_subs.clear();p.status.clear();p.engine.restart_active_path(&path,target,direct);
}

fn attach_subs(p: &mut Player) {
    if p.loaded_path.is_empty() {
        return;
    }
    if let Some(subs) = p.subtitles.get(&p.loaded_path) {
        for sub in subs {
            if !p.loaded_subs.contains(sub) {
                if p.engine
                    .command("sub-add", sub, "auto-select")
                    .is_ok()
                {
                    p.loaded_subs.insert(sub.clone());
                }
            }
        }
    }
}
#[no_mangle]
pub extern "C" fn my_loaded(p: *mut c_void) {
    if let Some(p) = frontend(p) {
        if let Ok(snapshot) = p.snapshot.lock() {
            let _ = p.tx.send(Work::Loaded(snapshot.serial));
        }
    }
}
#[no_mangle]
pub extern "C" fn my_poll(p: *mut c_void) -> *mut c_char {
    cs(&frontend(p)
        .and_then(|p| p.snapshot.lock().ok())
        .map_or_else(String::new, |s| s.status.clone()))
    .into_raw()
}
fn poll_player(p: &mut Player) {
    let Some(epoch) = p.adapter.as_ref().map(|adapter| adapter.epoch) else {
        return;
    };
    if p.engine.source_epoch() != epoch || !p.engine.source_current() {
        retire_adapter(p);
        return;
    }
    let mut done = false;
    let messages: Vec<_> = p
        .adapter
        .as_ref()
        .map(|a| a.rx.try_iter().take(adapter_notices::BATCH).collect())
        .unwrap_or_default();
    for line in messages {
        if !p.engine.source_current() {
            retire_adapter(p);
            return;
        }
        if let Ok(v) = serde_json::from_str::<Value>(&line) {
            if let Some(url) = v["url"].as_str() {
                let name = v["name"].as_str().unwrap_or(url);
                let root=bookmarks::canonical_source(v["origin"].as_str().unwrap_or(name));
                let key=v["identity"].as_str().and_then(bookmarks::unhex).or_else(||bookmarks::source_key(name));
                if p.pending.iter().any(|item|item==url){continue;}
                if let Some(candidate_epoch) = v["zip-preview"].as_u64() {
                    if candidate_epoch != epoch || p.pending.iter().any(|item| item == url) {
                        continue;
                    }
                    p.provisional.insert(url.into(), epoch);
                    p.engine
                        .add_archive_preview(url, name, !p.pending.is_empty(),key);
                } else {
                    p.engine.add_identity(url,name,!p.pending.is_empty(),v["direct"].as_bool().unwrap_or(false),key);
                }
                p.names.insert(url.into(), name.into());
                p.pending.push(url.into());p.row_roots.insert(url.into(),root);
                p.status.clear();
            } else if let Some(url) = v["zip-verified"].as_str() {
                if v["epoch"].as_u64() == Some(epoch) && p.provisional.get(url) == Some(&epoch) {
                    p.provisional.remove(url);
                    p.engine.promote_archive_preview(url);
                }
            } else if let Some(url) = v["zip-revoked"].as_str() {
                if v["epoch"].as_u64() == Some(epoch) && revoke_preview(p, url, epoch, true) {
                    p.status = "ZIP member failed verification; preview stopped".into();
                }
            } else if let (Some(media), Some(sub)) = (v["media"].as_str(), v["sub"].as_str()) {
                p.subtitles
                    .entry(media.into())
                    .or_default()
                    .push(sub.into());
                attach_subs(p);
            } else if let Some(failed)=v["source-failed"].as_str(){
                let key=bookmarks::canonical_source(failed);if !p.row_roots.values().any(|root|root==&key){p.queued_sources.remove(&key);}if let Some(e)=v["error"].as_str(){p.status=e.into();}
            } else if let Some(e) = v["error"].as_str() {
                p.status = e.into();
            } else if v["request-complete"].as_bool() == Some(true) {
                if let Some(adapter) = &mut p.adapter {
                    adapter.outstanding = adapter.outstanding.saturating_sub(1);
                }
            } else if v["done"].as_bool() == Some(true) {
                done = true;
            }
        }
    }
    if done {
        retire_adapter(p);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn archive_subtitles_keep_encounter_order_in_both_arrival_directions() {
        use std::path::Path;
        let cancel = AtomicBool::new(false);
        let (tx, rx) = mpsc::sync_channel(adapter_notices::BATCH);
        let mut entries = ArchiveEntries::default();
        for (name, path) in [
            ("film.zz.srt", "/subtitle-first"),
            ("film.aa.srt", "/subtitle-second"),
            ("film.mkv", "/media-first"),
            ("film.zz.mkv", "/media-second"),
            ("film.zz.de.srt", "/subtitle-last"),
        ] {
            entries
                .publish(name, Path::new(path), &tx, &cancel)
                .unwrap();
        }
        let pairs: Vec<_> = rx
            .try_iter()
            .map(|line| serde_json::from_str::<Value>(&line).unwrap())
            .filter_map(|v| {
                Some((
                    v["media"].as_str()?.to_owned(),
                    v["sub"].as_str()?.to_owned(),
                ))
            })
            .collect();
        assert_eq!(
            pairs,
            [
                ("/media-first".into(), "/subtitle-first".into()),
                ("/media-first".into(), "/subtitle-second".into()),
                ("/media-second".into(), "/subtitle-first".into()),
                ("/media-first".into(), "/subtitle-last".into()),
                ("/media-second".into(), "/subtitle-last".into()),
            ]
        );
    }
    #[test]
    fn typed_ui_sources_preserve_exact_paths_and_invalid_generations() {
        let (tx,rx)=mpsc::channel();
        let front=Frontend {
            frames:Default::default(),bitmaps:Default::default(),
            present_revision:Arc::new(AtomicU64::new(11)),
            presented_revision:Arc::new(AtomicU64::new(11)),
            visible_renderer:Arc::new(AtomicBool::new(false)),
            subtitle_viewport:Default::default(),
            revision:Arc::new(AtomicU64::new(7)),
            shutdown:Arc::new(AtomicBool::new(false)),seeks:Default::default(),
            force_rgba:Default::default(),tx,
            snapshot:Arc::new(Mutex::new(Snapshot::default())),
            worker:None,display_events:None,idle_ui_events:None,
        };
        let p=(&front as *const Frontend).cast_mut().cast::<c_void>();
        let path=CString::new("/tmp/ leading\nline\rquote'\".mkv ").unwrap();
        let url=CString::new("https://example.invalid/A%2fB?sig=%2F%20%25").unwrap();
        let invalid=CString::new("ordinary prose").unwrap();
        let empty_host=CString::new("https://").unwrap();
        let hostless_port=CString::new("https://:443/a").unwrap();
        let bad_port=CString::new("https://example.invalid:bad/a").unwrap();
        let bad_utf8=CString::new(vec![0xff]).unwrap();
        let valid=[path.as_ptr(),url.as_ptr()];
        let mixed=[path.as_ptr(),invalid.as_ptr()];
        let malformed=[url.as_ptr(),empty_host.as_ptr()];
        let hostless=[path.as_ptr(),hostless_port.as_ptr()];
        let invalid_port=[path.as_ptr(),bad_port.as_ptr()];
        let null=[path.as_ptr(),std::ptr::null()];
        let utf8=[path.as_ptr(),bad_utf8.as_ptr()];
        unsafe {
            for items in [mixed,malformed,hostless,invalid_port,null,utf8] {
                assert_eq!(my_open_sources(p,items.as_ptr(),items.len(),false),-1);
                assert_eq!(my_enqueue_sources(p,items.as_ptr(),items.len(),false),-1);
            }
            assert_eq!(my_open_sources(p,std::ptr::null(),0,false),-1);
            assert_eq!(my_enqueue_sources(p,valid.as_ptr(),0,false),-1);
            let misaligned=valid.as_ptr().cast::<u8>().wrapping_add(1).cast::<*const c_char>();
            assert_eq!(my_open_sources(p,misaligned,1,false),-1);
            assert_eq!(my_enqueue_sources(p,misaligned,1,false),-1);
            assert_eq!(front.revision.load(Ordering::Acquire),7);
            assert_eq!(front.present_revision.load(Ordering::Acquire),11);
            assert!(matches!(rx.try_recv(),Err(mpsc::TryRecvError::Empty)));
            assert_eq!(my_enqueue_sources(p,valid.as_ptr(),valid.len(),false),0);
            match rx.recv().unwrap() {
                Work::Enqueue(s,false,7)=>assert_eq!(s,vec![path.to_str().unwrap(),url.to_str().unwrap()]),
                _=>panic!("unexpected enqueue receipt"),
            }
            assert_eq!(front.present_revision.load(Ordering::Acquire),11);
            assert_eq!(my_open_sources(p,valid.as_ptr(),valid.len(),false),0);
            match rx.recv().unwrap() {
                Work::Open(s,false,8)=>assert_eq!(s,vec![path.to_str().unwrap(),url.to_str().unwrap()]),
                _=>panic!("unexpected open receipt"),
            }
            assert_eq!(front.present_revision.load(Ordering::Acquire),12);
            assert!(matches!(rx.try_recv(),Err(mpsc::TryRecvError::Empty)));
            drop(rx);
            assert_eq!(my_enqueue_sources(p,valid.as_ptr(),valid.len(),false),-2);
            assert_eq!(front.revision.load(Ordering::Acquire),8);
            assert_eq!(front.present_revision.load(Ordering::Acquire),12);
            // A dead backend is not invalid input; a failed Open still
            // cancels stale visual generations, never rolls them backward.
            assert_eq!(my_open_sources(p,valid.as_ptr(),valid.len(),false),-2);
            assert_eq!(front.revision.load(Ordering::Acquire),9);
            assert_eq!(front.present_revision.load(Ordering::Acquire),13);
        }
    }
    #[test]
    fn urls() {
        assert_eq!(
            normalize(" www.example.org/a b "),
            "https://www.example.org/a%20b"
        );
        assert_eq!(normalize("https://a/b c"), "https://a/b%20c");
        assert_eq!(normalize("https:/example.org/a"), "https://example.org/a");
    }
}

#[no_mangle]
pub extern "C" fn my_sub_configure(
    key: *const c_char,
    user: *const c_char,
    password: *const c_char,
) -> *mut c_char {
    cs(
        &match subtitles::configure(&input(key), &input(user), &input(password)) {
            Ok(v) => v,
            Err(e) => serde_json::json!({"error":e}),
        }
        .to_string(),
    )
    .into_raw()
}
#[no_mangle]
pub extern "C" fn my_sub_defaults(path:*const c_char,display:*const c_char,metadata:bool)->*mut c_char{
    let (title,episode)=subtitles::title_from(&input(path),&input(display),metadata);
    cs(&serde_json::json!({"title":title,"season":episode.map(|v|v.0),"episode":episode.map(|v|v.1)}).to_string()).into_raw()
}
#[no_mangle]
pub extern "C" fn my_sub_hash(path:*const c_char)->*mut c_char{
    cs(&subtitles::movie_hash(&input(path)).unwrap_or_default()).into_raw()
}
#[no_mangle]
pub extern "C" fn my_sub_search(
    query:*const c_char, hash:*const c_char, lang:*const c_char,
    season:*const c_char, episode:*const c_char, hi:bool,page:u32
)->*mut c_char{
    let result=subtitles::search(&input(query),&input(hash),&input(lang),&input(season),&input(episode),hi,page);
    cs(&match result{Ok(v)=>v,Err(e)=>serde_json::json!({"error":e})}.to_string()).into_raw()
}
/// A completed network download may outlive a reload of the same filename.
/// Bind attachment to both the published playback serial and source epoch.
#[no_mangle]
pub extern "C" fn my_sub_attach(player: *mut c_void, path: *const c_char, serial: u64) -> c_int {
    let Some(p) = frontend(player) else {
        return -1;
    };
    let Ok(snapshot) = p.snapshot.lock() else {
        return -1;
    };
    let epoch = snapshot.revision;
    if serial == 0 || snapshot.serial != serial || p.revision.load(Ordering::Acquire) != epoch {
        return -1;
    }
    drop(snapshot);
    let path = input(path);
    if path.is_empty() {
        return -1;
    }
    p.tx.send(Work::SubtitleAttach {
        path,
        serial,
        epoch,
    })
    .map_or(-1, |_| 0)
}
#[no_mangle]
pub extern "C" fn my_sub_download(id: *const c_char) -> *mut c_char {
    cs(&match subtitles::download(&input(id)) {
        Ok(path) => serde_json::json!({"path":path}),
        Err(e) => serde_json::json!({"error":e}),
    }
    .to_string())
    .into_raw()
}

#[cfg(test)]
#[path = "../tests/support/controller.rs"]
mod controller_tests;
