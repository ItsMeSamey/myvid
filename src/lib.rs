mod adapter_notices;
mod cache_view;
mod cuda_gl;
mod native;
mod native_bridge;
mod playback;
mod seek_control;
mod snapshot;
mod transport;
use playback::{Bitmaps, Frames, Playback};
use snapshot::Snapshot;
use seek_control::SeekControl;
use serde_json::Value;
use std::{
    ffi::{c_char, c_int, c_void, CStr, CString},
    io::{Read, Write},
    os::{fd::AsRawFd, unix::net::UnixStream},
    process::{Command, Stdio},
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
    _temp: Arc<TempLease>,
    cancelled: Arc<AtomicBool>,
}
impl Drop for Adapter {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        self.streams.lock().unwrap().clear();
    }
}
struct Player {
    engine: Playback,
    adapter: Option<Adapter>,
    status: String,
    pending: Vec<String>,
    provisional: std::collections::HashMap<String, u64>,
    names: std::collections::HashMap<String, String>,
    subtitles: std::collections::HashMap<String, Vec<String>>,
    loaded_subs: std::collections::HashSet<String>,
    loaded_path: String,
    cache_view: cache_view::CacheView,
}
enum Work {
    Open(String, bool, u64),
    Command(String, String, String, Option<u64>),
    Loaded(u64),
    Pause { source: u64, ticket: u64, paused: bool },
    SeekWake,
    Stop,
}
struct Frontend {
    frames: Frames,
    bitmaps: Bitmaps,
    present_revision: Arc<AtomicU64>,
    presented_revision: Arc<AtomicU64>,
    visible_renderer: Arc<AtomicBool>,
    revision: Arc<AtomicU64>,
    shutdown: Arc<AtomicBool>,
    seeks: Arc<SeekControl>,
    force_rgba: Arc<AtomicBool>,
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
    let (tx, rx) = mpsc::channel();
    let (display_events, mut display_waker) = if std::env::var_os("MYVID_HEADLESS_TEST").is_none() {
        readiness_pair()
    } else {
        (None, None)
    };
    // This readiness belongs to Window, not to the optionally hidden Video.
    let (idle_ui_events, mut idle_ui_waker) = readiness_pair();
    let frames: Frames = Default::default();
    let bitmaps: Bitmaps = Default::default();
    let out_bitmaps = bitmaps.clone();
    let present_revision = Arc::new(AtomicU64::new(0));
    let out_present_revision = present_revision.clone();
    let presented_revision = Arc::new(AtomicU64::new(0));
    let visible_renderer = Arc::new(AtomicBool::new(false));
    let out_presented_revision = presented_revision.clone();
    let out_visible_renderer = visible_renderer.clone();
    let revision = Arc::new(AtomicU64::new(0));
    let seeks = Arc::new(SeekControl::default());
    let out_seeks = seeks.clone();
    let shutdown = Arc::new(AtomicBool::new(false));
    let out_shutdown = shutdown.clone();
    let force_rgba = Arc::new(AtomicBool::new(false));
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
            adapter: None,
            status: String::new(),
            pending: vec![],
            provisional: Default::default(),
            names: Default::default(),
            subtitles: Default::default(),
            loaded_subs: Default::default(),
            loaded_path: String::new(),
            cache_view: cache_view::CacheView::default(),
        };
        p.engine.use_seek_control(out_seeks.clone());
        let mut last_snapshot = Instant::now() - Duration::from_secs(1);
        let mut display_activity = p.engine.display_activity();
        let mut initialized = false;
        while !out_shutdown.load(Ordering::Acquire) {
            let dormant_before = !p.engine.has_media() && p.adapter.is_none();
            let work = if !initialized {
                // Publish the initial idle state without delaying a queued Open.
                rx.recv_timeout(Duration::ZERO)
            } else if dormant_before {
                // No demux/presentation work or out-of-band adapter notices
                // exist. All commands, including seeks and shutdown, wake rx.
                rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
            } else {
                rx.recv_timeout(Duration::from_millis(p.engine.pump_interval()))
            };
            initialized = true;
            let changed = match work {
                Ok(Work::Open(raw, forward, epoch)) => {
                    p.engine.set_epoch(epoch);
                    open_player(&mut p, &raw, forward);
                    true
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
                Ok(Work::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => false,
            };
            poll_player(&mut p);
            let sought = if p.engine.has_media() || p.adapter.is_none() {
                if let Some(request) = out_seeks.take(p.engine.source_epoch()) {
                    let _interrupt = out_seeks.enable_io();
                    p.engine.apply_seek(request);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            {
                let _interrupt = out_seeks.enable_io();
                if let Err(e) = p.engine.pump() {
                    p.engine.playback_error(e);
                }
            }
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
                    signal_readiness(waker);
                }
            }
            let path = p.engine.subtitle_path();
            if path != p.loaded_path {
                p.loaded_path = path;
                p.loaded_subs.clear();
                attach_subs(&mut p);
            }
            let dormant_after = !p.engine.has_media() && p.adapter.is_none();
            if changed || sought || dormant_before != dormant_after
                || last_snapshot.elapsed() >= Duration::from_millis(35)
            {
                let source = p.names.get(&p.loaded_path).unwrap_or(&p.loaded_path);
                let mut next = p.engine.snapshot(&p.status, source);
                if dormant_after {
                    next.properties.insert("ui-dormant".into(), "yes".into());
                }
                p.cache_view.update(
                    next.revision,
                    next.serial,
                    &p.loaded_path,
                    p.adapter.as_ref().map(|adapter| adapter.streams.as_ref()),
                    &mut next.properties,
                );
                let retired = output
                    .lock()
                    .ok()
                    .map(|mut out| std::mem::replace(&mut *out, next));
                drop(retired);
                if dormant_before || dormant_after {
                    if let Some(waker) = idle_ui_waker.as_mut() {
                        signal_readiness(waker);
                    }
                }
                last_snapshot = Instant::now();
            }
        }
        p.engine.stop();
    });
    Box::into_raw(Box::new(Frontend {
        frames,
        bitmaps,
        present_revision,
        presented_revision,
        visible_renderer,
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
        front.visible_renderer.store(visible, Ordering::Release);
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
    let Some(front) = frontend(player) else {
        return 0;
    };
    let Ok(number) = input(amount).parse::<f64>() else {
        return 0;
    };
    let source = front.revision.load(Ordering::Acquire);
    let (position, duration) = front
        .snapshot
        .lock()
        .ok()
        .filter(|s| s.revision == source)
        .map_or((0.0, 0.0), |s| {
            let number = |key| {
                s.properties
                    .get(key)
                    .and_then(|n| n.parse::<f64>().ok())
                    .unwrap_or(0.0)
            };
            (number("time-pos"), number("duration"))
        });
    let Some((request, wake)) =
        front
            .seeks
            .offer(source, number, &input(mode), position, duration, || {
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
        let mut properties = s.properties.clone();
        p.seeks
            .project(p.revision.load(Ordering::Acquire), &mut properties);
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
    p.seeks
        .project(p.revision.load(Ordering::Acquire), &mut snapshot.properties);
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
fn archive(s: &str) -> bool {
    s.split(['?', '#'])
        .next()
        .unwrap_or(s)
        .to_ascii_lowercase()
        .ends_with(".zip")
}
#[no_mangle]
pub extern "C" fn my_open(p: *mut c_void, raw: *const c_char, forward: bool) {
    if let Some(p) = frontend(p) {
        p.present_revision.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut bitmap) = p.bitmaps.lock() {
            bitmap.take();
        }
        let epoch = p.revision.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        let _ = p.tx.send(Work::Open(input(raw), forward, epoch));
    }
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
        if self.links == MAX_SUBTITLE_LINKS {
            return if archive_subtitle(name) {
                Ok(())
            } else {
                send(serde_json::json!({"url":path,"name":name,"zip-preview":preview}))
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
            send(serde_json::json!({"url":path,"name":name,"zip-preview":preview}))?;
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
    p.subtitles.remove(url);
    if p.loaded_path == url {
        p.loaded_subs.clear();
    }
    p.engine.revoke_archive_preview(url, follow);
    true
}

fn retire_adapter(p: &mut Player) {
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

fn open_player(p: &mut Player, raw: &str, _forward: bool) {
    p.engine.stop();
    retire_adapter(p);
    p.pending.clear();
    p.names.clear();
    p.subtitles.clear();
    p.loaded_subs.clear();
    p.loaded_path.clear();
    p.status.clear();
    let urls: Vec<_> = raw
        .lines()
        .map(normalize)
        .filter(|s| !s.is_empty())
        .collect();
    if urls.is_empty() {
        return;
    }
    if !urls.iter().any(|s| {
        archive(s)
            || ((s.starts_with("http://") || s.starts_with("https://"))
                && !transport::is_adaptive_manifest(s))
    }) {
        for (i, s) in urls.iter().enumerate() {
            p.engine.add(
                s,
                s,
                i != 0,
                s.starts_with("http://") || s.starts_with("https://"),
            );
        }
        return;
    }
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
            for (i, url) in urls.iter().enumerate() {
                if cancel.load(Ordering::Acquire) {
                    break;
                }
                let remote = url.starts_with("http://") || url.starts_with("https://");
                use transport::RemoteKind::{Adaptive, Media, Zip};
                let kind = if archive(url) {
                    Zip
                } else if remote {
                    transport::remote_kind(url)
                } else {
                    Media
                };
                if kind != Zip && (!remote || kind == Adaptive) {
                    let _ = send(serde_json::json!({"url":url,"name":url,"direct":remote}));
                    continue;
                }
                if remote && kind != Zip {
                    match transport::progressive_ram(url.clone()) {
                        Ok(stream) => {
                            let _ = send(serde_json::json!({"url":stream.url,"name":url}));
                            let mut active = active.lock().unwrap();
                            if !cancel.load(Ordering::Acquire) {
                                active.push(stream);
                            }
                        }
                        Err(e) => {
                            let _ = send(serde_json::json!({"error":e}));
                        }
                    }
                    continue;
                }
                let published = std::cell::RefCell::new(ArchiveEntries::default());
                let revoked = std::cell::Cell::new(false);
                let extract_root = root.join(i.to_string());
                let announce = |name: &str, path: &std::path::Path| {
                    published.borrow_mut().publish(name, path, &tx, &cancel)
                };
                const ARCHIVE_BYTES: u64 = 16 * 1024 * 1024 * 1024;
                let opened = if remote && i == 0 {
                    // Only the archive that can start immediately may throttle
                    // extraction on active playback. Later queued URLs stay CRC-first.
                    transport::extract_remote_with_preview(
                        url,
                        &extract_root,
                        &cancel,
                        ARCHIVE_BYTES,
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
                    if !cancel.load(Ordering::Acquire) && !revoked.get() {
                        let _ = send(serde_json::json!({"error":e}));
                    }
                }
            }
        });
        p.adapter = Some(Adapter {
            epoch,
            rx,
            _temp: temp,
            streams,
            cancelled,
        });
        p.status = "Opening media...".into();
        return;
    }
}

fn attach_subs(p: &mut Player) {
    if p.loaded_path.is_empty() {
        return;
    }
    if let Some(subs) = p.subtitles.get(&p.loaded_path) {
        for sub in subs {
            if !p.loaded_subs.contains(sub) {
                let no_track = p.engine.properties().get("sid").is_none_or(|s| s == "no");
                if p.engine
                    .command("sub-add", sub, if no_track { "select" } else { "auto" })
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
                if let Some(candidate_epoch) = v["zip-preview"].as_u64() {
                    if candidate_epoch != epoch || p.pending.iter().any(|item| item == url) {
                        continue;
                    }
                    p.provisional.insert(url.into(), epoch);
                    p.engine
                        .add_archive_preview(url, name, !p.pending.is_empty());
                } else {
                    p.engine.add(
                        url,
                        name,
                        !p.pending.is_empty(),
                        v["direct"].as_bool().unwrap_or(false),
                    );
                }
                p.names.insert(url.into(), name.into());
                p.pending.push(url.into());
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
            } else if let Some(e) = v["error"].as_str() {
                p.status = e.into();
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
    fn subtitle_credentials_are_escaped_and_reject_header_injection() {
        let auth = SubtitleAuth {
            key: "test-key".into(),
            token: "test-token".into(),
        };
        let body = serde_json::json!({"username":"test","password":"quote\"\\line\n"});
        let config = subtitle_curl_config(&auth, Some(&body)).unwrap();
        assert!(config.contains("Api-Key: test-key"));
        assert!(config.contains("Authorization: Bearer test-token"));
        let encoded = config
            .lines()
            .find_map(|line| line.strip_prefix("data = "))
            .unwrap();
        let decoded: String = serde_json::from_str(encoded).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&decoded).unwrap(), body);
        let invalid = SubtitleAuth {
            key: "key\nheader = evil".into(),
            token: String::new(),
        };
        assert!(subtitle_curl_config(&invalid, None).is_err());
    }
    #[test]
    fn hash_known_value() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join(format!("hash-test-{}", std::process::id()));
        std::fs::write(&path, vec![0u8; 131072]).unwrap();
        assert_eq!(
            movie_hash(path.to_str().unwrap()).as_deref(),
            Some("0000000000020000")
        );
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn urls() {
        assert_eq!(
            normalize(" www.example.org/a b "),
            "https://www.example.org/a%20b"
        );
        assert_eq!(normalize("https://a/b c"), "https://a/b%20c");
        assert!(archive("https://a/B.ZIP?x=1"));
        assert_eq!(normalize("https:/example.org/a"), "https://example.org/a");
    }
}

fn movie_hash(path: &str) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let n = f.metadata().ok()?.len();
    if n < 131072 {
        return None;
    }
    let mut buf = [0u8; 65536];
    let mut sum = n;
    for pos in [0, n - 65536] {
        f.seek(SeekFrom::Start(pos)).ok()?;
        f.read_exact(&mut buf).ok()?;
        for b in buf.chunks_exact(8) {
            sum = sum.wrapping_add(u64::from_le_bytes(b.try_into().ok()?));
        }
    }
    Some(format!("{sum:016x}"))
}
#[derive(Default, Clone)]
struct SubtitleAuth {
    key: String,
    token: String,
}
static SUB_AUTH: std::sync::OnceLock<std::sync::Mutex<SubtitleAuth>> = std::sync::OnceLock::new();
fn auth() -> &'static std::sync::Mutex<SubtitleAuth> {
    SUB_AUTH.get_or_init(|| {
        std::sync::Mutex::new(SubtitleAuth {
            key: std::env::var("OPENSUBTITLES_API_KEY").unwrap_or_default(),
            token: std::env::var("OPENSUBTITLES_TOKEN").unwrap_or_default(),
        })
    })
}
fn api(args: &[&str]) -> Result<Value, String> {
    let a = auth()
        .lock()
        .map_err(|_| "Subtitle settings unavailable")?
        .clone();
    api_with(&a, args, None)
}
fn subtitle_curl_config(a: &SubtitleAuth, body: Option<&Value>) -> Result<String, String> {
    let key = &a.key;
    let mut headers = vec![
        format!("Api-Key: {key}"),
        "User-Agent: myvid v0.1.0".into(),
        "Accept: application/json".into(),
    ];
    if !a.token.is_empty() {
        headers.push(format!("Authorization: Bearer {}", a.token));
    }
    if headers.iter().any(|h| h.contains(['\r', '\n', '"', '\\'])) {
        return Err("Invalid OpenSubtitles credential".into());
    }
    let mut config = String::new();
    for header in headers {
        config.push_str(&format!("header = \"{header}\"\n"));
    }
    if let Some(body) = body {
        let data = serde_json::to_string(&body.to_string()).map_err(|e| e.to_string())?;
        config.push_str(&format!("data = {data}\n"));
    }
    Ok(config)
}
fn api_with(a: &SubtitleAuth, args: &[&str], body: Option<&Value>) -> Result<Value, String> {
    if a.key.is_empty() {
        return Err(
            "OpenSubtitles application key required. Open Account in the subtitle dialog.".into(),
        );
    }
    use std::io::Write;
    let config = subtitle_curl_config(a, body)?;
    let mut child = Command::new("curl")
        .args([
            "--silent",
            "--show-error",
            "--fail-with-body",
            "--max-time",
            "30",
            "--config",
            "-",
        ])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(config.as_bytes())
            .map_err(|e| e.to_string())?;
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_slice(&out.stdout)
        .map_err(|_| String::from_utf8_lossy(&out.stderr).into_owned())?;
    if !out.status.success() {
        return Err(v["message"]
            .as_str()
            .unwrap_or("OpenSubtitles request failed")
            .into());
    }
    Ok(v)
}
#[no_mangle]
pub extern "C" fn my_sub_configure(
    key: *const c_char,
    user: *const c_char,
    password: *const c_char,
) -> *mut c_char {
    let result = (|| -> Result<Value, String> {
        let mut a = auth()
            .lock()
            .map_err(|_| "Subtitle settings unavailable")?
            .clone();
        let key = input(key);
        let user = input(user);
        let password = input(password);
        if !key.is_empty() {
            a.key = key;
            a.token.clear();
        }
        if a.key.is_empty() {
            return Err("An OpenSubtitles application API key is required.".into());
        }
        let mut result = serde_json::json!({"message":"Application key set for this session."});
        if !user.is_empty() {
            let v = api_with(
                &SubtitleAuth {
                    key: a.key.clone(),
                    token: String::new(),
                },
                &[
                    "--request",
                    "POST",
                    "https://api.opensubtitles.com/api/v1/login",
                    "--header",
                    "Content-Type: application/json",
                ],
                Some(&serde_json::json!({"username":user,"password":password})),
            )?;
            a.token = v["token"]
                .as_str()
                .ok_or("Login did not return a token")?
                .to_owned();
            result = serde_json::json!({"message":format!("Signed in. Daily download limit: {}",v["user"]["allowed_downloads"].as_i64().unwrap_or(0))});
        }
        *auth().lock().map_err(|_| "Subtitle settings unavailable")? = a;
        Ok(result)
    })();
    cs(&match result {
        Ok(v) => v,
        Err(e) => serde_json::json!({"error":e}),
    }
    .to_string())
    .into_raw()
}
fn search_subs(
    path: &str,
    query: &str,
    lang: &str,
    season: &str,
    episode: &str,
    hi: bool,
) -> Result<Value, String> {
    let base = "https://api.opensubtitles.com/api/v1/subtitles";
    let lang = format!("languages={lang}");
    let hearing = format!(
        "hearing_impaired={}",
        if hi { "include" } else { "exclude" }
    );
    let common = [
        "--get",
        base,
        "--data-urlencode",
        &lang,
        "--data-urlencode",
        &hearing,
    ];
    if query.is_empty() {
        if let Some(hash) = movie_hash(path) {
            let hash = format!("moviehash={hash}");
            let mut args = common.to_vec();
            args.extend(["--data-urlencode", &hash]);
            let v = api(&args)?;
            if v["data"].as_array().is_some_and(|a| !a.is_empty()) {
                return Ok(v);
            }
        }
    }
    let name = if query.is_empty() {
        std::path::Path::new(path.split('?').next().unwrap_or(path))
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(path)
    } else {
        query
    };
    let q = format!("query={name}");
    let s = format!("season_number={season}");
    let e = format!("episode_number={episode}");
    let mut args = common.to_vec();
    args.extend(["--data-urlencode", &q]);
    if !season.is_empty() {
        args.extend(["--data-urlencode", &s])
    }
    if !episode.is_empty() {
        args.extend(["--data-urlencode", &e])
    }
    api(&args)
}
fn download_sub(id: &str) -> Result<String, String> {
    let id: u64 = id.parse().map_err(|_| "Invalid subtitle ID")?;
    let base = cache_root().join("subtitles");
    for ext in ["srt", "ass", "ssa", "vtt", "sub"] {
        let path = base.join(format!("{id}.{ext}"));
        if path.is_file() {
            return Ok(path.to_string_lossy().into_owned());
        }
    }
    let body = format!("{{\"file_id\":{id}}}");
    let v = api(&[
        "--request",
        "POST",
        "https://api.opensubtitles.com/api/v1/download",
        "--header",
        "Content-Type: application/json",
        "--data",
        &body,
    ])?;
    let link = v["link"].as_str().ok_or("No download link")?;
    if !link.starts_with("https://") {
        return Err("Invalid download link".into());
    }
    std::fs::create_dir_all(&base).map_err(|e| e.to_string())?;
    let ext = std::path::Path::new(v["file_name"].as_str().unwrap_or("subtitle.srt"))
        .extension()
        .and_then(|s| s.to_str())
        .filter(|s| matches!(*s, "srt" | "ass" | "ssa" | "vtt" | "sub"))
        .unwrap_or("srt");
    let path = base.join(format!("{id}.{ext}"));
    let tmp = path.with_extension("part");
    let status = Command::new("curl")
        .args([
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--proto",
            "=https",
            "--max-time",
            "60",
            "--max-filesize",
            "10485760",
            "--output",
        ])
        .arg(&tmp)
        .arg(link)
        .status()
        .map_err(|e| e.to_string())?;
    if !status.success() {
        let _ = std::fs::remove_file(&tmp);
        return Err("Subtitle download failed".into());
    }
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    Ok(path.to_string_lossy().into_owned())
}
#[no_mangle]
pub extern "C" fn my_sub_search(
    path: *const c_char,
    query: *const c_char,
    lang: *const c_char,
    season: *const c_char,
    episode: *const c_char,
    hi: bool,
) -> *mut c_char {
    let result = search_subs(
        &input(path),
        &input(query),
        &input(lang),
        &input(season),
        &input(episode),
        hi,
    );
    cs(&match result {
        Ok(v) => v,
        Err(e) => serde_json::json!({"error":e}),
    }
    .to_string())
    .into_raw()
}
#[no_mangle]
pub extern "C" fn my_sub_download(id: *const c_char) -> *mut c_char {
    cs(&match download_sub(&input(id)) {
        Ok(path) => serde_json::json!({"path":path}),
        Err(e) => serde_json::json!({"error":e}),
    }
    .to_string())
    .into_raw()
}

#[cfg(test)]
#[path = "../tests/support/controller.rs"]
mod controller_tests;
