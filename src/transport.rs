// Native ZIP/RAR extraction, with bounded streaming reads and no scripting runtime.
use std::{
    ffi::{c_char, c_void, CStr, CString},
    io::{Read, Write},
    path::{Path, PathBuf},
};
#[path = "transport/byte_cache.rs"]
mod byte_cache;
use byte_cache::ByteCache;
pub(crate) use byte_cache::CacheStats;

#[link(name = "archive")]
extern "C" {
    fn archive_read_new() -> *mut c_void;
    fn archive_read_support_format_zip(a: *mut c_void) -> i32;
    fn archive_read_support_format_rar(a: *mut c_void) -> i32;
    fn archive_read_support_format_rar5(a: *mut c_void) -> i32;
    fn archive_format(a: *mut c_void) -> i32;
    fn archive_read_open(
        a: *mut c_void,
        client: *mut c_void,
        open: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32>,
        read: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *mut *const c_void) -> isize>,
        close: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32>,
    ) -> i32;
    fn archive_read_open_filename(a: *mut c_void, p: *const c_char, b: usize) -> i32;
    fn archive_read_next_header(a: *mut c_void, e: *mut *mut c_void) -> i32;
    fn archive_entry_pathname(e: *mut c_void) -> *const c_char;
    fn archive_entry_filetype(e: *mut c_void) -> u32;
    fn archive_entry_size_is_set(e: *mut c_void) -> i32;
    fn archive_entry_size(e: *mut c_void) -> i64;
    fn archive_read_data(a: *mut c_void, b: *mut c_void, n: usize) -> isize;
    fn archive_read_free(a: *mut c_void) -> i32;
}
struct Archive(*mut c_void);
impl Drop for Archive {
    fn drop(&mut self) {
        if self.0.is_null() {
            return;
        }
        unsafe {
            archive_read_free(self.0);
        }
    }
}
// Application-owned transfer blocks; libcurl and libarchive own their internal buffers.
const IO_BLOCK: usize = 16 * 1024;
const ZIP_BLOCKS: usize = 2;
const ARCHIVE_PROBE_BYTES: usize = 8;
const ARCHIVE_FORMAT_ZIP: i32 = 0x50000;
const ARCHIVE_FORMAT_BASE_MASK: i32 = 0xff0000;

fn archive_signature(bytes: &[u8]) -> bool {
    bytes.starts_with(b"PK\x03\x04")
        || bytes.starts_with(b"PK\x05\x06")
        || bytes.starts_with(b"Rar!\x1a\x07\x00")
        || bytes.starts_with(b"Rar!\x1a\x07\x01\x00")
}

fn hls_signature(bytes: &[u8]) -> bool {
    bytes.starts_with(b"#EXTM3U\n") || bytes.starts_with(b"#EXTM3U\r\n")
}

// Call this on the adapter worker, never the UI or playback actor. Do not
// open non-regular paths (e.g. a pipe supplied as a local media source).
pub(crate) fn local_archive(path: &Path) -> bool {
    if !std::fs::metadata(path).is_ok_and(|meta| meta.is_file()) {
        return false;
    }
    let Ok(file) = std::fs::File::open(path) else { return false; };
    let mut bytes = [0; ARCHIVE_PROBE_BYTES];
    let mut reader = file.take(ARCHIVE_PROBE_BYTES as u64);
    let mut n = 0;
    while n < bytes.len() {
        match reader.read(&mut bytes[n..]) {
            Ok(0) => break,
            Ok(read) => n += read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return false,
        }
    }
    archive_signature(&bytes[..n])
}

pub fn extract(path: &Path, dir: &Path, depth: u8) -> Result<Vec<(String, PathBuf)>, String> {
    extract_cancelled(path, dir, depth, &std::sync::atomic::AtomicBool::new(false))
}

/// A temporary streaming identity is distinct from a verified extracted file.
pub enum ZipPreviewEvent<'a> {
    Started { name: &'a str, stream: Progressive },
    Verified { url: &'a str, path: &'a Path },
    Revoked { url: &'a str },
}
struct ZipPreview<'a> {
    lease: std::sync::Arc<dyn Send + Sync>,
    notify: &'a mut dyn FnMut(ZipPreviewEvent<'_>) -> Result<(), String>,
    used: bool,
}
struct PreviewWriter {
    state: Arc<CacheState>,
    stop: Arc<AtomicBool>,
    url: String,
    length: u64,
    written: u64,
}
impl PreviewWriter {
    fn new(
        file: &std::fs::File,
        name: &str,
        length: u64,
        preview: &mut ZipPreview<'_>,
    ) -> Result<Self, String> {
        use std::sync::Condvar;
        let hub = cache_hub()?;
        let state = Arc::new((
            Mutex::new(Transfer {
                length: Some(length),
                admitted: true,
                ..Transfer::default()
            }),
            Condvar::new(),
        ));
        let stop = Arc::new(AtomicBool::new(false));
        let cache = Arc::new(ByteCache::new()); // ID only; this endpoint never allocates cached payload.
        let id = cache.id();
        let endpoint = Arc::new(CacheEndpoint {
            state: state.clone(),
            stop: stop.clone(),
            cache,
            file: Some(file.try_clone().map_err(|e| e.to_string())?),
            _file_lease: Some(preview.lease.clone()),
            seek_entity: Arc::new(OnceLock::new()),
            seek_generation: AtomicU64::new(0),
            range_unsupported: AtomicBool::new(true),
            cold_refused: AtomicBool::new(false),
            relay_slot: Mutex::new(()),
            readers: AtomicUsize::new(0),
            begin: Mutex::new(None),
        });
        hub.routes
            .lock()
            .unwrap()
            .insert(id, Arc::downgrade(&endpoint));
        let url = format!("http://{}/media/{id}", hub.address);
        (preview.notify)(ZipPreviewEvent::Started {
            name,
            stream: Progressive {
                url: url.clone(),
                endpoint,
                admitted_hls: false,
            },
        })?;
        preview.used = true;
        Ok(Self {
            state,
            stop,
            length,
            url,
            written: 0,
        })
    }

    fn write(
        &mut self,
        file: &mut std::fs::File,
        bytes: &[u8],
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<(), String> {
        use std::{sync::atomic::Ordering, time::Duration};
        let end = self
            .written
            .checked_add(bytes.len() as u64)
            .filter(|end| *end <= self.length)
            .ok_or("ZIP entry exceeds declared size")?;
        let mut state = self.state.0.lock().unwrap();
        while end > state.demand.saturating_add(CACHE_READ_AHEAD) {
            if self.stop.load(Ordering::Acquire) || cancel.load(Ordering::Acquire) {
                return Err("ZIP preview cancelled".into());
            }
            state = self
                .state
                .1
                .wait_timeout(state, Duration::from_millis(50))
                .unwrap()
                .0;
        }
        if self.stop.load(Ordering::Acquire) || cancel.load(Ordering::Acquire) {
            return Err("ZIP preview cancelled".into());
        }
        drop(state);
        file.write_all(bytes).map_err(|e| e.to_string())?;
        self.written = end;
        // A reader must not observe a successful Content-Length body before CRC.
        let mut state = self.state.0.lock().unwrap();
        state.frontier = end.min(self.length - 1);
        self.state.1.notify_all();
        Ok(())
    }

    fn finish(&self, valid: bool) {
        let mut state = self.state.0.lock().unwrap();
        if valid {
            state.frontier = self.length;
        }
        state.done = true;
        state.failed = !valid;
        self.state.1.notify_all();
    }
}
impl Drop for PreviewWriter {
    fn drop(&mut self) {
        let mut state = self.state.0.lock().unwrap();
        if !state.done {
            state.done = true;
            state.failed = true;
            self.state.1.notify_all();
        }
    }
}

const ZIP_ENTRIES: u32 = 8192;
const ZIP_NAME_BYTES: usize = 4096;
const ZIP_WIRE_OVERHEAD: u64 = 64 * 1024 * 1024;

struct ZipBudget {
    bytes: u64,
    entries: u32,
}

impl ZipBudget {
    fn new(bytes: u64) -> Self {
        Self {
            bytes,
            entries: ZIP_ENTRIES,
        }
    }
}

pub fn extract_cancelled(
    path: &Path,
    dir: &Path,
    depth: u8,
    cancelled: &std::sync::atomic::AtomicBool,
) -> Result<Vec<(String, PathBuf)>, String> {
    let mut entries =
        extract_local_streaming(path, dir, depth, cancelled, u64::MAX, |_, _| Ok(()))?;
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(entries)
}

/// Publish validated entries in archive order, without waiting for later entries.
pub fn extract_local_streaming(
    path: &Path,
    dir: &Path,
    depth: u8,
    cancelled: &std::sync::atomic::AtomicBool,
    max_extracted_bytes: u64,
    mut on_entry: impl FnMut(&str, &Path) -> Result<(), String>,
) -> Result<Vec<(String, PathBuf)>, String> {
    extract_file(
        path,
        dir,
        depth,
        cancelled,
        &mut ZipBudget::new(max_extracted_bytes),
        &mut [0; IO_BLOCK],
        &mut on_entry,
        None,
    )
}

fn extract_file(
    path: &Path,
    dir: &Path,
    depth: u8,
    cancelled: &std::sync::atomic::AtomicBool,
    budget: &mut ZipBudget,
    buffer: &mut [u8; IO_BLOCK],
    on_entry: &mut dyn FnMut(&str, &Path) -> Result<(), String>,
    preview: Option<&mut ZipPreview<'_>>,
) -> Result<Vec<(String, PathBuf)>, String> {
    use std::sync::atomic::Ordering;
    if cancelled.load(Ordering::Acquire) {
        return Err("Archive extraction cancelled".into());
    }
    if depth > 8 {
        return Err("Archive nesting exceeds 8".into());
    }
    let name = CString::new(path.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
    let a = new_archive()?;
    if unsafe { archive_read_open_filename(a.0, name.as_ptr(), IO_BLOCK) } != 0 {
        return Err("Cannot open ZIP/RAR archive".into());
    }
    extract_entries(&a, dir, depth, cancelled, budget, buffer, on_entry, preview)
}

fn new_archive() -> Result<Archive, String> {
    let a = Archive(unsafe { archive_read_new() });
    if a.0.is_null() {
        return Err("archive allocation failed".into());
    }
    // Register only the supported archive families. Libarchive bids on the
    // actual bytes, independently of the path, server MIME and prefix probe.
    if unsafe { archive_read_support_format_zip(a.0) } != 0
        || unsafe { archive_read_support_format_rar(a.0) } != 0
        || unsafe { archive_read_support_format_rar5(a.0) } != 0
    {
        return Err("ZIP/RAR archive support unavailable".into());
    }
    Ok(a)
}

// Probe bytes from this exact member, not its extension or the enclosing
// HTTP Content-Type. The existing reusable extraction block provides both
// the bounded prefix and the zero padding required by libavformat.
fn read_member_prefix(
    archive: &Archive, buffer: &mut [u8; IO_BLOCK], mut read: usize, limit: usize,
    cancelled: &std::sync::atomic::AtomicBool,
) -> Result<usize, String> {
    use std::sync::atomic::Ordering;
    while read < limit {
        if cancelled.load(Ordering::Acquire) { return Err("Archive extraction cancelled".into()); }
        let n = unsafe { archive_read_data(archive.0, buffer[read..limit].as_mut_ptr().cast(), limit-read) };
        if n < 0 { return Err("Archive extraction failed".into()); }
        if n == 0 { break; }
        read += n as usize;
    }
    Ok(read)
}

/// An unknown or archive-like filename may identify real ordinary media.
/// Do not use extension-biased probing, open a demuxer, or admit playlists,
/// manifests, side references or arbitrary raw-data formats as members.
fn probe_member_media(buffer: &mut [u8; IO_BLOCK], len: usize) -> Option<&'static str> {
    use ffmpeg_next::ffi::*;
    let padding = AVPROBE_PADDING_SIZE as usize;
    if len == 0 || len > buffer.len().saturating_sub(padding) { return None; }
    buffer[len..len+padding].fill(0);
    let probe = AVProbeData {
        filename: c"".as_ptr(), buf: buffer.as_mut_ptr(), buf_size: len as i32,
        mime_type: std::ptr::null(),
    };
    let mut score = 0;
    let format = unsafe { av_probe_input_format3(&probe, 1, &mut score).as_ref()? };
    if score <= AVPROBE_SCORE_MAX / 4 || format.name.is_null() { return None; }
    // Only existing ordinary playable container families, with a safe
    // canonical local suffix. FFmpeg still verifies the actual streams.
    match unsafe { CStr::from_ptr(format.name).to_bytes() } {
        b"matroska,webm" => Some("mkv"),
        b"mov,mp4,m4a,3gp,3g2,mj2" => Some("mp4"),
        b"avi" => Some("avi"),
        b"mpegts" => Some("ts"),
        b"mpeg" => Some("mpg"),
        b"mp3" => Some("mp3"),
        b"flac" => Some("flac"),
        b"ogg" => Some("ogg"),
        b"wav" => Some("wav"),
        b"asf" => Some("wmv"),
        b"aac" => Some("aac"),
        _ => None,
    }
}

fn extract_entries(
    a: &Archive,
    dir: &Path,
    depth: u8,
    cancelled: &std::sync::atomic::AtomicBool,
    budget: &mut ZipBudget,
    buffer: &mut [u8; IO_BLOCK],
    on_entry: &mut dyn FnMut(&str, &Path) -> Result<(), String>,
    mut preview: Option<&mut ZipPreview<'_>>,
) -> Result<Vec<(String, PathBuf)>, String> {
    use std::sync::atomic::Ordering;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut result = Vec::new();
    let mut index = 0;
    loop {
        if cancelled.load(Ordering::Acquire) {
            return Err("Archive extraction cancelled".into());
        }
        let mut entry = std::ptr::null_mut();
        let status = unsafe { archive_read_next_header(a.0, &mut entry) };
        if status == 1 {
            break;
        }
        if status != 0 {
            return Err("Invalid archive header".into());
        }
        budget.entries = budget
            .entries
            .checked_sub(1)
            .ok_or("Archive entry count exceeds limit")?;
        if unsafe { archive_entry_filetype(entry) } != 0o100000 {
            continue;
        }
        let raw = unsafe { archive_entry_pathname(entry) };
        if raw.is_null() {
            continue;
        }
        let raw = unsafe { CStr::from_ptr(raw) };
        if raw.to_bytes().len() > ZIP_NAME_BYTES {
            return Err("Archive entry name exceeds limit".into());
        }
        let name = raw.to_string_lossy();
        let mut ext = name.rsplit_once('.').map_or(String::new(), |(_, ext)| ext.to_ascii_lowercase());
        // Always examine the genuine nested archive signature, even for
        // names previously skipped. For a recognized ordinary filename,
        // keep its existing selection/preview policy; for other names,
        // only a positively probed ordinary container earns extraction.
        let mut prefetched = read_member_prefix(a,buffer,0,ARCHIVE_PROBE_BYTES,cancelled)?;
        let nested = archive_signature(&buffer[..prefetched]);
        if nested {
            ext = if buffer[..prefetched].starts_with(b"Rar!") { "rar" } else { "zip" }.into();
        } else if !matches!(ext.as_str(),
            "mkv" | "mp4" | "webm" | "avi" | "mov" | "m4v" | "ts" | "mpg" | "mpeg" |
            "mp3" | "flac" | "m4a" | "ogg" | "wav" | "wmv" | "vob" |
            "srt" | "ass" | "ssa" | "vtt")
        {
            let limit = IO_BLOCK - ffmpeg_next::ffi::AVPROBE_PADDING_SIZE as usize;
            // No extraction/file creation if this bounded, filename-free
            // probe cannot establish an ordinary supported media container.
            prefetched = read_member_prefix(a,buffer,prefetched,limit,cancelled)?;
            let Some(detected) = probe_member_media(buffer,prefetched) else { continue; };
            ext = detected.into();
        }
        index += 1;
        let target = dir.join(format!("{index}.{ext}"));
        // Keep the existing provisional ZIP CRC contract. RAR entries
        // are published only after extraction and integrity checks finish.
        let known_len = if !nested && depth == 0
            && unsafe { archive_format(a.0) } & ARCHIVE_FORMAT_BASE_MASK == ARCHIVE_FORMAT_ZIP
            && matches!(ext.as_str(), "mkv" | "webm" | "mp4" | "mov" | "m4v" | "ts")
            && unsafe { archive_entry_size_is_set(entry) } != 0
        {
            u64::try_from(unsafe { archive_entry_size(entry) })
                .ok()
                .filter(|len| *len > CACHE_READ_AHEAD && *len <= budget.bytes)
        } else {
            None
        };
        let preview_length = known_len.filter(|_| preview.as_ref().is_some_and(|p| !p.used));
        // A preview-ineligible short entry will be verified by libarchive
        // normally. An eligible large declaration cannot be shorter than
        // its initial signature, and no provisional endpoint was published.
        if preview_length.is_some() && prefetched < ARCHIVE_PROBE_BYTES {
            return Err("ZIP entry is shorter than declared".into());
        }
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(|e| e.to_string())?;
        let mut writer = match preview_length.zip(preview.as_deref_mut().filter(|p| !p.used)) {
            Some((length, preview)) => match PreviewWriter::new(&file, &name, length, preview) {
                Ok(writer) => Some(writer),
                Err(error) => {
                    let _ = std::fs::remove_file(&target);
                    return Err(error);
                }
            },
            None => None,
        };
        let written = (|| loop {
            if cancelled.load(Ordering::Acquire) {
                return Err("Archive extraction cancelled".into());
            }
            // The prefix was consumed from libarchive, not from a second
            // stream. Feed it through the same budget/write/CRC path once.
            let n = if prefetched != 0 {
                std::mem::take(&mut prefetched) as isize
            } else {
                unsafe { archive_read_data(a.0, buffer.as_mut_ptr().cast(), buffer.len()) }
            };
            if n == 0 {
                if writer
                    .as_ref()
                    .is_some_and(|writer| writer.written != writer.length)
                {
                    return Err("ZIP entry is shorter than declared".into());
                }
                return Ok(());
            }
            if n < 0 {
                return Err("Archive extraction failed".into());
            }
            if n as u64 > budget.bytes {
                return Err("Archive extraction disk budget exhausted".into());
            }
            budget.bytes -= n as u64;
            if let Some(writer) = &mut writer {
                writer.write(&mut file, &buffer[..n as usize], cancelled)?;
            } else {
                file.write_all(&buffer[..n as usize])
                    .map_err(|e| e.to_string())?;
            }
        })();
        drop(file);
        let written = written.and_then(|()| {
            if cancelled.load(Ordering::Acquire) {
                Err("Archive extraction cancelled".into())
            } else {
                Ok(())
            }
        });
        if let Err(error) = written {
            if let Some(writer) = writer {
                writer.finish(false);
                if let Some(preview) = preview.as_deref_mut() {
                    let _ = (preview.notify)(ZipPreviewEvent::Revoked { url: &writer.url });
                }
            }
            let _ = std::fs::remove_file(&target);
            return Err(error);
        }
        if let Some(writer) = writer {
            writer.finish(true);
            if let Some(preview) = preview.as_deref_mut() {
                (preview.notify)(ZipPreviewEvent::Verified {
                    url: &writer.url,
                    path: &target,
                })?;
            }
            result.push((name.into_owned(), target));
            continue;
        }
        if nested {
            if let Some(preview) = preview.as_deref_mut() {
                preview.used = true;
            }
            let inner = extract_file(
                &target,
                &dir.join(format!("nested-{index}")),
                depth + 1,
                cancelled,
                budget,
                buffer,
                on_entry,
                None,
            );
            let _ = std::fs::remove_file(&target);
            result.extend(inner?);
        } else {
            if !matches!(ext.as_str(), "srt" | "ass" | "ssa" | "vtt") {
                if let Some(preview) = preview.as_deref_mut() {
                    preview.used = true;
                }
            }
            if let Err(error) = on_entry(&name, &target) {
                let _ = std::fs::remove_file(&target);
                return Err(error);
            }
            result.push((name.into_owned(), target));
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    // Telemetry intentionally uses try_lock in production so the GUI can
    // never block on transport writes. Parallel unit tests share the pool;
    // wait for a coherent sample, then assert its actual contents.
    fn coherent_cache_stats(cache: &Progressive) -> CacheStats {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        loop {
            if let Some(stats) = cache.cache_stats() {
                return stats;
            }
            assert!(std::time::Instant::now() < deadline, "cache stats remained contended");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    #[test]
    fn dormant_routes_share_one_hub_and_start_no_writer() {
        let routes: Vec<_> = (0..256)
            .map(|i| progressive_ram(format!("http://127.0.0.1:9/queued-{i}.mp4")).unwrap())
            .collect();
        let base = routes[0].url.split("/media/").next().unwrap();
        assert!(routes.iter().all(|route| route.url.starts_with(base)
            && route.endpoint.begin.lock().unwrap().is_some()
            && !route.endpoint.state.0.lock().unwrap().admitted
            && coherent_cache_stats(route).source_allocated_bytes == 0));
        let (_, id) = routes[0].url.rsplit_once('/').unwrap();
        let id = id.parse::<u64>().unwrap();
        drop(routes);
        assert!(!cache_hub()
            .unwrap()
            .routes
            .lock()
            .unwrap()
            .contains_key(&id));
    }

    #[test]
    fn progressive_seek_requires_exact_live_verified_route() {
        let route = progressive_ram("http://127.0.0.1:9/movie.mp4".into()).unwrap();
        assert!(!verified_progressive_seek(&route.url));
        let ep = &route.endpoint;
        let entity = SeekEntity {
            url: CString::new("http://127.0.0.1:9/movie.mp4").unwrap(),
            validator: RangeValidator::Tag("\"v1\"".into()),
            length: 123,
        };
        assert!(ep.seek_entity.set(entity).is_ok());
        {
            let mut state = ep.state.0.lock().unwrap();
            state.admitted = true;
            state.length = Some(123);
            assert!(!verified_progressive_seek(&route.url), "must not block on state");
        }
        let verify = || {
            let start = std::time::Instant::now();
            while !verified_progressive_seek(&route.url) {
                assert!(start.elapsed() < std::time::Duration::from_secs(1));
                std::thread::yield_now();
            }
        };
        verify();
        for path in [format!("{}?extra", route.url), format!("{}/more", route.url),
            route.url.replacen("http:", "https:", 1),
            route.url.replace("127.0.0.1", "127.0.0.2")] {
            assert!(!verified_progressive_seek(&path));
        }
        {
            let mut state = ep.state.0.lock().unwrap();
            state.range_health = RangeHealth::Retrying;
        }
        assert!(!verified_progressive_seek(&route.url));
        {
            let mut state = ep.state.0.lock().unwrap();
            state.range_health = RangeHealth::Failed;
        }
        assert!(!verified_progressive_seek(&route.url));
        {
            let mut state = ep.state.0.lock().unwrap();
            state.range_health = RangeHealth::Ready;
        }
        verify();
        ep.range_unsupported.store(true, Ordering::Release);
        assert!(!verified_progressive_seek(&route.url));
        ep.range_unsupported.store(false, Ordering::Release);
        {
            let mut state = ep.state.0.lock().unwrap();
            state.identity_refused = true;
        }
        assert!(!verified_progressive_seek(&route.url));
        let path = route.url.clone();
        drop(route);
        assert!(!verified_progressive_seek(&path));

        for validator in [RangeValidator::Modified("Thu, 01 Jan 1970 00:00:00 GMT".into()),
            RangeValidator::Tag("W/\"weak\"".into())] {
            let other = progressive_ram("http://127.0.0.1:9/movie.mp4".into()).unwrap();
            assert!(other.endpoint.seek_entity.set(SeekEntity {
                url: CString::new("http://127.0.0.1:9/movie.mp4").unwrap(),
                validator, length: 123,
            }).is_ok());
            {
                let mut state = other.endpoint.state.0.lock().unwrap();
                state.admitted = true;
                state.length = Some(123);
            }
            assert!(!verified_progressive_seek(&other.url));
        }
    }

    #[test]
    fn media_suffixes_avoid_probes_and_unknown_manifest_can_use_final_mime() {
        use std::{io::Read, net::TcpListener, time::Duration};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let url = format!("http://{address}");
        assert!(remote_kind(&format!("{url}/file.MP4?key=1")) == RemoteKind::Media);
        assert!(remote_kind(&format!("{url}/file.m3u8?key=1")) == RemoteKind::Adaptive);
        assert!(remote_hint(&format!("{url}/file.m3u8?key=1")) == RemoteKind::Adaptive);
        assert!(remote_hint(&format!("{url}/manifest.mpd?key=1")) == RemoteKind::Adaptive);
        assert!(archive_filename("/file.ZIP"));
        listener.set_nonblocking(true).unwrap();
        assert!(listener.accept().is_err());
        listener.set_nonblocking(false).unwrap();
        let peer = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                stream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            assert!(request.starts_with(b"HEAD /lookup "));
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/dash+xml\r\nContent-Length: 0\r\n\r\n").unwrap();
        });
        assert!(remote_kind(&format!("{url}/lookup")) == RemoteKind::Adaptive);
        peer.join().unwrap();
    }

    #[test]
    fn rejects_invalid_archive() {
        let dir = std::env::temp_dir().join(format!("myvid-zip-{}", std::process::id()));
        assert!(extract(Path::new("/nonexistent.zip"), &dir, 0).is_err());
        std::fs::remove_dir_all(dir).ok();
    }
    fn loopback(body: &'static [u8]) -> (String, std::thread::JoinHandle<()>) {
        use std::io::Read;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/sample", listener.local_addr().unwrap());
        let done = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .unwrap();
            let mut request = Vec::new();
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") && request.len() < 16_384 {
                stream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            assert!(request.starts_with(b"GET "));
            stream.write_all(body).unwrap();
        });
        (url, done)
    }

    fn local_request(url: &str, headers: &str) -> String {
        use std::io::Read;
        let (host, path) = url
            .strip_prefix("http://")
            .unwrap()
            .split_once('/')
            .unwrap();
        let mut stream = std::net::TcpStream::connect(host).unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        write!(
            stream,
            "GET /{path} HTTP/1.1\r\nHost: {host}\r\n{headers}\r\n"
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    }

    fn tmp_path(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!("myvid-transport-{}-{label}", std::process::id()))
    }

    #[test]
    fn unvalidated_far_range_preserves_sequential_reader() {
        use std::{io::Read,net::TcpListener,sync::mpsc,time::Duration};
        let listener=TcpListener::bind("127.0.0.1:0").unwrap();
        let source=format!("http://{}/redirect.mkv",listener.local_addr().unwrap());
        let (release,wait)=mpsc::channel();
        let origin=std::thread::spawn(move||{
            let (mut stream,_)=listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
            let mut request=Vec::new();
            while !request.ends_with(b"\r\n\r\n") && request.len()<16384{
                let mut byte=[0];stream.read_exact(&mut byte).unwrap();request.push(byte[0]);
            }
            assert!(request.starts_with(b"GET /redirect.mkv "));
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/zip\r\nAccept-Ranges: bytes\r\nContent-Length: 1048576\r\nConnection: close\r\n\r\nHEAD").unwrap();
            wait.recv_timeout(Duration::from_secs(4)).unwrap();
            stream.write_all(b"BODY").unwrap();
        });
        let c=progressive_ram(source).unwrap();
        // A cold random first GET does not acquire HEAD-prefetch authority,
        // even when its origin has already delivered a few initial bytes.
        assert!(local_request(&c.url,"Range: bytes=900000-\r\n").starts_with("HTTP/1.1 409"));
        assert_eq!(c.endpoint.seek_generation.load(Ordering::Acquire),0);
        assert!(!c.endpoint.state.0.lock().unwrap().header_prefetch);
        assert!(take_cold_range_refusal(&c.url));
        let (host,path)=c.url.strip_prefix("http://").unwrap().split_once('/').unwrap();
        let mut primary=TcpStream::connect(host).unwrap();
        primary.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
        write!(primary,"GET /{path} HTTP/1.1\r\nHost: {host}\r\nRange: bytes=0-\r\n\r\n").unwrap();
        let mut header=Vec::new();
        while !header.ends_with(b"\r\n\r\n"){
            let mut b=[0];primary.read_exact(&mut b).unwrap();header.push(b[0]);
        }
        assert!(header.starts_with(b"HTTP/1.1 206"));
        let mut data=[0;4];primary.read_exact(&mut data).unwrap();assert_eq!(&data,b"HEAD");
        let generation=c.endpoint.seek_generation.load(Ordering::Acquire);
        assert!(local_request(&c.url,"Range: bytes=900000-\r\n").starts_with("HTTP/1.1 409"));
        assert_eq!(c.endpoint.seek_generation.load(Ordering::Acquire),generation);
        assert!(unavailable_unverified_cut(&c.url,900000));
        assert!(!unavailable_unverified_cut(&c.url,0));
        assert!(take_cold_range_refusal(&c.url));
        assert!(!take_cold_range_refusal(&c.url));
        assert!(c.endpoint.state.0.lock().unwrap().demand<=4);
        release.send(()).unwrap();
        primary.read_exact(&mut data).unwrap();assert_eq!(&data,b"BODY");
        origin.join().unwrap();
    }


    #[test]
    fn zip_idle_clock_counts_real_inactivity_not_blocked_output() {
        use std::time::{Duration, Instant};
        let limit = Duration::from_secs(30);
        let mut clock = ZipActivity::new(limit);
        let start = Instant::now();
        clock.received(start);
        assert!(!clock.expired(start + limit - Duration::from_millis(1)));
        assert!(clock.expired(start + limit));

        // While the output callback waits for a free archive block, libcurl
        // cannot call progress on that same easy handle. Its return publishes
        // actual bytes and refreshes the clock after the intentional wait.
        let resumed = start + Duration::from_secs(3600);
        clock.received(resumed);
        assert!(!clock.expired(resumed));
        assert!(!clock.expired(resumed + limit - Duration::from_millis(1)));
        assert!(clock.expired(resumed + limit));
        // A trickle of actual origin bytes gets a fresh interval; an idle
        // progress callback itself does not change the recorded instant.
        let trickle = resumed + limit - Duration::from_secs(1);
        clock.received(trickle);
        assert!(!clock.expired(resumed + limit));
        assert!(clock.expired(trickle + limit));
    }

    // Two stored ZIP entries with standards-compliant CRCs, central
    // directory and exact lengths. No external fixture or compression
    // tool is needed. The second entry is larger than the two-block pipe.
    fn stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        fn u16le(v: &mut Vec<u8>, n: u16) {
            v.extend_from_slice(&n.to_le_bytes());
        }
        fn u32le(v: &mut Vec<u8>, n: u32) {
            v.extend_from_slice(&n.to_le_bytes());
        }
        let mut out = Vec::new();
        let mut directory = Vec::new();
        for &(name, data) in entries {
            let mut crc = !0u32;
            for &b in data {
                crc ^= b as u32;
                for _ in 0..8 {
                    crc = (crc >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(crc & 1));
                }
            }
            crc = !crc;
            let offset = out.len() as u32;
            u32le(&mut out, 0x04034b50);
            for n in [20, 0, 0, 0, 0] { u16le(&mut out, n); }
            for n in [crc, data.len() as u32, data.len() as u32] { u32le(&mut out, n); }
            u16le(&mut out, name.len() as u16);
            u16le(&mut out, 0);
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(data);

            u32le(&mut directory, 0x02014b50);
            for n in [20, 20, 0, 0, 0, 0] { u16le(&mut directory, n); }
            for n in [crc, data.len() as u32, data.len() as u32] { u32le(&mut directory, n); }
            for n in [name.len() as u16, 0, 0, 0, 0] { u16le(&mut directory, n); }
            u32le(&mut directory, 0);
            u32le(&mut directory, offset);
            directory.extend_from_slice(name.as_bytes());
        }
        let directory_start = out.len() as u32;
        out.extend_from_slice(&directory);
        u32le(&mut out, 0x06054b50);
        for n in [0, 0, entries.len() as u16, entries.len() as u16] { u16le(&mut out, n); }
        u32le(&mut out, directory.len() as u32);
        u32le(&mut out, directory_start);
        u16le(&mut out, 0);
        out
    }

    // Minimal original stored RAR4 archive, including header and payload CRCs.
    fn stored_rar(entries: &[(&str, &[u8])]) -> Vec<u8> {
        fn crc32(bytes: &[u8]) -> u32 {
            let mut crc = !0u32;
            for &b in bytes {
                crc ^= b as u32;
                for _ in 0..8 {
                    crc = (crc >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(crc & 1));
                }
            }
            !crc
        }
        fn header(out: &mut Vec<u8>, kind: u8, flags: u16, body: &[u8]) {
            let mut bytes = vec![kind];
            bytes.extend_from_slice(&flags.to_le_bytes());
            bytes.extend_from_slice(&((7 + body.len()) as u16).to_le_bytes());
            bytes.extend_from_slice(body);
            out.extend_from_slice(&(crc32(&bytes) as u16).to_le_bytes());
            out.extend_from_slice(&bytes);
        }
        let mut out = b"Rar!\x1a\x07\x00".to_vec();
        header(&mut out, 0x73, 0, &[0; 6]);
        for &(name, data) in entries {
            let mut file = vec![];
            file.extend_from_slice(&(data.len() as u32).to_le_bytes());
            file.extend_from_slice(&(data.len() as u32).to_le_bytes());
            file.push(3); // Unix
            file.extend_from_slice(&crc32(data).to_le_bytes());
            file.extend_from_slice(&0u32.to_le_bytes());
            file.extend_from_slice(&[20, 0x30]); // unpack version, stored method
            file.extend_from_slice(&(name.len() as u16).to_le_bytes());
            file.extend_from_slice(&0o100644u32.to_le_bytes());
            file.extend_from_slice(name.as_bytes());
            header(&mut out, 0x74, 0x8000, &file);
            out.extend_from_slice(data);
        }
        header(&mut out, 0x7b, 0, &[]);
        out
    }

    #[test]
    fn archive_signatures_and_filename_hints() {
        for prefix in [b"PK\x03\x04".as_slice(), b"PK\x05\x06", b"Rar!\x1a\x07\x00", b"Rar!\x1a\x07\x01\x00"] {
            assert!(archive_signature(prefix));
        }
        for prefix in [b"PK".as_slice(), b"Rar!\x1a\x07\x01", b"\x1a\x45\xdf\xa3"] {
            assert!(!archive_signature(prefix));
        }
        assert!(disposition_archive("attachment; filename=collection.zip"));
        assert!(disposition_archive("attachment; filename=\"episode; group.RAR\""));
        assert!(disposition_archive("attachment; filename*=UTF-8''collection%2Ezip"));
        assert!(!disposition_archive("attachment; filename=\"collection.zip.mkv\""));
        assert!(!disposition_archive("attachment; note=collection.zip"));
    }

    #[test]
    fn local_archive_mislabel_and_nested_rar_preserve_entry_order() {
        let root = tmp_path("archive-dispatch-local");
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("archive.mkv");
        let rar = stored_rar(&[("second.mp4", b"two"), ("third.mkv", b"three")]);
        std::fs::write(&path, stored_zip(&[("first.mkv", b"one"), ("nested.rar", &rar)])).unwrap();
        std::fs::write(root.join("plain.zip"), b"\x1a\x45\xdf\xa3plain").unwrap();
        assert!(local_archive(&path));
        assert!(!local_archive(&root.join("plain.zip")));
        assert!(!local_archive(&root));
        let mut names = vec![];
        let result = extract_local_streaming(&path, &root.join("out"), 0,
            &AtomicBool::new(false), 1024 * 1024, |name, path| {
                names.push((name.to_owned(), std::fs::read(path).unwrap()));
                Ok(())
            }).unwrap();
        assert_eq!(result.len(), 3);
        assert_eq!(names, vec![("first.mkv".to_owned(), b"one".to_vec()), ("second.mp4".to_owned(), b"two".to_vec()), ("third.mkv".to_owned(), b"three".to_vec())]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    // A real PCM/WAVE container, not just magic bytes. Silence keeps the
    // fixture small and independent of any media or external command.
    fn owned_pcm_wave() -> Vec<u8> {
        let samples = 800u32;
        let bytes = samples * 2;
        let mut out = b"RIFF".to_vec();
        out.extend_from_slice(&(36 + bytes).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); // PCM
        out.extend_from_slice(&1u16.to_le_bytes()); // mono
        out.extend_from_slice(&8000u32.to_le_bytes());
        out.extend_from_slice(&16000u32.to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&bytes.to_le_bytes());
        out.resize(44 + bytes as usize, 0);
        out
    }

    #[test]
    fn archive_member_signatures_override_missing_and_misleading_suffixes() {
        let root = tmp_path("archive-member-byte-first");
        std::fs::create_dir_all(&root).unwrap();
        let source=root.join("collection.zip");
        let wave=owned_pcm_wave();
        let nested_zip=stored_zip(&[("inner-no-suffix",&wave)]);
        let nested_rar=stored_rar(&[("inner-rar.wav",&wave)]);
        let subtitle=b"1\n00:00:00,000 --> 00:00:01,000\nOwned cue\n";
        let playlist=b"#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\nhttps://example.invalid/forbidden\n#EXT-X-ENDLIST\n";
        let outer=stored_zip(&[
            ("misnamed.zip",&wave), ("extensionless",&wave),
            ("nested.bin",&nested_zip), ("nested-no-suffix",&nested_rar),
            ("../outside",&wave), ("not-media.rar",b"not an archive"),
            ("unsupported.bin",playlist), ("short.bin",b"PK"),
            ("last.wav",&wave), ("last.srt",subtitle),
        ]);
        std::fs::write(&source,outer).unwrap();
        // Budget includes the verified nested archive spools and each
        // accepted member exactly once. Unknown probes are not written.
        let limit=(6*wave.len()+nested_zip.len()+nested_rar.len()+subtitle.len()) as u64;
        let mut published=vec![];
        let out=root.join("out");
        let result=extract_local_streaming(&source,&out,0,&AtomicBool::new(false),limit,|name,path|{
            let bytes=std::fs::read(path).unwrap();
            assert!(path.starts_with(&out));
            assert_eq!(path.extension().unwrap(),if name=="last.srt"{"srt"}else{"wav"});
            published.push((name.to_owned(),bytes));
            Ok(())
        }).unwrap();
        let expected=["misnamed.zip","extensionless","inner-no-suffix","inner-rar.wav","../outside","last.wav","last.srt"];
        assert_eq!(result.iter().map(|(name,_)|name.as_str()).collect::<Vec<_>>(),expected);
        assert_eq!(published.len(),expected.len());
        for ((name,bytes),expect) in published.iter().zip(expected) {
            assert_eq!(name,expect);
            assert_eq!(bytes,if expect=="last.srt"{subtitle.as_slice()}else{wave.as_slice()});
        }
        assert!(!root.join("outside").exists());
        assert!(!out.join("3.zip").exists()&&!out.join("4.rar").exists());
        assert_eq!(std::fs::read_dir(&out).unwrap().count(),7); // five files, two nested directories
        let under=extract_local_streaming(&source,&root.join("under"),0,&AtomicBool::new(false),limit-1,|_,_|Ok(()));
        assert!(under.is_err_and(|e|e.contains("disk budget")));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn archive_member_prefix_corruption_never_becomes_a_published_unknown_media() {
        let root=tmp_path("archive-member-prefix-crc");
        std::fs::create_dir_all(&root).unwrap();
        let wave=owned_pcm_wave();
        let source=root.join("outer.zip");
        let name="unknown";
        let mut body=stored_zip(&[(name,&wave),("after.wav",&wave)]);
        // Change the stored first member's payload, not its header/CRC.
        body[30+name.len()+100]^=1;
        std::fs::write(&source,body).unwrap();
        let out=root.join("out");
        let mut published=0;
        let result=extract_local_streaming(&source,&out,0,&AtomicBool::new(false),1024*1024,|_,_|{published+=1;Ok(())});
        assert!(result.is_err_and(|e|e.contains("extraction failed")));
        assert_eq!(published,0);
        assert_eq!(std::fs::read_dir(&out).unwrap().count(),0);
        // An exact but corrupt nested archive signature fails closed,
        // rather than treating the corrupt payload as another media type.
        std::fs::write(&source,stored_zip(&[("broken.bin",b"PK\x03\x04broken"),("after.wav",&wave)])).unwrap();
        let malformed=root.join("malformed");
        let result=extract_local_streaming(&source,&malformed,0,&AtomicBool::new(false),1024*1024,|_,_|{published+=1;Ok(())});
        assert!(result.is_err());
        assert_eq!(published,0);
        assert!(!malformed.join("1.zip").exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn opaque_remote_archive_signature_overrides_metadata_and_queues_entries() {
        use std::{net::TcpListener, time::Duration};
        for (label, mime, disposition, bytes, archive) in [
            ("rar-zip", "application/x-rar-compressed", "attachment; filename=archive.zip", stored_rar(&[("first.mkv", b"one"), ("second.mp4", b"two")]), true),
            ("zip-rar-mime", "application/x-rar-compressed", "attachment; filename=archive.zip", stored_zip(&[("first.mkv", b"one"), ("second.mp4", b"two")]), true),
            ("zip-generic", "application/octet-stream", "attachment; filename=unknown", stored_zip(&[("first.mkv", b"one"), ("second.mp4", b"two")]), true),
            ("media-zip", "application/zip", "attachment; filename*=UTF-8''archive.zip", b"\x1a\x45\xdf\xa3ordinary-media".to_vec(), false),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/opaque?download", listener.local_addr().unwrap());
            let origin = std::thread::spawn(move || {
                for i in 0..if archive {3} else {2} {
                    let (mut stream, _) = listener.accept().unwrap();
                    stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                    let mut request = Vec::new();
                    while !request.ends_with(b"\r\n\r\n") {
                        let mut byte=[0];stream.read_exact(&mut byte).unwrap();request.push(byte[0]);
                    }
                    let request = String::from_utf8(request).unwrap().to_ascii_lowercase();
                    if i == 0 {
                        assert!(request.starts_with("head "));
                        write!(stream, "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Type: {mime}\r\nContent-Disposition: {disposition}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", bytes.len()).unwrap();
                    } else if i == 1 {
                        assert!(request.contains("\r\nrange: bytes=0-7\r\n"));
                        if label == "zip-generic" {
                            // A lying origin ignores Range; the callback still
                            // only keeps a fixed eight-byte prefix.
                            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", bytes.len()).unwrap();
                            let _ = stream.write_all(&bytes);
                        } else {
                            write!(stream, "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-7/{}\r\nContent-Length: 8\r\nConnection: close\r\n\r\n", bytes.len()).unwrap();
                            stream.write_all(&bytes[..8]).unwrap();
                        }
                    } else {
                        assert!(request.starts_with("get "));
                        assert!(!request.contains("\r\nrange:"));
                        write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", bytes.len()).unwrap();
                        stream.write_all(&bytes).unwrap();
                    }
                }
            });
            assert!((remote_kind(&url) == RemoteKind::Zip) == archive, "{label}");
            if archive {
                let path = tmp_path(label);
                let mut published = Vec::new();
                let result = extract_remote_streaming(&url, &path, &AtomicBool::new(false), 1024 * 1024, |name, path| {
                    published.push((name.to_owned(), std::fs::read(path).unwrap()));
                    Ok(())
                }).unwrap();
                assert_eq!(result.len(), 2);
                assert_eq!(published, vec![("first.mkv".to_owned(), b"one".to_vec()), ("second.mp4".to_owned(), b"two".to_vec())]);
                std::fs::remove_dir_all(&path).unwrap();
            }
            origin.join().unwrap();
        }
    }

    #[test]
    fn remote_archive_prefix_aborts_ignored_range_without_full_body() {
        use std::{net::TcpListener, time::Duration};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/archive.zip", listener.local_addr().unwrap());
        let origin = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                stream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            assert!(String::from_utf8_lossy(&request).to_ascii_lowercase().contains("range: bytes=0-7"));
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2045832840\r\nConnection: close\r\n\r\nPK\x03\x04\x00\x00\x00\x00").unwrap();
            assert_eq!(stream.read(&mut [0]).unwrap(), 0, "probe must close without waiting for the remaining body");
        });
        assert_eq!(remote_archive_signature(&url), Some(true));
        origin.join().unwrap();
    }

    #[test]
    fn nonrange_archive_classification_does_not_consume_a_live_body() {
        use std::{net::TcpListener, time::Duration};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/opaque", listener.local_addr().unwrap());
        let origin = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];stream.read_exact(&mut byte).unwrap();request.push(byte[0]);
            }
            assert!(request.starts_with(b"HEAD "));
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/x-rar-compressed\r\nContent-Disposition: attachment; filename=archive.zip\r\nAccept-Ranges: none\r\nContent-Length: 500\r\nConnection: close\r\n\r\n").unwrap();
            // A second GET would block classification, since this origin
            // only allows the actual streaming request to consume the body.
            listener.set_nonblocking(true).unwrap();
            std::thread::sleep(Duration::from_millis(100));
            assert!(listener.accept().is_err());
        });
        assert!(remote_kind(&url) == RemoteKind::Zip);
        origin.join().unwrap();
    }

    #[test]
    fn admitted_archive_uses_one_nonrange_get_and_recycles_pages() {
        use std::{net::TcpListener, time::Duration};
        let large = vec![42u8; 512 * 1024];
        for (label, bytes) in [
            ("sniff-zip", stored_zip(&[("first.mkv", &large), ("second.mp4", b"two")])),
            ("sniff-rar", stored_rar(&[("first.mkv", &large), ("second.mp4", b"two")])),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            // ZIP/RAR may masquerade as an ordinary media URL.
            let url = format!("http://{}/movie.mkv", listener.local_addr().unwrap());
            let peer = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let mut byte=[0];stream.read_exact(&mut byte).unwrap();request.push(byte[0]);
                }
                assert!(request.starts_with(b"GET /movie.mkv "));
                assert!(!String::from_utf8_lossy(&request).to_ascii_lowercase().contains("\r\nrange:"));
                stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: video/x-matroska\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n").unwrap();
                // Split the signature across separate body callbacks.
                for block in bytes[..3].chunks(1).chain(bytes[3..].chunks(6000)) {
                    write!(stream, "{:x}\r\n", block.len()).unwrap();
                    stream.write_all(block).unwrap();
                    stream.write_all(b"\r\n").unwrap();
                    stream.flush().unwrap();
                }
                stream.write_all(b"0\r\n\r\n").unwrap();
                listener.set_nonblocking(true).unwrap();
                assert!(listener.accept().is_err(), "archive dispatch reopened origin");
            });
            assert!(remote_hint(&url) == RemoteKind::Media);
            let cancel = AtomicBool::new(false);
            let SniffedRemote::Archive(archive) = sniff_remote(url, &cancel, 2 * 1024 * 1024).unwrap() else {
                panic!("actual archive signature was ignored");
            };
            let cache = archive.stream.endpoint.cache.clone();
            let root = tmp_path(label);
            let mut names = vec![];
            archive.extract_streaming(&root, &cancel, |name, path| {
                names.push((name.to_owned(), std::fs::read(path).unwrap()));
                let deadline = std::time::Instant::now() + Duration::from_secs(1);
                let stats = loop {
                    if let Some((stats,_)) = cache.stats_with_probe(None) { break stats; }
                    assert!(std::time::Instant::now() < deadline);
                    std::thread::yield_now();
                };
                assert!(stats.source_allocated_bytes <= 2 * DISPATCH_PREFIX_WINDOW,
                    "sequential archive retained unnecessary pages: {stats:?}");
                Ok(())
            }).unwrap();
            assert_eq!(names, vec![("first.mkv".to_owned(), large.clone()), ("second.mp4".to_owned(), b"two".to_vec())]);
            peer.join().unwrap();
            std::fs::remove_dir_all(&root).unwrap();
        }
    }

    #[test]
    fn admitted_large_nested_archive_named_video_never_previews() {
        use std::{net::TcpListener, time::Duration};
        // Make the nested container exceed the real preview threshold without
        // writing a second large playable member: the padding is an ignored
        // archive entry. Both actual inner video members remain CRC-first.
        let padding = vec![29u8; CACHE_READ_AHEAD as usize];
        for (label, inner) in [
            ("zip", stored_zip(&[("padding.bin", &padding), ("one.mkv", b"one"), ("two.mp4", b"two")])),
            ("rar", stored_rar(&[("padding.bin", &padding), ("one.mkv", b"one"), ("two.mp4", b"two")])),
        ] {
            assert!(inner.len() as u64 > CACHE_READ_AHEAD);
            let budget = inner.len() as u64 + 3 + 3 + 4;
            let outer = stored_zip(&[("collection.mkv", &inner), ("last.mkv", b"last")]);
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/collection.mkv", listener.local_addr().unwrap());
            let peer = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                stream.set_write_timeout(Some(Duration::from_secs(10))).unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let mut byte = [0]; stream.read_exact(&mut byte).unwrap(); request.push(byte[0]);
                }
                assert!(request.starts_with(b"GET /collection.mkv "));
                assert!(!String::from_utf8_lossy(&request).to_ascii_lowercase().contains("\r\nrange:"));
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: video/x-matroska\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", outer.len()).unwrap();
                // Member signature can span individual upstream writes.
                let first_data = 30 + "collection.mkv".len();
                for byte in &outer[..first_data + ARCHIVE_PROBE_BYTES] {
                    stream.write_all(&[*byte]).unwrap();
                }
                stream.write_all(&outer[first_data + ARCHIVE_PROBE_BYTES..]).unwrap();
                listener.set_nonblocking(true).unwrap();
                assert!(listener.accept().is_err(), "nested archive reopened origin");
            });
            let root = tmp_path(&format!("admitted-nested-{label}"));
            let cancel = AtomicBool::new(false);
            let SniffedRemote::Archive(archive) = sniff_remote(url, &cancel, budget).unwrap() else {
                panic!("actual outer ZIP signature was ignored");
            };
            let mut published = Vec::new();
            let result = archive.extract_with_preview(&root, &cancel, Arc::new(()), |name, path| {
                published.push((name.to_owned(), std::fs::read(path).unwrap()));
                Ok(())
            }, |_| Err("nested archive must not create a provisional video endpoint".into()));
            peer.join().unwrap();
            let entries = result.unwrap();
            assert_eq!(published, vec![("one.mkv".to_owned(), b"one".to_vec()),
                ("two.mp4".to_owned(), b"two".to_vec()), ("last.mkv".to_owned(), b"last".to_vec())]);
            assert_eq!(entries.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(),
                ["one.mkv", "two.mp4", "last.mkv"]);
            assert!(!root.join(format!("1.{label}")).exists(), "nested spool was retained");
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn admitted_nonarchive_keeps_exact_prefix_from_same_get() {
        use std::{net::TcpListener, time::Duration};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/opaque", listener.local_addr().unwrap());
        let peer = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte=[0];stream.read_exact(&mut byte).unwrap();request.push(byte[0]);
            }
            assert!(request.starts_with(b"GET /opaque "));
            assert!(!String::from_utf8_lossy(&request).to_ascii_lowercase().contains("\r\nrange:"));
            let body = b"original media byte stream";
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/zip\r\nContent-Disposition: attachment; filename=wrong.zip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
            for byte in body {
                stream.write_all(&[*byte]).unwrap();
            }
            listener.set_nonblocking(true).unwrap();
            assert!(listener.accept().is_err(), "media dispatch reopened origin");
        });
        let SniffedRemote::Media(media) = sniff_remote(url, &AtomicBool::new(false), 1024).unwrap() else {
            panic!("wrong archive headers overruled media bytes");
        };
        let response = local_request(&media.url, "");
        assert!(response.starts_with("HTTP/1.1 200 OK"));
        assert!(response.ends_with("original media byte stream"), "{response}");
        peer.join().unwrap();
    }

    #[test]
    fn admitted_redirect_cookie_is_kept_only_within_media_handle() {
        use std::{net::{TcpListener, TcpStream}, time::{Duration, Instant}};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let first = format!("{base}/redirect");
        let separate = format!("{base}/protected/independent");
        let peer = std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let request = || -> (TcpStream, String) {
                let deadline = Instant::now() + Duration::from_secs(4);
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(Instant::now() < deadline, "missing redirected GET");
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        Err(error) => panic!("{error}"),
                    }
                };
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    stream.read_exact(&mut byte).unwrap();
                    request.push(byte[0]);
                    assert!(request.len() <= 16384);
                }
                (stream, String::from_utf8(request).unwrap().to_ascii_lowercase())
            };
            let (mut stream, initial) = request();
            assert!(initial.starts_with("get /redirect "));
            assert!(!initial.contains("\r\ncookie:"));
            stream.write_all(b"HTTP/1.1 302 Found\r\nLocation: /protected/media\r\nSet-Cookie: fixture=redirect-session; Path=/protected; HttpOnly\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            drop(stream);
            let (mut stream, redirected) = request();
            assert!(redirected.starts_with("get /protected/media "));
            if !redirected.contains("\r\ncookie: fixture=redirect-session\r\n") {
                stream.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                panic!("redirected media GET omitted the required cookie");
            }
            let body = b"synthetic redirected bytes";
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
            stream.write_all(body).unwrap();
            drop(stream);

            let (mut stream, independent) = request();
            assert!(independent.starts_with("get /protected/independent "));
            assert!(!independent.contains("\r\ncookie:"), "cookie escaped its media handle");
            let body = b"independent synthetic bytes";
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
            stream.write_all(body).unwrap();
            drop(stream);
            assert!(listener.accept().is_err(), "unexpected additional origin request");
        });
        let cancel = AtomicBool::new(false);
        let SniffedRemote::Media(media) = sniff_remote(first, &cancel, 1024).unwrap() else {
            panic!("redirected media classified as archive");
        };
        let response = local_request(&media.url, "");
        assert!(response.starts_with("HTTP/1.1 200 OK"));
        assert!(response.ends_with("synthetic redirected bytes"), "{response}");
        drop(media);
        let SniffedRemote::Media(media) = sniff_remote(separate, &cancel, 1024).unwrap() else {
            panic!("independent media classified as archive");
        };
        let response = local_request(&media.url, "");
        assert!(response.starts_with("HTTP/1.1 200 OK"));
        assert!(response.ends_with("independent synthetic bytes"), "{response}");
        peer.join().unwrap();
    }

    #[test]
    fn admitted_archive_enforces_wire_limit_before_continuing_body() {
        use std::{net::TcpListener, time::Duration};
        let listener=TcpListener::bind("127.0.0.1:0").unwrap();
        let url=format!("http://{}/oversized",listener.local_addr().unwrap());
        let peer=std::thread::spawn(move||{
            let (mut stream,_)=listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
            let mut request=Vec::new();
            while !request.ends_with(b"\r\n\r\n"){let mut byte=[0];stream.read_exact(&mut byte).unwrap();request.push(byte[0]);}
            assert!(request.starts_with(b"GET "));
            write!(stream,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",ZIP_WIRE_OVERHEAD+2048).unwrap();
            stream.write_all(b"PK\x03\x04\0\0\0\0").unwrap();
            assert_eq!(stream.read(&mut [0]).unwrap(),0,"oversized remote archive must stop the actual GET");
        });
        assert!(matches!(sniff_remote(url,&AtomicBool::new(false),1024),Err(error) if error.contains("wire budget")));
        peer.join().unwrap();
    }

    #[test]
    fn admitted_prefix_cancel_interrupts_one_shot_origin() {
        use std::{net::TcpListener,time::{Duration,Instant}};
        let listener=TcpListener::bind("127.0.0.1:0").unwrap();
        let url=format!("http://{}/stall",listener.local_addr().unwrap());
        let cancel=Arc::new(AtomicBool::new(false));
        let other=cancel.clone();
        let peer=std::thread::spawn(move||{
            let (mut stream,_)=listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
            let mut request=Vec::new();
            while !request.ends_with(b"\r\n\r\n"){let mut byte=[0];stream.read_exact(&mut byte).unwrap();request.push(byte[0]);}
            stream.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n").unwrap();
            other.store(true,Ordering::Release);
            assert_eq!(stream.read(&mut [0]).unwrap(),0,"cancelled actual GET must close");
        });
        let start=Instant::now();
        assert!(matches!(sniff_remote(url,&cancel,1024),Err(error) if error.contains("cancelled")));
        assert!(start.elapsed()<Duration::from_secs(2));
        peer.join().unwrap();
    }

    #[test]
    fn admitted_archive_truncated_origin_never_reports_success() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/truncated", listener.local_addr().unwrap());
        let peer = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request=Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte=[0];stream.read_exact(&mut byte).unwrap();request.push(byte[0]);
            }
            let bytes = stored_zip(&[("first.mkv", b"one")]);
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", bytes.len()+10).unwrap();
            stream.write_all(&bytes).unwrap();
        });
        let cancel = AtomicBool::new(false);
        let SniffedRemote::Archive(archive) = sniff_remote(url, &cancel, 1024).unwrap() else { panic!("archive expected"); };
        let root = tmp_path("sniff-truncated");
        assert!(archive.extract_streaming(&root, &cancel, |_,_| Ok(())).is_err());
        peer.join().unwrap();
        let _=std::fs::remove_dir_all(&root);
    }

    #[test]
    fn remote_zip_resumes_after_extractor_pauses_past_idle_limit() {
        use std::{io::Read, net::TcpListener, time::{Duration, Instant}};
        let first = vec![17u8; IO_BLOCK];
        let second = vec![91u8; IO_BLOCK * 32];
        let bytes = stored_zip(&[("first.mkv", &first), ("second.mkv", &second)]);
        for chunked in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/sample.zip", listener.local_addr().unwrap());
            let body = &bytes;
            let path = tmp_path(if chunked { "zip-idle-chunked" } else { "zip-idle-fixed" });
            let _ = std::fs::remove_dir_all(&path);
            std::thread::scope(|scope| {
                let peer = scope.spawn(move || {
                    let (mut stream, _) = listener.accept().unwrap();
                    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                    stream.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
                    let mut request = Vec::new();
                    while !request.ends_with(b"\r\n\r\n") {
                        let mut b = [0]; stream.read_exact(&mut b).unwrap(); request.push(b[0]);
                    }
                    if chunked {
                        stream.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n").unwrap();
                        for block in body.chunks(IO_BLOCK) {
                            write!(stream, "{:x}\r\n", block.len()).unwrap();
                            stream.write_all(block).unwrap();
                            stream.write_all(b"\r\n").unwrap();
                        }
                        stream.write_all(b"0\r\n\r\n").unwrap();
                    } else {
                        write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
                        stream.write_all(body).unwrap();
                    }
                });
                let mut entries = 0;
                let blocked = Arc::new(AtomicBool::new(false));
                let idle_limit = Duration::from_secs(1);
                let mut activity = ZipActivity::new(idle_limit);
                activity.blocked = Some(blocked.clone());
                let result = extract_remote_inner(
                    &url, &path, &AtomicBool::new(false), 1024 * 1024,
                    |name, path| {
                        entries += 1;
                        if name == "first.mkv" {
                            assert_eq!(std::fs::read(path).unwrap(), first);
                            // Observe actual saturation of the block pool
                            // rather than merely sleeping and assuming it.
                            blocked.store(false, Ordering::Release);
                            let deadline = Instant::now() + Duration::from_secs(5);
                            while !blocked.load(Ordering::Acquire) {
                                assert!(Instant::now() < deadline, "ZIP producer never blocked");
                                std::thread::sleep(Duration::from_millis(5));
                            }
                            std::thread::sleep(idle_limit + Duration::from_millis(200));
                        } else {
                            assert_eq!(name, "second.mkv");
                            assert_eq!(std::fs::read(path).unwrap(), second);
                        }
                        Ok(())
                    },
                    None, activity,
                ).unwrap();
                assert_eq!(entries, 2);
                assert_eq!(result.len(), 2);
                peer.join().unwrap();
            });
            std::fs::remove_dir_all(path).unwrap();
        }
    }

    #[test]
    fn remote_zip_true_origin_stall_and_explicit_cancel_are_bounded() {
        use std::{io::Read, net::TcpListener, sync::mpsc, time::{Duration, Instant}};
        let bytes = stored_zip(&[("first.mkv", &[17u8; IO_BLOCK])]);
        for cancel in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/stalled.zip", listener.local_addr().unwrap());
            let (ready, wrote) = mpsc::channel();
            let (release, wait) = mpsc::channel();
            let cancelled = AtomicBool::new(false);
            let path = tmp_path(if cancel { "zip-idle-cancel" } else { "zip-idle-origin" });
            let _ = std::fs::remove_dir_all(&path);
            std::thread::scope(|scope| {
                let first = &bytes[..64];
                let size = bytes.len();
                let peer = scope.spawn(move || {
                    let (mut stream, _) = listener.accept().unwrap();
                    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                    let mut request = Vec::new();
                    while !request.ends_with(b"\r\n\r\n") {
                        let mut b = [0]; stream.read_exact(&mut b).unwrap(); request.push(b[0]);
                    }
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n").unwrap();
                    stream.write_all(first).unwrap();
                    ready.send(()).unwrap();
                    let _ = wait.recv_timeout(Duration::from_secs(6));
                });
                let flag = &cancelled;
                let waiter = scope.spawn(move || {
                    wrote.recv_timeout(Duration::from_secs(5)).unwrap();
                    if cancel { flag.store(true, Ordering::Release); }
                });
                let started = Instant::now();
                let result = extract_remote_inner(
                    &url, &path, &cancelled, 1024 * 1024,
                    |_, _| panic!("partial ZIP member was published"),
                    None, ZipActivity::new(if cancel { ZIP_NETWORK_IDLE } else { Duration::from_millis(350) }),
                );
                let elapsed = started.elapsed();
                release.send(()).unwrap();
                waiter.join().unwrap();
                peer.join().unwrap();
                assert!(result.is_err(), "incomplete HTTP body was accepted");
                assert!(elapsed < Duration::from_secs(5), "stalled origin was not interrupted: {elapsed:?}");
                if !cancel { assert!(elapsed >= Duration::from_millis(350)); }
            });
            if path.exists() {
                assert_eq!(std::fs::read_dir(&path).unwrap().count(), 0);
                std::fs::remove_dir_all(path).unwrap();
            }
        }
    }

    #[test]
    fn warm_reader_retires_old_range_health_without_reviving_stale_relay() {
        use std::time::Duration;
        let (source, server) = loopback(
            b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n0123456789",
        );
        let cache = progressive_ram(source).unwrap();
        let endpoint = &cache.endpoint;
        assert!(local_request(&cache.url, "").ends_with("0123456789"));
        server.join().unwrap();
        {
            let s = endpoint.state.0.lock().unwrap();
            let (mut s, _) = endpoint.state.1.wait_timeout_while(s, Duration::from_secs(3), |s| !s.done).unwrap();
            assert!(s.done && !s.failed);
            s.range_health = RangeHealth::Failed;
        }
        let old = endpoint.seek_generation.load(Ordering::Acquire);
        assert_eq!(cache.transfer_health(), Some("restart-required"));
        assert!(local_request(&cache.url, "Range: bytes=11-12\r\n").starts_with("HTTP/1.1 416"));
        assert_eq!(endpoint.seek_generation.load(Ordering::Acquire), old);
        assert_eq!(cache.transfer_health(), Some("restart-required"));

        // A wholly cached seek must not require a second origin request.
        assert!(local_request(&cache.url, "Range: bytes=0-3\r\n").ends_with("0123"));
        assert_ne!(endpoint.seek_generation.load(Ordering::Acquire), old);
        assert_eq!(cache.transfer_health(), Some("complete"));
        update_range_health(&endpoint.state,
            || endpoint.seek_generation.load(Ordering::Acquire) == old,
            |s| s.range_health = RangeHealth::Failed);
        assert_eq!(cache.transfer_health(), Some("complete"));
    }

    #[test]
    fn progressive_exact_suffix_and_malformed_range() {
        let (source, server) = loopback(
            b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n0123456789",
        );
        let path = tmp_path("suffix");
        let cache = progressive(source, path.clone()).unwrap();
        let response = local_request(&cache.url, "Range: bytes=-3\r\n");
        assert!(response.starts_with("HTTP/1.1 206"));
        assert!(response.contains("Content-Range: bytes 7-9/10"));
        assert!(response.ends_with("\r\n\r\n789"));
        assert!(local_request(&cache.url, "Range: bytes=4-2\r\n").starts_with("HTTP/1.1 416"));
        drop(cache);
        server.join().unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn progressive_unknown_length_is_not_fake_partial() {
        let (source, server) = loopback(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nabcdef");
        let path = tmp_path("unknown");
        let cache = progressive(source, path.clone()).unwrap();
        let response = local_request(&cache.url, "Range: bytes=0-\r\n");
        assert!(response.starts_with("HTTP/1.1 200") || response.starts_with("HTTP/1.1 206"));
        assert!(
            response.ends_with("\r\n\r\nabcdef")
                || response.ends_with("\r\n6\r\nabcdef\r\n0\r\n\r\n")
        );
        drop(cache);
        server.join().unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn progressive_resume_requires_one_unambiguous_validator() {
        use std::{
            io::Read,
            net::TcpListener,
            time::{Duration, Instant},
        };
        for (tag, accepted) in [
            ("ETag: \"base\"\r\n", true),
            ("ETag: \"changed\"\r\n", false),
            ("ETag: W/\"changed\"\r\nETag: \"base\"\r\n", false),
            ("ETag: \"base\"\r\nETag: W/\"changed\"\r\n", false),
            ("ETag: \"base\"\r\nETag: \"base\"\r\n", false),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/sample", listener.local_addr().unwrap());
            listener.set_nonblocking(true).unwrap();
            let origin = std::thread::spawn(move || {
                for resumed in [false, true] {
                    let deadline = Instant::now() + Duration::from_secs(3);
                    let mut stream = loop {
                        match listener.accept() {
                            Ok((stream, _)) => break stream,
                            Err(e)
                                if e.kind() == std::io::ErrorKind::WouldBlock
                                    && Instant::now() < deadline =>
                            {
                                std::thread::sleep(Duration::from_millis(5))
                            }
                            Err(e) => panic!("missing expected origin GET: {e}"),
                        }
                    };
                    stream
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let mut request = Vec::new();
                    while !request.ends_with(b"\r\n\r\n") && request.len() < 16384 {
                        let mut byte = [0];
                        stream.read_exact(&mut byte).unwrap();
                        request.push(byte[0]);
                    }
                    if resumed {
                        let request = String::from_utf8(request).unwrap().to_ascii_lowercase();
                        assert!(request.contains("range: bytes=3-\r\n"));
                        assert!(request.contains("if-range: \"base\"\r\n"));
                        let _ = write!(stream, "HTTP/1.1 206 Partial Content\r\nContent-Length: 7\r\nContent-Range: bytes 3-9/10\r\n{tag}Connection: close\r\n\r\n3456789");
                    } else {
                        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nETag: \"base\"\r\nConnection: close\r\n\r\n012").unwrap();
                    }
                }
            });
            let cache = progressive_ram(url).unwrap();
            let response = local_request(&cache.url, "");
            origin.join().unwrap();
            assert_eq!(
                response.ends_with("\r\n\r\n0123456789"),
                accepted,
                "{tag:?}: {response:?}"
            );
            if !accepted {
                assert!(!response.contains("3456789"), "{tag:?}: {response:?}");
            }
        }
    }

    // Real private loopback peers deliberately close short bodies. They
    // preserve the entity validator and require a cookie issued only once.
    fn reconnect_fixture_request(listener:&std::net::TcpListener)->(std::net::TcpStream,String){
        use std::time::{Duration,Instant};
        let deadline=Instant::now()+Duration::from_secs(3);
        let mut stream=loop {
            match listener.accept(){
                Ok((stream,_))=>break stream,
                Err(e) if e.kind()==std::io::ErrorKind::WouldBlock&&Instant::now()<deadline=>std::thread::sleep(Duration::from_millis(5)),
                Err(e)=>panic!("expected reconnect GET: {e}"),
            }
        };
        stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let request = fixture_request_headers(&mut stream);
        (stream, request)
    }

    fn fixture_request_headers(stream: &mut std::net::TcpStream) -> String {
        let mut request=Vec::new();
        while !request.ends_with(b"\r\n\r\n")&&request.len()<16384{
            let mut byte=[0];stream.read_exact(&mut byte).unwrap();request.push(byte[0]);
        }
        assert!(request.ends_with(b"\r\n\r\n"));
        String::from_utf8(request).unwrap().to_ascii_lowercase()
    }

    #[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
    #[test]
    fn media_sockets_enable_tcp_keepalive() {
        unsafe extern "C" {
            fn getsockopt(fd: i32, level: i32, opt: i32, value: *mut i32, len: *mut u32) -> i32;
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/media", listener.local_addr().unwrap());
        let h = Curl::new_media(&url).unwrap();
        h.long(141, 1); // CURLOPT_CONNECT_ONLY
        assert_eq!(h.perform(), 0);
        let mut fd = -1i32;
        let mut enabled = 0;
        let mut size = std::mem::size_of_val(&enabled) as u32;
        unsafe {
            // Borrow libcurl's connected socket. The handle retains ownership.
            assert_eq!(curl_easy_getinfo(h.0, 0x500000 + 44, &mut fd), 0); // CURLINFO_ACTIVESOCKET
            assert_eq!(getsockopt(fd, 1, 9, &mut enabled, &mut size), 0); // SOL_SOCKET, SO_KEEPALIVE
        }
        assert_eq!(enabled, 1);
    }

    const TIMEOUT_RESPONSE: &str = "HTTP/1.1 408 Request Timeout\r\nContent-Length: 4\r\nConnection: close\r\n\r\nFAIL";

    #[test]
    fn progressive_wave_reuses_connection_across_capped_resumes() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/clip.wav", listener.local_addr().unwrap());
        let mut wave = owned_pcm_wave();
        // Make a skipped or repeated byte observable even within the PCM payload.
        for (i, byte) in wave[44..].iter_mut().enumerate() {
            *byte = (i % 251) as u8;
        }
        let expected = wave.clone();
        let origin = std::thread::spawn(move || {
            let total = wave.len();
            let (mut initial, request) = reconnect_fixture_request(&listener);
            assert!(!request.contains("\r\nrange:"));
            write!(initial, "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nETag: \"wave\"\r\n\r\n").unwrap();
            initial.write_all(&wave[..37]).unwrap();
            drop(initial);

            // The first attempt to resume times out at the origin. Its
            // HTTP error body cannot become media or revoke the validator.
            let (mut expired, request) = reconnect_fixture_request(&listener);
            assert!(request.contains("\r\nrange: bytes=37-\r\n"));
            assert!(request.contains("\r\nif-range: \"wave\"\r\n"));
            expired.write_all(TIMEOUT_RESPONSE.as_bytes()).unwrap();
            drop(expired);
            let (mut socket, mut request) = reconnect_fixture_request(&listener);
            for (start, end) in [(37, 803), (803, total)] {
                assert!(request.contains(&format!("\r\nrange: bytes={start}-\r\n")));
                assert!(request.contains("\r\nif-range: \"wave\"\r\n"));
                write!(socket, "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{}/{total}\r\nETag: \"wave\"\r\nConnection: keep-alive\r\n\r\n", end-start, end-1).unwrap();
                socket.write_all(&wave[start..end]).unwrap();
                if end < total {
                    request = fixture_request_headers(&mut socket);
                }
            }
        });
        let cache = progressive_ram(url).unwrap();
        let mut state = cache.endpoint.state.0.lock().unwrap();
        cache.endpoint.admit(&mut state, true);
        let (state, _) = cache.endpoint.state.1.wait_timeout_while(
            state, std::time::Duration::from_secs(6), |s| !s.done,
        ).unwrap();
        origin.join().unwrap();
        assert!(state.done && !state.failed && !state.retrying);
        assert_eq!(state.frontier, expected.len() as u64);
        drop(state);
        let mut bytes = [0; IO_BLOCK];
        let len = cache.endpoint.cache.read(0, &mut bytes);
        assert_eq!(&bytes[..len], expected.as_slice());
        assert_eq!(probe_member_media(&mut bytes, len), Some("wav"));
    }

    #[test]
    fn progressive_reconnect_keeps_private_cookie_and_progress_budget(){
        use std::net::TcpListener;
        let listener=TcpListener::bind("127.0.0.1:0").unwrap();
        let url=format!("http://{}/start",listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let origin=std::thread::spawn(move||{
            for offset in 0..6 {
                let (mut redirect,request)=reconnect_fixture_request(&listener);
                assert!(request.starts_with("get /start "));
                if offset==0{
                    assert!(!request.contains("cookie:"));
                    write!(redirect,"HTTP/1.1 302 Found\r\nLocation: /media\r\nSet-Cookie: fixture=once; Path=/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                }else{
                    assert!(request.contains("\r\ncookie: fixture=once\r\n"));
                    write!(redirect,"HTTP/1.1 302 Found\r\nLocation: /media\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                }
                drop(redirect);
                let (mut media,request)=reconnect_fixture_request(&listener);
                assert!(request.starts_with("get /media "));
                assert!(request.contains("\r\ncookie: fixture=once\r\n"));
                if offset==0{
                    write!(media,"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nETag: \"fixed\"\r\nConnection: close\r\n\r\n0").unwrap();
                }else{
                    assert!(request.contains(&format!("range: bytes={offset}-\r\n")));
                    assert!(request.contains("if-range: \"fixed\"\r\n"));
                    write!(media,"HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {offset}-5/6\r\nETag: \"fixed\"\r\nConnection: close\r\n\r\n{offset}",6-offset).unwrap();
                }
            }
        });
        let cache=progressive_ram(url).unwrap();
        assert!(local_request(&cache.url,"").ends_with("\r\n\r\n012345"));
        origin.join().unwrap();
    }

    #[test]
    fn progressive_reconnect_stops_after_consecutive_empty_attempts(){
        use std::{net::TcpListener,time::{Duration,Instant}};
        let listener=TcpListener::bind("127.0.0.1:0").unwrap();
        let url=format!("http://{}/media",listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let origin=std::thread::spawn(move||{
            let (mut initial,_)=reconnect_fixture_request(&listener);
            write!(initial,"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nETag: \"fixed\"\r\nConnection: close\r\n\r\n0").unwrap();
            drop(initial);
            for _ in 0..3 {
                let (mut media,request)=reconnect_fixture_request(&listener);
                assert!(request.contains("range: bytes=1-\r\n"));
                assert!(request.contains("if-range: \"fixed\"\r\n"));
                write!(media,"HTTP/1.1 206 Partial Content\r\nContent-Length: 5\r\nContent-Range: bytes 1-5/6\r\nETag: \"fixed\"\r\nConnection: close\r\n\r\n").unwrap();
            }
            let until=Instant::now()+Duration::from_millis(650);
            while Instant::now()<until{
                assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock),"unexpected fourth empty retry");
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        let cache=progressive_ram(url).unwrap();
        // Exercise only the primary producer. A downstream range reader is
        // independently allowed its own bounded exact-entity relay.
        {
            let mut state=cache.endpoint.state.0.lock().unwrap();
            cache.endpoint.admit(&mut state,true);
        }
        origin.join().unwrap();
        let state=cache.endpoint.state.0.lock().unwrap();
        let (state,timeout)=cache.endpoint.state.1.wait_timeout_while(state,Duration::from_secs(2),|s|!s.done).unwrap();
        assert!(!timeout.timed_out()&&state.done&&state.failed&&!state.retrying);
        assert_eq!(state.frontier,1);
        let mut byte=[0];assert_eq!(cache.endpoint.cache.read(0,&mut byte),1);
        assert_eq!(&byte,b"0");
    }

    #[test]
    fn progressive_preadmission_retry_accepts_only_transient_network_failures() {
        for code in [6,7,16,18,28,52,55,56,92] {
            assert!(transient_media_network_error(code,false));
        }
        assert!(transient_media_network_error(42,true));
        assert!(!transient_media_network_error(42,false));
        // Success, protocol/header/write, TLS/certificate and authentication
        // errors are never promoted into a retry of an unadmitted request.
        for code in [0,1,3,8,22,23,35,51,60,67] {
            assert!(!transient_media_network_error(code,false));
        }
        for status in [0,100,102,103,200,301,302,303,307,308] {
            assert!(preadmission_retry_status(status));
        }
        for status in [101,204,206,304,400,401,403,404,408,416,429,500,503] {
            assert!(!preadmission_retry_status(status));
        }
    }

    #[test]
    fn progressive_preadmission_reconnect_is_bounded_and_never_replays_admitted_headers() {
        use std::{net::TcpListener,time::{Duration,Instant}};
        // Direct primary producer only; a separate downstream range worker
        // must not rescue the first failed GET or conceal accidental replay.
        for case in 0..7 {
            let listener=TcpListener::bind("127.0.0.1:0").unwrap();
            let url=format!("http://{}/initial",listener.local_addr().unwrap());
            listener.set_nonblocking(true).unwrap();
            let origin=std::thread::spawn(move||{
                let responses:&[&[u8]]=match case {
                    // Socket closes before headers, then a fresh valid entity.
                    0=>&[b"",b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nABCD"],
                    // Partial final headers never published a length/identity.
                    1=>&[b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nETag: \"old\"\r\n",
                        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nABCD"],
                    // Three no-progress GETs are the entire initial budget.
                    2=>&[b"",b"",b""],
                    // A complete but unvalidated 200 is already admitted.
                    3=>&[b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\n"],
                    // An explicitly invalid partial Content-Range is not a
                    // safe unadmitted operation to replay.
                    4=>&[b"HTTP/1.1 200 OK\r\nContent-Range: bytes invalid\r\n"],
                    5=>&[b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"],
                    // Cancellation of the retained initial backoff.
                    _=>&[b""],
                };
                for body in responses {
                    let (mut socket,request)=reconnect_fixture_request(&listener);
                    assert!(request.starts_with("get /initial "));
                    assert!(!request.contains("\r\nrange:")&&!request.contains("\r\nif-range:"));
                    if !body.is_empty(){socket.write_all(body).unwrap();}
                    drop(socket);
                }
                let until=Instant::now()+Duration::from_millis(650);
                while Instant::now()<until {
                    assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock),"unexpected extra initial GET case={case}");
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
            let cache=progressive_ram(url).unwrap();
            let endpoint=cache.endpoint.clone();
            {
                let mut s=endpoint.state.0.lock().unwrap();
                endpoint.admit(&mut s,true);
            }
            if case==6 {
                let deadline=Instant::now()+Duration::from_secs(2);
                loop {
                    let s=endpoint.state.0.lock().unwrap();
                    assert!(!s.done,"producer finished instead of entering initial backoff");
                    if s.retrying {break;}
                    drop(s);
                    assert!(Instant::now()<deadline,"initial transient backoff never became visible");
                    std::thread::sleep(Duration::from_millis(1));
                }
                drop(cache); // wakes the same cancellation-aware wait
            } else {
                let s=endpoint.state.0.lock().unwrap();
                let(s,timeout)=endpoint.state.1.wait_timeout_while(s,Duration::from_secs(3),|s|!s.done).unwrap();
                assert!(!timeout.timed_out()&&s.done&&!s.retrying,"case={case}");
                let mut bytes=[0;4];
                if case<=1 {
                    assert!(!s.failed&&!s.identity_refused);
                    assert_eq!(s.length,Some(4));
                    assert_eq!(s.frontier,4);
                    assert_eq!(endpoint.cache.read(0,&mut bytes),4);
                    assert_eq!(&bytes,b"ABCD");
                } else {
                    assert!(s.failed);
                    assert_eq!(s.frontier,0);
                    assert_eq!(endpoint.cache.read(0,&mut bytes),0);
                    assert_eq!(s.length,if case==3{Some(4)}else{None});
                }
                assert!(endpoint.seek_entity.get().is_none());
                drop(s);
                drop(cache);
            }
            origin.join().unwrap();
            let s=endpoint.state.0.lock().unwrap();
            let(s,timeout)=endpoint.state.1.wait_timeout_while(s,Duration::from_secs(2),|s|!s.done).unwrap();
            assert!(!timeout.timed_out()&&s.done&&!s.retrying,"case={case} terminal");
            if case==6 {
                assert!(endpoint.stop.load(Ordering::Acquire)&&s.failed&&s.frontier==0&&s.length.is_none());
                assert!(endpoint.seek_entity.get().is_none());
            }
        }
    }

    #[test]
    fn progressive_preadmission_http_5xx_retries_only_complete_rejected_headers() {
        use std::{net::TcpListener,time::{Duration,Instant}};
        // This is the actual cold RAM producer, not the direct FFmpeg
        // HTTP path, and no downstream reader or range worker may rescue it.
        const TIMEOUT: &[u8] = TIMEOUT_RESPONSE.as_bytes();
        const BUSY:&[u8]=b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\nRetry-After: 600\r\nConnection: close\r\n\r\nFAIL";
        const GATEWAY:&[u8]=b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        const OK:&[u8]=b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nGOOD";
        let cases: &[(&str,&[&[u8]],bool,bool)] = &[
            ("recover", &[BUSY,OK], true,false),
            ("timeout", &[TIMEOUT,OK], true,false),
            ("timeout-budget", &[TIMEOUT,TIMEOUT,TIMEOUT], false,false),
            ("timeout-partial", &[b"HTTP/1.1 408 Request Timeout\r\nContent-Length: 0\r\n"],false,false),
            ("recover-encoded-error", &[b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nContent-Encoding: gzip\r\nConnection: close\r\n\r\n",OK],true,false),
            ("empty-budget", &[BUSY,GATEWAY,BUSY], false,false),
            ("rate-limited", &[b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"],false,false),
            ("denied", &[b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"],false,false),
            ("malformed-range", &[b"HTTP/1.1 503 Service Unavailable\r\nContent-Range: invalid\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"],false,false),
            ("truncated-5xx", &[b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n"],false,false),
            ("cancel-backoff", &[BUSY], false,true),
        ];
        for &(case,responses,success,cancel) in cases {
            let listener=TcpListener::bind("127.0.0.1:0").unwrap();
            let url=format!("http://{}/initial",listener.local_addr().unwrap());
            listener.set_nonblocking(true).unwrap();
            let origin=std::thread::spawn(move||{
                for body in responses {
                    let (mut socket,request)=reconnect_fixture_request(&listener);
                    assert!(request.starts_with("get /initial "),"case={case}");
                    assert!(!request.contains("\r\nrange:")&&!request.contains("\r\nif-range:"),"case={case}");
                    socket.write_all(body).unwrap();
                    drop(socket);
                }
                let until=Instant::now()+Duration::from_millis(650);
                while Instant::now()<until {
                    assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock),"unexpected GET case={case}");
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
            let cache=progressive_with_admission(url,Admission::Peek).unwrap();
            let endpoint=cache.endpoint.clone();
            {
                let mut s=endpoint.state.0.lock().unwrap();
                endpoint.admit(&mut s,false);
            }
            if cancel {
                let deadline=Instant::now()+Duration::from_secs(2);
                loop {
                    let s=endpoint.state.0.lock().unwrap();
                    assert!(!s.done,"case={case} completed before backoff");
                    if s.retrying {
                        assert!(s.length.is_none()&&s.peek_origin.is_none()&&s.frontier==0);
                        assert!(endpoint.seek_entity.get().is_none());
                        break;
                    }
                    drop(s);
                    assert!(Instant::now()<deadline,"case={case} missing backoff");
                    std::thread::sleep(Duration::from_millis(1));
                }
            } else {
                let s=endpoint.state.0.lock().unwrap();
                let(s,t)=endpoint.state.1.wait_timeout_while(s,Duration::from_secs(3),|s|!s.done).unwrap();
                assert!(!t.timed_out()&&s.done&&!s.retrying,"case={case}");
                assert_eq!(s.failed,!success,"case={case}");
                assert_eq!(s.frontier,if success{4}else{0},"case={case}");
                assert_eq!(s.length,if success{Some(4)}else{None},"case={case}");
                assert_eq!(s.peek_origin.is_some(),success,"case={case}: only the media response admits identity");
                assert!(!s.identity_refused&&endpoint.seek_entity.get().is_none(),"case={case}");
                let mut bytes=[0;4];
                let n=endpoint.cache.read(0,&mut bytes);
                assert_eq!(n,if success{4}else{0},"case={case}");
                if success {assert_eq!(&bytes,b"GOOD","never publish the 5xx body");}
            }
            drop(cache);
            origin.join().unwrap();
            let s=endpoint.state.0.lock().unwrap();
            let(s,t)=endpoint.state.1.wait_timeout_while(s,Duration::from_secs(2),|s|!s.done).unwrap();
            assert!(!t.timed_out()&&s.done&&!s.retrying,"case={case} terminal");
            if cancel {
                assert!(endpoint.stop.load(Ordering::Acquire)&&s.failed&&s.frontier==0&&s.length.is_none());
                assert!(s.peek_origin.is_none()&&endpoint.seek_entity.get().is_none());
            }
        }
    }

    #[test]
    fn progressive_incomplete_header_eof_initial_recovers_only_unadmitted_get() {
        progressive_incomplete_header_eof_cases(false);
    }
    #[test]
    fn progressive_incomplete_header_eof_resume_recovers_only_exact_frontier() {
        progressive_incomplete_header_eof_cases(true);
    }
    fn progressive_incomplete_header_eof_cases(resumed:bool) {
        use std::{net::TcpListener,time::{Duration,Instant}};
        let initial_cut="HTTP/1.1 200 OK\r\nETag: \"unadmitted\"\r\n";
        let initial_ok="HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nABCDEF";
        let head="HTTP/1.1 200 OK\r\nContent-Length: 6\r\nETag: \"fixed\"\r\nConnection: close\r\n\r\nAB";
        // No Content-Length: actual libcurl can return CURLE_OK at EOF
        // despite no terminating header line. Neither response is admitted.
        let range_cut="HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 2-5/6\r\nETag: \"fixed\"\r\n";
        let range_ok="HTTP/1.1 206 Partial Content\r\nContent-Length: 4\r\nContent-Range: bytes 2-5/6\r\nETag: \"fixed\"\r\nConnection: close\r\n\r\nCDEF";
        for (case,resume,replies,expected,refused) in [
            ("initial-cut",false,vec![initial_cut,initial_ok],true,false),
            ("initial-empty-budget",false,vec![initial_cut,initial_cut,initial_cut],false,false),
            ("initial-malformed",false,vec!["HTTP/1.1 200 OK\r\nContent-Range: invalid\r\n"],false,false),
            ("initial-complete-redirect-refusal",false,vec!["HTTP/1.1 302 Found\r\nContent-Length: 0\r\n\r\n"],false,false),
            ("resume-cut",true,vec![head,range_cut,range_ok],true,false),
            ("resume-empty-budget",true,vec![head,range_cut,range_cut,range_cut],false,false),
            ("resume-partial-changed",true,vec![head,"HTTP/1.1 206 Partial Content\r\nETag: \"other\"\r\n"],false,false),
            // With Content-Length this premature EOF often returns 18,
            // not 0. It still cannot renew a contradicted identity.
            ("resume-partial-changed-length",true,vec![head,"HTTP/1.1 206 Partial Content\r\nContent-Length: 4\r\nETag: \"other\"\r\n"],false,false),
            ("resume-partial-wrong-range",true,vec![head,"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 3-5/6\r\n"],false,false),
            ("resume-partial-impossible-length",true,vec![head,"HTTP/1.1 206 Partial Content\r\nContent-Length: 5\r\n"],false,false),
            ("resume-complete-changed",true,vec![head,"HTTP/1.1 206 Partial Content\r\nContent-Length: 4\r\nContent-Range: bytes 2-5/6\r\nETag: \"other\"\r\n\r\nCDEF"],false,true),
            ("resume-complete-redirect-refusal",true,vec![head,"HTTP/1.1 302 Found\r\nContent-Length: 0\r\n\r\n"],false,false),
        ] {
            if resume!=resumed{continue;}
            let listener=TcpListener::bind("127.0.0.1:0").unwrap();
            let url=format!("http://{}/partial",listener.local_addr().unwrap());
            listener.set_nonblocking(true).unwrap();
            let origin=std::thread::spawn(move||{
                for (n,reply) in replies.into_iter().enumerate(){
                    let (mut socket,request)=reconnect_fixture_request(&listener);
                    assert!(request.starts_with("get /partial "),"{case}: {request}");
                    if resume&&n>0{
                        assert!(request.contains("\r\nrange: bytes=2-\r\n"),"{case}: {request}");
                        assert!(request.contains("\r\nif-range: \"fixed\"\r\n"),"{case}: {request}");
                    }else{
                        assert!(!request.contains("\r\nrange:")&&!request.contains("\r\nif-range:"),"{case}: {request}");
                    }
                    socket.write_all(reply.as_bytes()).unwrap();
                }
                let until=Instant::now()+Duration::from_millis(650);
                while Instant::now()<until{
                    assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock),"unexpected extra GET: {case}");
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
            let cache=progressive_ram(url).unwrap();
            {
                let mut s=cache.endpoint.state.0.lock().unwrap();
                cache.endpoint.admit(&mut s,true);
            }
            origin.join().unwrap();
            let s=cache.endpoint.state.0.lock().unwrap();
            let(s,timeout)=cache.endpoint.state.1.wait_timeout_while(s,Duration::from_secs(3),|s|!s.done).unwrap();
            assert!(!timeout.timed_out()&&s.done&&!s.retrying,"{case}");
            assert_eq!(s.failed,!expected,"{case}");
            assert_eq!(s.identity_refused,refused,"{case}");
            let frontier=if expected{6}else if resume{2}else{0};
            assert_eq!(s.frontier,frontier,"{case}");
            assert_eq!(s.length,if expected||resume{Some(6)}else{None},"{case}");
            let mut bytes=[0;6];
            assert_eq!(cache.endpoint.cache.read(0,&mut bytes),frontier as usize,"{case}");
            assert_eq!(&bytes[..frontier as usize],&b"ABCDEF"[..frontier as usize],"{case}");
            assert_eq!(cache.endpoint.seek_entity.get().is_some(),resume,"{case}");
        }
    }

    #[test]
    fn progressive_zero_body_resume_requires_exact_entity_and_bounded_progress(){
        use std::{net::TcpListener,time::{Duration,Instant}};
        // Exercise the primary producer directly; no independent downstream
        // far-range relay may rescue it and hide a terminal first GET.
        for case in 0..4 {
            let listener=TcpListener::bind("127.0.0.1:0").unwrap();
            let url=format!("http://{}/zero",listener.local_addr().unwrap());
            listener.set_nonblocking(true).unwrap();
            let origin=std::thread::spawn(move||{
                let (mut initial,request)=reconnect_fixture_request(&listener);
                assert!(!request.contains("\r\nrange:"));
                let validator=if case==2{""}else{"ETag: \"fixed\"\r\n"};
                write!(initial,"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n{validator}Connection: close\r\n\r\n").unwrap();
                drop(initial); // header admitted, zero body bytes
                let attempts=match case{2=>0,3=>2,_=>1};
                for _ in 0..attempts {
                    let (mut media,request)=reconnect_fixture_request(&listener);
                    assert!(request.starts_with("get /zero "));
                    assert!(request.contains("\r\nrange: bytes=0-\r\n"),"{request:?}");
                    assert!(request.contains("\r\nif-range: \"fixed\"\r\n"),"{request:?}");
                    let entity=if case==1{"changed"}else{"fixed"};
                    let body=if case==3{""}else{"012345"};
                    write!(media,"HTTP/1.1 206 Partial Content\r\nContent-Length: 6\r\nContent-Range: bytes 0-5/6\r\nETag: \"{entity}\"\r\nConnection: close\r\n\r\n{body}").unwrap();
                }
                // No blind retry for unvalidated data, no replay after a
                // contradictory entity, and the initial zero-progress GET
                // itself counts toward the three-attempt no-progress cap.
                let until=Instant::now()+Duration::from_millis(650);
                while Instant::now()<until{
                    assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock),"unexpected extra origin GET case={case}");
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
            let cache=progressive_ram(url).unwrap();
            {
                let mut s=cache.endpoint.state.0.lock().unwrap();
                cache.endpoint.admit(&mut s,true);
            }
            origin.join().unwrap();
            let s=cache.endpoint.state.0.lock().unwrap();
            let(s,timeout)=cache.endpoint.state.1.wait_timeout_while(s,Duration::from_secs(2),|s|!s.done).unwrap();
            assert!(!timeout.timed_out()&&s.done&&!s.retrying,"case={case}");
            let mut bytes=[0;6];
            if case==0{
                assert!(!s.failed&&!s.identity_refused);
                assert_eq!(s.frontier,6);
                assert_eq!(cache.endpoint.cache.read(0,&mut bytes),6);
                assert_eq!(&bytes,b"012345");
            }else{
                assert!(s.failed);
                assert_eq!(s.identity_refused,case==1);
                assert_eq!(s.frontier,0);
                assert_eq!(cache.endpoint.cache.read(0,&mut bytes),0);
            }
        }
    }

    #[test]
    fn progressive_capped_ranges_resume_contiguous_only() {
        use std::{net::TcpListener,time::{Duration,Instant}};
        // Direct primary producer: no second downstream range worker can
        // rescue it. A complete short 206 is followed immediately by the
        // next range; a truncated short 206 uses the existing retry budget.
        for case in 0..6 {
            let listener=TcpListener::bind("127.0.0.1:0").unwrap();
            let url=format!("http://{}/capped",listener.local_addr().unwrap());
            listener.set_nonblocking(true).unwrap();
            let origin=std::thread::spawn(move||{
                let (mut initial,request)=reconnect_fixture_request(&listener);
                assert!(!request.contains("\r\nrange:"));
                initial.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nETag: \"fixed\"\r\nConnection: close\r\n\r\n012").unwrap();
                drop(initial);
                // requested offset, actual range start/end, total, length,
                // validator, body (one intentional short transport error).
                let responses:Vec<(u64,u64,u64,u64,u64,&str,&str)>=match case{
                    0=>vec![(3,3,4,10,2,"fixed","34"),(5,5,7,10,3,"fixed","5"),
                        (6,6,7,10,2,"fixed","67"),(8,8,9,10,2,"fixed","89")],
                    1=>vec![(3,4,5,10,2,"fixed","45")],
                    2=>vec![(3,3,4,11,2,"fixed","34")],
                    3=>vec![(3,3,4,10,2,"changed","34")],
                    4=>vec![(3,3,4,10,3,"fixed","345")],
                    _=>vec![(3,3,10,10,8,"fixed","34567890")],
                };
                for (offset,first,last,total,length,tag,body) in responses{
                    let(mut media,request)=reconnect_fixture_request(&listener);
                    assert!(request.starts_with("get /capped "));
                    assert!(request.contains(&format!("\r\nrange: bytes={offset}-\r\n")));
                    assert!(request.contains("\r\nif-range: \"fixed\"\r\n"));
                    write!(media,"HTTP/1.1 206 Partial Content\r\nContent-Length: {length}\r\nContent-Range: bytes {first}-{last}/{total}\r\nETag: \"{tag}\"\r\nConnection: close\r\n\r\n{body}").unwrap();
                }
                let until=Instant::now()+Duration::from_millis(650);
                while Instant::now()<until{
                    assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock),"unexpected extra GET case={case}");
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
            let cache=progressive_ram(url).unwrap();
            {
                let mut s=cache.endpoint.state.0.lock().unwrap();
                cache.endpoint.admit(&mut s,true);
            }
            origin.join().unwrap();
            let s=cache.endpoint.state.0.lock().unwrap();
            let(s,timeout)=cache.endpoint.state.1.wait_timeout_while(s,Duration::from_secs(2),|s|!s.done).unwrap();
            assert!(!timeout.timed_out()&&s.done&&!s.retrying,"case={case}");
            let mut bytes=[0;10];
            if case==0{
                assert!(!s.failed&&!s.identity_refused);
                assert_eq!(s.frontier,10);
                assert_eq!(cache.endpoint.cache.read(0,&mut bytes),10);
                assert_eq!(&bytes,b"0123456789");
            }else{
                assert!(s.failed&&s.identity_refused,"case={case}");
                assert_eq!(s.frontier,3);
                assert_eq!(cache.endpoint.cache.read(0,&mut bytes),3);
                assert_eq!(&bytes[..3],b"012");
            }
        }
    }

    #[test]
    fn progressive_capped_response_fences_exclusive_body_end() {
        // Direct production helper: libcurl may itself reject/truncate a
        // malformed overlong wire body before our callback observes it.
        let end=progressive_response_end(Some((3,4,10)),Some(2),3,10);
        assert_eq!(end,Some(5));
        assert_eq!(progressive_body_end(3,2,end),Some(5));
        assert_eq!(progressive_body_end(3,3,end),None);
        assert_eq!(progressive_body_end(5,1,end),None);
        assert_eq!(progressive_response_end(Some((3,2,10)),Some(0),3,10),None);
        assert_eq!(progressive_response_end(Some((3,10,10)),Some(8),3,10),None);
        assert_eq!(progressive_response_end(Some((3,4,10)),None,3,10),None);
        assert_eq!(progressive_response_end(Some((u64::MAX-1,u64::MAX-1,u64::MAX)),Some(1),u64::MAX-1,u64::MAX),Some(u64::MAX));
        assert_eq!(progressive_body_end(u64::MAX,1,None),None);
    }

    #[test]
    fn finite_range_capped_response_fences_requested_and_admitted_end() {
        let expected=(100,109,1000);
        assert_eq!(finite_range_response_end(Some((100,102,1000)),Some(3),expected),Some(103));
        assert_eq!(finite_range_response_end(Some((100,109,1000)),Some(10),expected),Some(110));
        for (range,length) in [
            ((101,102,1000),2),
            ((100,102,1001),3),
            ((100,110,1000),11),
            ((100,102,1000),4),
            ((100,99,1000),0),
        ] {
            assert_eq!(finite_range_response_end(Some(range),Some(length),expected),None);
        }
        let limit=finite_range_response_end(Some((100,102,1000)),Some(3),expected);
        assert_eq!(progressive_body_end(100,3,limit),Some(103));
        assert_eq!(progressive_body_end(100,4,limit),None);
        assert_eq!(progressive_body_end(103,1,limit),None);
        assert_eq!(finite_range_response_end(Some((u64::MAX-1,u64::MAX-1,u64::MAX)),Some(1),(u64::MAX-1,u64::MAX-1,u64::MAX)),Some(u64::MAX));
    }

    #[test]
    fn finite_range_capped_responses_continue_from_exact_committed_frontier() {
        use std::{io::Read,net::{TcpListener,TcpStream},time::{Duration,Instant}};
        // Exercise the genuine scoped relay, not the separate primary
        // progressive producer. Small exact bytes avoid any media or
        // cache pressure; the downstream response is shorter than the
        // origin's requested read-ahead.
        for case in 0..8 {
            let start=4080u64;
            let end=4087u64;
            let cache=ByteCache::new();
            let stop=AtomicBool::new(false);
            let generation=AtomicU64::new(1);
            let unsupported=AtomicBool::new(false);
            let transfer=(Mutex::new(Transfer::default()),std::sync::Condvar::new());
            cache.begin_read(1,start);
            if case==1 {assert!(cache.write_sequential(start,b"AB",&stop));}
            let missing=cache.contiguous_end(start);
            assert_eq!(missing,if case==1{4082}else{4080});
            let peer=TcpListener::bind("127.0.0.1:0").unwrap();
            peer.set_nonblocking(true).unwrap();
            let entity=SeekEntity{url:CString::new(format!("http://{}/capped-seek",peer.local_addr().unwrap())).unwrap(),validator:RangeValidator::Tag("\"fixed\"".into()),length:4096};
            let origin=std::thread::spawn(move||{
                // requested start, response start/end/total, declared
                // length, identity, actual payload. The valid case includes
                // a complete capped segment and a truncated capped segment.
                let mut responses:Vec<(u64,u64,u64,u64,u64,&str,&str)>=match case{
                    0|1=>vec![
                        (4082,4082,4084,4096,3,"fixed","C"),
                        (4083,4083,4085,4096,3,"fixed","DEF"),
                        (4086,4086,4089,4096,4,"fixed","GHIJ"),
                        (4090,4090,4095,4096,6,"fixed","KLMNOP"),
                    ],
                    2=>vec![(4080,4081,4082,4096,2,"fixed","BC")],
                    3=>vec![(4080,4080,4081,4097,2,"fixed","AB")],
                    4=>vec![(4080,4080,4081,4096,2,"changed","AB")],
                    5=>vec![(4080,4080,4081,4096,3,"fixed","ABC")],
                    6=>vec![(4080,4080,4081,4096,2,"fixed","AB"),(4082,4082,4083,4096,2,"changed","CD")],
                    _=>vec![(4080,4080,4081,4096,2,"fixed","");3],
                };
                if case==0 {responses.insert(0,(4080,4080,4081,4096,2,"fixed","AB"));}
                for (requested,first,last,total,length,tag,body) in responses {
                    let (mut socket,request)=reconnect_fixture_request(&peer);
                    assert!(request.starts_with("get /capped-seek "));
                    assert!(request.contains(&format!("\r\nrange: bytes={requested}-4095\r\n")),"wrong missing frontier");
                    assert!(request.contains("\r\nif-range: \"fixed\"\r\n"));
                    let _=write!(socket,"HTTP/1.1 206 Partial Content\r\nContent-Length: {length}\r\nContent-Range: bytes {first}-{last}/{total}\r\nETag: \"{tag}\"\r\nConnection: close\r\n\r\n{body}");
                }
                let until=Instant::now()+Duration::from_millis(650);
                while Instant::now()<until {
                    assert!(matches!(peer.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock),"unexpected extra GET case={case}");
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
            let listener=TcpListener::bind("127.0.0.1:0").unwrap();
            let mut client=TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let (mut stream,_)=listener.accept().unwrap();
            let header=format!("HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",end-start+1);
            assert!(matches!(relay_random_range(&entity,start,missing,end,&mut stream,&header,&stop,&generation,1,&unsupported,&cache,&transfer),RandomRead::Finished));
            drop(stream);origin.join().unwrap();
            let mut output=String::new();client.read_to_string(&mut output).unwrap();
            let mut bytes=[0;16];
            if case<=1 {
                assert_eq!(output,format!("{header}ABCDEFGH"));
                assert_eq!(cache.contiguous_end(start),4096);
                assert_eq!(cache.read(start,&mut bytes),16);
                assert_eq!(&bytes,b"ABCDEFGHIJKLMNOP");
                assert!(matches!(transfer.0.lock().unwrap().range_health,RangeHealth::Ready));
            } else if case==6 {
                assert_eq!(output,format!("{header}AB"));
                assert_eq!(cache.contiguous_end(start),4082);
                assert_eq!(cache.read(start,&mut bytes),2);
                assert_eq!(&bytes[..2],b"AB");
                assert!(matches!(transfer.0.lock().unwrap().range_health,RangeHealth::Failed));
            } else if case==7 {
                // Valid headers may commit the downstream response, but
                // three bodyless attempts cannot renew the retry budget.
                assert_eq!(output,header);
                assert_eq!(cache.contiguous_end(start),start);
                assert_eq!(cache.read(start,&mut bytes),0);
                assert!(matches!(transfer.0.lock().unwrap().range_health,RangeHealth::Failed));
            } else {
                assert!(output.starts_with("HTTP/1.1 502 Bad Gateway\r\n"));
                assert!(output.ends_with("\r\n\r\n"));
                assert_eq!(cache.contiguous_end(start),start);
                assert_eq!(cache.read(start,&mut bytes),0);
                assert!(matches!(transfer.0.lock().unwrap().range_health,RangeHealth::Failed));
            }
            assert!(!unsupported.load(Ordering::Acquire));
            assert_eq!(generation.load(Ordering::Acquire),1);
        }
    }

    #[test]
    fn finite_range_interrupted_header_retries_only_exact_unadmitted_entity() {
        use std::{io::Read,net::{TcpListener,TcpStream},time::{Duration,Instant}};
        // Actual libcurl multi + loopback, not a mock of the origin state.
        // A partial 206 (EOF before blank line) can report CURLE_OK.
        let valid="HTTP/1.1 206 Partial Content\r\nContent-Length: 8\r\nContent-Range: bytes 4088-4095/4096\r\nETag: \"fixed\"\r\nConnection: close\r\n\r\nABCDEFGH";
        let partial="HTTP/1.1 206 Partial Content\r\nContent-Length: 8\r\nETag: \"fixed\"\r\n";
        for (case,replies,expected) in [
            ("timeout",vec![TIMEOUT_RESPONSE,valid],true),
            ("timeout-budget",vec![TIMEOUT_RESPONSE;3],false),
            ("partial-timeout",vec!["HTTP/1.1 408 Request Timeout\r\nContent-Length: 0\r\n"],false),
            ("partial-206",vec![partial,valid],true),
            ("partial-no-length",vec!["HTTP/1.1 206 Partial Content\r\nETag: \"fixed\"\r\n",valid],true),
            ("three-empty",vec![partial,partial,partial],false),
            ("changed-partial",vec!["HTTP/1.1 206 Partial Content\r\nETag: \"other\"\r\n"],false),
            ("weak-partial",vec!["HTTP/1.1 206 Partial Content\r\nETag: W/\"fixed\"\r\n"],false),
            ("malformed-partial",vec!["HTTP/1.1 206 Partial Content\r\nContent-Range: malformed\r\n"],false),
            ("wrong-range-partial",vec!["HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 4089-4095/4096\r\n"],false),
            ("completed-incomplete-206",vec!["HTTP/1.1 206 Partial Content\r\nContent-Length: 8\r\nETag: \"fixed\"\r\n\r\n"],false),
            ("completed-changed-206",vec!["HTTP/1.1 206 Partial Content\r\nContent-Length: 8\r\nContent-Range: bytes 4088-4095/4096\r\nETag: \"other\"\r\n\r\nABCDEFGH"],false),
        ] {
            let start=4088u64;let end=4095u64;
            let cache=ByteCache::new();
            let stop=AtomicBool::new(false);
            let generation=AtomicU64::new(1);
            let unsupported=AtomicBool::new(false);
            let transfer=(Mutex::new(Transfer::default()),std::sync::Condvar::new());
            cache.begin_read(1,start);
            let peer=TcpListener::bind("127.0.0.1:0").unwrap();
            peer.set_nonblocking(true).unwrap();
            let entity=SeekEntity{url:CString::new(format!("http://{}/header-cut",peer.local_addr().unwrap())).unwrap(),
                validator:RangeValidator::Tag("\"fixed\"".into()),length:4096};
            let origin=std::thread::spawn(move||{
                for reply in replies {
                    let (mut socket,request)=reconnect_fixture_request(&peer);
                    assert!(request.contains("\r\nrange: bytes=4088-4095\r\n"),"{case}: {request}");
                    assert!(request.contains("\r\nif-range: \"fixed\"\r\n"),"{case}: {request}");
                    socket.write_all(reply.as_bytes()).unwrap();
                }
                let until=Instant::now()+Duration::from_millis(650);
                while Instant::now()<until {
                    assert!(matches!(peer.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock),"unexpected extra GET: {case}");
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
            let listener=TcpListener::bind("127.0.0.1:0").unwrap();
            let mut client=TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let (mut stream,_)=listener.accept().unwrap();
            let header="HTTP/1.1 206 Partial Content\r\nContent-Length: 8\r\nConnection: close\r\n\r\n";
            assert!(matches!(relay_random_range(&entity,start,start,end,&mut stream,header,&stop,&generation,1,&unsupported,&cache,&transfer),RandomRead::Finished));
            drop(stream);origin.join().unwrap();
            let mut output=String::new();client.read_to_string(&mut output).unwrap();
            let mut bytes=[0;8];
            if expected {
                assert_eq!(output,format!("{header}ABCDEFGH"),"{case}");
                assert_eq!(cache.read(start,&mut bytes),8);
                assert_eq!(&bytes,b"ABCDEFGH");
                assert!(matches!(transfer.0.lock().unwrap().range_health,RangeHealth::Ready));
            } else {
                assert!(output.starts_with("HTTP/1.1 502 Bad Gateway\r\n"),"{case}: {output:?}");
                assert_eq!(cache.contiguous_end(start),start);
                assert_eq!(cache.read(start,&mut bytes),0);
                assert!(matches!(transfer.0.lock().unwrap().range_health,RangeHealth::Failed));
            }
            assert!(!unsupported.load(Ordering::Acquire));
            assert_eq!(generation.load(Ordering::Acquire),1);
        }
    }

    #[test]
    fn finite_range_reconnect_keeps_worker_cookie_and_progress_budget(){
        use std::{net::TcpListener,sync::mpsc,time::Duration};
        let listener=TcpListener::bind("127.0.0.1:0").unwrap();
        let url=format!("http://{}/media",listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let (release,wait)=mpsc::channel();
        let origin=std::thread::spawn(move||{
            let (mut initial,request)=reconnect_fixture_request(&listener);
            assert!(!request.contains("range:"));
            write!(initial,"HTTP/1.1 200 OK\r\nContent-Length: 1048576\r\nETag: \"fixed\"\r\n\r\n0").unwrap();
            for offset in 0..6{
                let (mut media,request)=reconnect_fixture_request(&listener);
                let start=524288+offset;
                assert!(request.contains(&format!("range: bytes={start}-1048575\r\n")));
                assert!(request.contains("if-range: \"fixed\"\r\n"));
                if offset==0 {assert!(!request.contains("cookie:"));}else{assert!(request.contains("\r\ncookie: fixture=range\r\n"));}
                let cookie=if offset==0{"Set-Cookie: fixture=range; Path=/\r\n"}else{""};
                write!(media,"HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-1048575/1048576\r\nETag: \"fixed\"\r\n{cookie}Connection: close\r\n\r\n{offset}",1048576-start).unwrap();
            }
            let _=wait.recv_timeout(Duration::from_secs(5));
        });
        let cache=progressive_ram(url).unwrap();
        assert!(local_request(&cache.url,"Range: bytes=524288-524293\r\n").ends_with("\r\n\r\n012345"));
        drop(cache);
        release.send(()).unwrap();
        origin.join().unwrap();
    }

    #[test]
    fn capped_sparse_ranges_reuse_connection_pool_until_actual_disconnect() {
        use std::{io::Read,net::{TcpListener,TcpStream},time::{Duration,Instant}};
        let peer=TcpListener::bind("127.0.0.1:0").unwrap();peer.set_nonblocking(true).unwrap();
        let start=1024;let end=1033;let total=4096;
        let entity=SeekEntity{url:CString::new(format!("http://{}/sample",peer.local_addr().unwrap())).unwrap(),
            validator:RangeValidator::Tag("\"fixed\"".into()),length:total};
        // The old implementation still gets all bytes; only its additional
        // accepted TCP connections are the expected negative control.
        let origin=std::thread::spawn(move|| {
            let mut current:Option<TcpStream>=None;
            let mut accepts=0usize;let mut owners=Vec::new();
            for (lo,hi,body,cut) in [(1024,1025,b"ab".as_slice(),false),
                (1026,1027,b"cd".as_slice(),false),(1028,1031,b"e".as_slice(),true),
                (1029,4095,b"".as_slice(),false)] {
                // On a retained keep-alive socket read the next complete
                // request. A peer EOF/reset before any header permits a
                // new accept; malformed/partial headers never do.
                let mut request=Vec::new();
                if let Some(socket)=current.as_mut() {
                    let deadline=Instant::now()+Duration::from_secs(3);
                    while !request.ends_with(b"\r\n\r\n") {
                        assert!(request.len()<16384&&Instant::now()<deadline,"fixture keep-alive request deadline");
                        let mut byte=[0u8];
                        match socket.read(&mut byte) {
                            Ok(0) => {assert!(request.is_empty(),"partial request before EOF");break;}
                            Ok(1) => request.push(byte[0]),
                            Ok(_) => unreachable!(),
                            Err(e) if e.kind()==std::io::ErrorKind::ConnectionReset&&request.is_empty()=>break,
                            Err(e) if matches!(e.kind(),std::io::ErrorKind::WouldBlock|std::io::ErrorKind::TimedOut|std::io::ErrorKind::Interrupted)=>{},
                            Err(e)=>panic!("fixture keep-alive read: {e}"),
                        }
                    }
                }
                let req=if request.is_empty() {
                    let (socket,req)=reconnect_fixture_request(&peer);current=Some(socket);accepts+=1;req
                } else {String::from_utf8(request).unwrap().to_ascii_lowercase()};
                owners.push(accepts);
                assert!(req.starts_with("get /sample "));
                assert!(req.contains(&format!("\r\nrange: bytes={lo}-4095\r\n")),"{req}");
                assert!(req.contains("\r\nif-range: \"fixed\"\r\n"));
                if lo==1024 {assert!(!req.contains("cookie:"));}
                else {assert!(req.contains("\r\ncookie: fixture=range\r\n"),"{req}");}
                let cookie=if lo==1024 {"Set-Cookie: fixture=range; Path=/\r\n"}else{""};
                let socket=current.as_mut().unwrap();socket.set_write_timeout(Some(Duration::from_secs(3))).unwrap();
                write!(socket,"HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {lo}-{hi}/{total}\r\nETag: \"fixed\"\r\n{cookie}Connection: keep-alive\r\n\r\n",hi-lo+1).unwrap();
                if lo==1029 {socket.write_all(&vec![b'f';(hi-lo+1) as usize]).unwrap();}
                else{socket.write_all(body).unwrap();}
                if cut {let socket=current.take().unwrap();socket.shutdown(std::net::Shutdown::Both).unwrap();drop(socket);}
            }
            owners
        });
        let cache=ByteCache::new();let stop=AtomicBool::new(false);let generation=AtomicU64::new(1);
        let unsupported=AtomicBool::new(false);let transfer=(Mutex::new(Transfer::default()),std::sync::Condvar::new());
        cache.begin_read(1,start);
        let listener=TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client=TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(6))).unwrap();
        let (mut stream,_)=listener.accept().unwrap();
        let header=format!("HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",end-start+1);
        let expected=format!("{header}abcdefffff");
        let client=std::thread::spawn(move||{
            let mut output=String::new();client.read_to_string(&mut output).unwrap();
            assert_eq!(output,expected,"all original bytes across caps and real mid-body disconnect");
        });
        assert!(matches!(relay_random_range(&entity,start,start,end,&mut stream,&header,&stop,&generation,1,&unsupported,&cache,&transfer),RandomRead::Finished));
        drop(stream);client.join().unwrap();
        let owners=origin.join().unwrap();
        assert_eq!(cache.contiguous_end(start),total);
        assert!(matches!(transfer.0.lock().unwrap().range_health,RangeHealth::Ready));
        assert!(!unsupported.load(Ordering::Acquire));
        eprintln!("SPARSE_CAPPED_CONNECTION_OWNERS {owners:?}");
        assert_eq!(owners,[1,1,1,2],"two complete caps and third attempted partial must reuse the live socket; actual disconnect opens exactly one replacement");
    }

    #[test]
    fn scoped_range_cancellation_after_cap_detaches_idle_origin() {
        use std::{io::Read,net::{TcpListener,TcpStream},time::{Duration,Instant}};
        let peer=TcpListener::bind("127.0.0.1:0").unwrap();peer.set_nonblocking(true).unwrap();
        let entity=SeekEntity{url:CString::new(format!("http://{}/sample",peer.local_addr().unwrap())).unwrap(),
            validator:RangeValidator::Tag("\"fixed\"".into()),length:4096};
        let (ready,seen)=std::sync::mpsc::channel();
        let origin=std::thread::spawn(move|| {
            let (mut socket,request)=reconnect_fixture_request(&peer);
            assert!(request.contains("\r\nrange: bytes=1024-4095\r\n"));
            assert!(request.contains("\r\nif-range: \"fixed\"\r\n"));
            socket.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Length: 2\r\nContent-Range: bytes 1024-1025/4096\r\nETag: \"fixed\"\r\nConnection: close\r\n\r\nab").unwrap();
            drop(socket);
            let (mut stalled,request)=reconnect_fixture_request(&peer);
            assert!(request.contains("\r\nrange: bytes=1026-4095\r\n"));
            assert!(request.contains("\r\nif-range: \"fixed\"\r\n"));
            ready.send(()).unwrap();
            // Deliberately never send the second response. A generation
            // replacement must detach/close the live upstream socket.
            stalled.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            match stalled.read(&mut [0u8;1]) {
                Ok(0)=>{},
                Err(e) if e.kind()==std::io::ErrorKind::ConnectionReset=>{},
                other=>panic!("cancelled origin did not close: {other:?}"),
            }
            assert!(matches!(peer.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
        });
        let cache=ByteCache::new();let stop=AtomicBool::new(false);let generation=AtomicU64::new(1);
        let unsupported=AtomicBool::new(false);let transfer=(Mutex::new(Transfer::default()),std::sync::Condvar::new());
        cache.begin_read(1,1024);
        let listener=TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client=TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let (mut stream,_)=listener.accept().unwrap();
        let header="HTTP/1.1 206 Partial Content\r\nContent-Length: 10\r\nConnection: close\r\n\r\n";
        std::thread::scope(|scope| {
            let worker=scope.spawn(|| {
                let result=relay_random_range(&entity,1024,1024,1033,&mut stream,header,&stop,&generation,1,&unsupported,&cache,&transfer);
                drop(stream);
                result
            });
            seen.recv_timeout(Duration::from_secs(3)).unwrap();
            let mut prefix=vec![0u8;header.len()+2];client.read_exact(&mut prefix).unwrap();
            assert_eq!(prefix,format!("{header}ab").as_bytes());
            let cancelled_at=Instant::now();
            {
                let mut state=transfer.0.lock().unwrap();
                generation.store(2,Ordering::Release);
                cache.begin_read(2,20);
                state.range_health=RangeHealth::Idle;
                transfer.1.notify_all();
            }
            assert_eq!(client.read(&mut [0u8;1]).unwrap(),0,"cancelled local reader must close without more bytes");
            assert!(matches!(worker.join().unwrap(),RandomRead::Finished));
            assert!(cancelled_at.elapsed()<Duration::from_secs(2),"idle origin cancellation exceeded socket bound");
        });
        origin.join().unwrap();
        assert!(matches!(transfer.0.lock().unwrap().range_health,RangeHealth::Idle));
        assert_eq!(cache.contiguous_end(1024),1026);
        let until=Instant::now()+Duration::from_secs(1);
        let stats=loop{if let Some(stats)=cache.stats(){break stats;}assert!(Instant::now()<until);std::thread::sleep(Duration::from_millis(1));};
        assert_eq!(stats.cursor,20,"cancelled worker must not move the replacement reader");
    }

    #[test]
    fn progressive_full_response_with_ambiguous_tag_still_plays() {
        let (source, server) = loopback(
            b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nETag: \"base\"\r\nETag: \"base\"\r\nConnection: close\r\n\r\n012",
        );
        let cache = progressive_ram(source).unwrap();
        let received = local_request(&cache.url, "");
        assert!(received.starts_with("HTTP/1.1 200"));
        assert!(received.ends_with("\r\n\r\n012"));
        assert!(cache.endpoint.seek_entity.get().is_none());
        server.join().unwrap();
    }

    #[test]
    fn date_validator_requires_unambiguous_old_modification() {
        let lm = "Sun, 06 Nov 1994 08:49:37 GMT";
        let date = "Sun, 06 Nov 1994 08:50:37 GMT";
        let old_enough = |tag: Option<&str>, dates: &[&str], modified: &[&str]| {
            let mut headers = ResponseValidators::default();
            if let Some(tag) = tag {
                headers.record("etag", tag);
            }
            for date in dates {
                headers.record("date", date);
            }
            for lm in modified {
                headers.record("last-modified", lm);
            }
            matches!(headers.strong(), Some(RangeValidator::Modified(_)))
        };
        assert!(old_enough(None, &[date], &[lm]));
        assert!(!old_enough(None, &["Sun, 06 Nov 1994 08:50:36 GMT"], &[lm]));
        assert!(!old_enough(None, &[date, date], &[lm]));
        assert!(!old_enough(None, &[date], &[lm, lm]));
        assert!(!old_enough(Some("W/\"weak\""), &[date], &[lm]));
        assert!(!old_enough(None, &["Mon, 06 Nov 1994 08:50:37 GMT"], &[lm]));
        assert!(!old_enough(
            None,
            &[date],
            &["Sun, 31 Feb 1994 08:49:37 GMT"]
        ));
        assert_eq!(http_date("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        assert_eq!(http_date("Tue, 29 Feb 2000 00:00:00 GMT"), Some(951782400));
    }

    #[test]
    fn cold_range_accepts_only_matching_strong_date_validator() {
        use std::{io::Read, net::TcpListener, time::Duration};
        let lm = "Sun, 06 Nov 1994 08:49:37 GMT";
        let date = "Sun, 06 Nov 1994 08:50:37 GMT";
        for (modified, accepted) in [(lm, true), ("Sun, 06 Nov 1994 08:49:36 GMT", false)] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/sample", listener.local_addr().unwrap());
            listener.set_nonblocking(true).unwrap();
            let (release, wait) = std::sync::mpsc::channel();
            let origin = std::thread::spawn(move || {
                let accept = || {
                    let deadline = std::time::Instant::now() + Duration::from_secs(2);
                    loop {
                        match listener.accept() {
                            Ok((stream, _)) => break stream,
                            Err(e)
                                if e.kind() == std::io::ErrorKind::WouldBlock
                                    && std::time::Instant::now() < deadline =>
                            {
                                std::thread::sleep(Duration::from_millis(5))
                            }
                            Err(e) => panic!("expected origin request: {e}"),
                        }
                    }
                };
                let request = |stream: &mut std::net::TcpStream| {
                    stream
                        .set_read_timeout(Some(Duration::from_secs(1)))
                        .unwrap();
                    let mut bytes = Vec::new();
                    while !bytes.ends_with(b"\r\n\r\n") && bytes.len() < 16384 {
                        let mut byte = [0];
                        stream.read_exact(&mut byte).unwrap();
                        bytes.push(byte[0]);
                    }
                    String::from_utf8(bytes).unwrap()
                };
                let mut first = accept();
                assert!(request(&mut first).starts_with("GET /sample "));
                write!(first, "HTTP/1.1 200 OK\r\nContent-Length: 1048576\r\nDate: {date}\r\nLast-Modified: {lm}\r\n\r\n0").unwrap();
                let mut range = accept();
                let req = request(&mut range).to_ascii_lowercase();
                assert!(req.contains("range: bytes=524288-1048575\r\n"));
                assert!(req.contains(&format!("if-range: {}\r\n", lm.to_ascii_lowercase())));
                write!(range,"HTTP/1.1 206 Partial Content\r\nContent-Length: 524288\r\nContent-Range: bytes 524288-1048575/1048576\r\nDate: {date}\r\nLast-Modified: {modified}\r\nConnection: close\r\n\r\nxyz").unwrap();
                let block=[b'x';4096];let mut remaining=524288-3;
                while remaining>0{let n=remaining.min(block.len());if range.write_all(&block[..n]).is_err(){break;}remaining-=n;}
                let _ = wait.recv_timeout(Duration::from_secs(5));
            });
            let cache = progressive_ram(url).unwrap();
            let response = local_request(&cache.url, "Range: bytes=524288-524290\r\n");
            if accepted {
                assert!(response.ends_with("\r\n\r\nxyz"));
                assert!(coherent_cache_stats(&cache).range_verified);
                let deadline=std::time::Instant::now()+Duration::from_secs(2);
                loop {
                    if cache.endpoint.cache.contiguous_end(524288)==1048576{break;}
                    assert!(std::time::Instant::now()<deadline,"finite local read did not prefetch future bytes");
                    std::thread::sleep(Duration::from_millis(5));
                }
                assert!(local_request(&cache.url, "Range: bytes=524288-524290\r\n")
                    .ends_with("\r\n\r\nxyz"));
            } else {
                assert!(response.starts_with("HTTP/1.1 502"));
                assert!(!response.contains("xyz"));
            }
            drop(cache);
            release.send(()).unwrap();
            origin.join().unwrap();
        }
    }

    #[test]
    fn fast_failed_speculative_refill_does_not_reject_warm_bytes() {
        use std::{io::Read,net::{TcpListener,TcpStream},time::{Duration,Instant}};
        // Force a cold and two warm consumers to see the completed failure
        // first. The origin rejects the range; it never supplies new bytes.
        for (warm,end) in [(false,1027),(true,1027),(true,1031)] {
            let cache=ByteCache::new();
            let stop=AtomicBool::new(false);
            let generation=AtomicU64::new(1);
            let unsupported=AtomicBool::new(false);
            let transfer=(Mutex::new(Transfer::default()),std::sync::Condvar::new());
            let start=1024;
            cache.begin_read(1,start);
            if warm {assert!(cache.write_sequential(start,b"good",&stop));}
            let missing=cache.contiguous_end(start);
            assert_eq!(missing,if warm{1028}else{1024});
            let peer=TcpListener::bind("127.0.0.1:0").unwrap();
            peer.set_nonblocking(true).unwrap();
            let entity=SeekEntity{url:CString::new(format!("http://{}/sample",peer.local_addr().unwrap())).unwrap(),validator:RangeValidator::Tag("\"fixed\"".into()),length:4096};
            let origin=std::thread::spawn(move|| {
                let deadline=Instant::now()+Duration::from_secs(3);
                let mut socket=loop {
                    match peer.accept() {
                        Ok((socket,_))=>break socket,
                        Err(e) if e.kind()==std::io::ErrorKind::WouldBlock && Instant::now()<deadline=>
                            std::thread::sleep(Duration::from_millis(5)),
                        Err(e)=>panic!("fixture origin accept failed: {e}"),
                    }
                };
                socket.set_nonblocking(false).unwrap();
                socket.set_read_timeout(Some(Duration::from_millis(250))).unwrap();
                socket.set_write_timeout(Some(Duration::from_secs(1))).unwrap();
                let deadline=Instant::now()+Duration::from_secs(2);
                let mut request=Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    assert!(request.len()<16384&&Instant::now()<deadline,"fixture origin header deadline");
                    let mut byte=[0];socket.read_exact(&mut byte).unwrap();request.push(byte[0]);
                }
                let request=String::from_utf8(request).unwrap();
                assert!(request.starts_with("GET /sample "));
                let request=request.to_ascii_lowercase();
                assert!(request.contains(&format!("\r\nrange: bytes={missing}-4095\r\n")),"wrong cache frontier");
                assert!(request.contains("\r\nif-range: \"fixed\"\r\n"),"missing exact validator");
                socket.write_all(b"HTTP/1.1 412 Precondition Failed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            });
            let listener=TcpListener::bind("127.0.0.1:0").unwrap();
            let mut client=TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let (mut stream,_)=listener.accept().unwrap();
            RANGE_TEST_CONSUMER_AFTER_ORIGIN.store(cache.id(),Ordering::Release);
            let header=format!("HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",end-start+1);
            assert!(matches!(relay_random_range(&entity,start,missing,end,&mut stream,&header,&stop,&generation,1,&unsupported,&cache,&transfer),RandomRead::Finished));
            drop(stream);origin.join().unwrap();
            assert_eq!(RANGE_TEST_CONSUMER_AFTER_ORIGIN.load(Ordering::Acquire),0);
            let mut output=String::new();client.read_to_string(&mut output).unwrap();
            if warm {
                assert_eq!(output,format!("{header}good"),"retain exact prefix even when the requested suffix is unavailable");
                assert_eq!(cache.contiguous_end(start),1028);
            } else {
                assert!(output.starts_with("HTTP/1.1 502 Bad Gateway\r\n"));
                assert!(output.ends_with("\r\n\r\n"));
                assert_eq!(cache.contiguous_end(start),start);
            }
            assert!(matches!(transfer.0.lock().unwrap().range_health,RangeHealth::Failed));
            assert!(!unsupported.load(Ordering::Acquire));
        }
    }

    #[test]
    fn delayed_206_after_warm_client_eof_keeps_exact_delivered_cursor() {
        use std::{io::Read,net::{TcpListener,TcpStream},time::{Duration,Instant}};
        let cache=ByteCache::new();
        let stop=AtomicBool::new(false);
        let generation=AtomicU64::new(1);
        let unsupported=AtomicBool::new(false);
        let transfer=(Mutex::new(Transfer::default()),std::sync::Condvar::new());
        let start=1024;let end=1027;let missing=end+1;let total=4096;
        cache.begin_read(1,start);
        assert!(cache.write_sequential(start,b"good",&stop));
        assert_eq!(cache.contiguous_end(start),missing);
        let peer=TcpListener::bind("127.0.0.1:0").unwrap();
        peer.set_nonblocking(true).unwrap();
        let entity=SeekEntity{url:CString::new(format!("http://{}/sample",peer.local_addr().unwrap())).unwrap(),
            validator:RangeValidator::Tag("\"fixed\"".into()),length:total};
        // The actual local write-half EOF proves consume() completed its
        // warm range and published delivered before the remote 206 can arrive.
        let (origin_seen,seen)=std::sync::mpsc::channel();
        let (release,wait)=std::sync::mpsc::channel();
        let listener=TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client=TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let (mut stream,_)=listener.accept().unwrap();
        let header=format!("HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",end-start+1);
        let expected=format!("{header}good");
        let origin=std::thread::spawn(move|| {
            let (mut socket,request)=reconnect_fixture_request(&peer);
            assert!(request.starts_with("get /sample "));
            assert!(request.contains("\r\nrange: bytes=1028-4095\r\n"),"{request}");
            assert!(request.contains("\r\nif-range: \"fixed\"\r\n"));
            origin_seen.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(4)).unwrap();
            write!(socket,"HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {missing}-4095/{total}\r\nETag: \"fixed\"\r\nConnection: close\r\n\r\n",total-missing).unwrap();
            socket.write_all(&vec![b'n';(total-missing) as usize]).unwrap();
        });
        let client=std::thread::spawn(move|| {
            seen.recv_timeout(Duration::from_secs(3)).unwrap();
            let mut body=String::new();client.read_to_string(&mut body).unwrap();
            assert_eq!(body,expected,"only the exact already cached bytes precede origin admission");
            release.send(()).unwrap();
        });
        assert!(matches!(relay_random_range(&entity,start,missing,end,&mut stream,&header,&stop,&generation,1,&unsupported,&cache,&transfer),RandomRead::Finished));
        drop(stream);client.join().unwrap();origin.join().unwrap();
        assert_eq!(cache.contiguous_end(start),total);
        assert!(matches!(transfer.0.lock().unwrap().range_health,RangeHealth::Ready));
        assert!(!unsupported.load(Ordering::Acquire));
        let mut future=[0u8;3068];
        assert_eq!(cache.read(missing,&mut future),future.len());
        assert!(future.iter().all(|&n|n==b'n'));
        let until=Instant::now()+Duration::from_secs(1);
        let stats=loop{if let Some(stats)=cache.stats(){break stats;}assert!(Instant::now()<until);std::thread::sleep(Duration::from_millis(1));};
        assert!(stats.range_verified);
        assert_eq!(stats.cursor,missing,"late header must not rewind the already delivered warm prefix");
    }

    #[test]
    #[ignore="run with MYVID_COMPRESSED_CACHE_MIB=16 and one test thread"]
    fn warm_sparse_reader_replenishes_ahead_before_miss(){
        use std::{io::Read,net::TcpListener,time::{Duration,Instant}};
        let listener=TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url=format!("http://{}/movie",listener.local_addr().unwrap());
        let (release,wait)=std::sync::mpsc::channel();
        let (seen,requests)=std::sync::mpsc::channel();
        let mib=1024*1024u64;let total=48*mib;let start=28*mib;let first_end=start+4096-1+12*mib;
        let server=std::thread::spawn(move||{
            let accept=||{let deadline=Instant::now()+Duration::from_secs(5);loop{match listener.accept(){Ok((s,_))=>break s,Err(e) if e.kind()==std::io::ErrorKind::WouldBlock&&Instant::now()<deadline=>std::thread::sleep(Duration::from_millis(5)),Err(e)=>panic!("missing request {e}")}}};
            let request=|s:&mut TcpStream|{s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();let mut q=Vec::new();while !q.ends_with(b"\r\n\r\n"){let mut b=[0];s.read_exact(&mut b).unwrap();q.push(b[0]);}String::from_utf8(q).unwrap().to_ascii_lowercase()};
            let mut original=accept();assert!(request(&mut original).starts_with("get /movie "));
            write!(original,"HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nETag: \"fixed\"\r\n\r\nx").unwrap();
            for (lo,hi,cut) in [(start,first_end,Some(mib)),(start+mib,first_end,None),(first_end+1,43*mib+4095,None)] {
                let mut range=accept();let req=request(&mut range);
                // The second origin range starts at the first missing byte,
                // never at the warm reader's requested start.
                assert!(req.contains(&format!("range: bytes={lo}-{hi}\r\n")),"{req}");
                assert!(req.contains("if-range: \"fixed\"\r\n"));
                seen.send((lo,hi)).unwrap();
                write!(range,"HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {lo}-{hi}/{total}\r\nETag: \"fixed\"\r\nConnection: close\r\n\r\n",hi-lo+1).unwrap();
                let block=[b'x';65536];let mut left=cut.unwrap_or(hi-lo+1);while left>0{let n=left.min(block.len() as u64) as usize;range.write_all(&block[..n]).unwrap();left-=n as u64;}
            }
            let _=wait.recv_timeout(Duration::from_secs(5));
        });
        let cache=progressive_ram(url).unwrap();assert_eq!(cache.endpoint.cache.read_ahead(),12*mib);
        let (first,second)=(format!("Range: bytes={start}-{}\r\n",start+4095),format!("Range: bytes={}-{}\r\n",31*mib,31*mib+4095));
        let local=local_request(&cache.url,&first);let body=local.split_once("\r\n\r\n").unwrap().1;assert_eq!(body.len(),4096);
        assert_eq!(requests.recv_timeout(Duration::from_secs(2)).unwrap().0,start);
        assert_eq!(requests.recv_timeout(Duration::from_secs(2)).unwrap(),(start+mib,first_end));
        let until=Instant::now()+Duration::from_secs(4);
        while cache.endpoint.cache.contiguous_end(start)!=first_end+1{assert!(Instant::now()<until,"first refill did not complete");std::thread::sleep(Duration::from_millis(5));}
        // Warm client requests just 4KiB. Producer advances beyond old
        // frontier asynchronously instead of waiting until all cache is used.
        let local=local_request(&cache.url,&second);assert_eq!(local.split_once("\r\n\r\n").unwrap().1.len(),4096);
        let _=requests.recv_timeout(Duration::from_secs(2)).unwrap();
        let until=Instant::now()+Duration::from_secs(4);
        while cache.endpoint.cache.contiguous_end(31*mib)<43*mib+4096{assert!(Instant::now()<until,"warm refill did not complete");std::thread::sleep(Duration::from_millis(5));}
        drop(cache);release.send(()).unwrap();server.join().unwrap();
    }

    #[test]
    #[ignore="run with MYVID_COMPRESSED_CACHE_MIB=16 and one test thread"]
    fn warm_rewind_bounds_original_future_without_discarding_forward_bytes() {
        use std::{io::Read, net::TcpListener, time::{Duration, Instant}};
        // Test both an in-progress prefetch and one whose retained
        // frontier is already beyond the new rewind grant.
        for initial_mib in [9u64,18] {
            let listener=TcpListener::bind("127.0.0.1:0").unwrap();
            let url=format!("http://{}/movie",listener.local_addr().unwrap());
            let (release,wait)=std::sync::mpsc::channel();
            let mib=1024*1024u64;
            let total=24*mib;
            let initial=initial_mib*mib;
            let server=std::thread::spawn(move|| {
                let (mut stream,_)=listener.accept().unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                stream.set_write_timeout(Some(Duration::from_secs(3))).unwrap();
                let mut request=Vec::new();
                while !request.ends_with(b"\r\n\r\n") && request.len()<16384 {
                    let mut byte=[0];stream.read_exact(&mut byte).unwrap();request.push(byte[0]);
                }
                // No validator: these unread forward bytes cannot be safely
                // recovered from an unrelated representation/range later.
                write!(stream,"HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n").unwrap();
                let block=[b'x';65536];
                for _ in 0..initial/block.len() as u64 {stream.write_all(&block).unwrap();}
                if wait.recv_timeout(Duration::from_secs(5)).is_err(){return}
                for _ in 0..(total-initial)/block.len() as u64 {
                    if stream.write_all(&block).is_err(){break}
                }
            });
            let cache=progressive_ram(url).unwrap();
            assert_eq!(cache.endpoint.cache.read_ahead(),12*mib);
            let read=|lo:u64,hi:u64|{
                let response=local_request(&cache.url,&format!("Range: bytes={lo}-{}\r\n",hi-1));
                let body=response.split_once("\r\n\r\n").unwrap().1;
                assert_eq!(body.len() as u64,hi-lo);assert!(body.bytes().all(|b|b==b'x'));
            };
            read(0,8*mib);
            let until=Instant::now()+Duration::from_secs(4);
            while cache.endpoint.state.0.lock().unwrap().frontier < initial {
                assert!(Instant::now()<until,"initial single origin did not reach fixture frontier");
                std::thread::sleep(Duration::from_millis(5));
            }
            // RAM admission intentionally precedes frontier publication.
            // The first read can consume its final in-flight IO_BLOCK before
            // the writer publishes the matching frontier; its conservative
            // sequential demand is reconciled by the next cached read.
            // Establish the exact intended high-water mark deterministically
            // from the now-published cache before testing the warm rewind.
            read(8*mib-4096,8*mib);
            assert_eq!(cache.endpoint.state.0.lock().unwrap().demand,8*mib);
            assert_eq!(coherent_cache_stats(&cache).cursor,8*mib);
            // Finish an actual finite warm backwards read before releasing
            // the original origin, so the old 8MiB high-water mark is stale.
            read(4*mib-4096,4*mib);
            assert_eq!(cache.endpoint.state.0.lock().unwrap().demand,8*mib);
            assert_eq!(coherent_cache_stats(&cache).cursor,4*mib);
            release.send(()).unwrap();
            let until=Instant::now()+Duration::from_secs(4);
            while cache.endpoint.state.0.lock().unwrap().frontier < 16*mib-IO_BLOCK as u64 {
                assert!(Instant::now()<until,"original did not refill rewind future");
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(Duration::from_millis(200));
            assert!(cache.endpoint.state.0.lock().unwrap().frontier<=initial.max(16*mib),
                    "stale sequential high-water mark overfilled current reader's future");
            assert!(cache.endpoint.cache.contiguous_end(4*mib)>=initial.max(16*mib-IO_BLOCK as u64),
                    "the rewind grant discarded previously retained future bytes");
            let stats=coherent_cache_stats(&cache);
            assert!(!stats.range_verified);
            assert!(stats.source_allocated_bytes<=16*mib);
            // Existing forward bytes remain available; consumption resumes
            // through the original GET instead of discarding/restarting it.
            read(4*mib,12*mib);
            let until=Instant::now()+Duration::from_secs(4);
            while cache.endpoint.state.0.lock().unwrap().frontier < total-IO_BLOCK as u64 {
                assert!(Instant::now()<until,"original producer failed to resume");
                std::thread::sleep(Duration::from_millis(5));
            }
            drop(cache);server.join().unwrap();
        }
    }

    #[test]
    #[ignore="run with MYVID_COMPRESSED_CACHE_MIB=16 and one test thread"]
    fn paused_local_reader_keeps_exact_single_origin_and_parks_prefetch() {
        use std::{io::{Read,BufRead,BufReader},net::TcpListener,time::{Duration,Instant},os::fd::AsRawFd};
        unsafe extern "C" {fn setsockopt(fd:i32,level:i32,name:i32,value:*const c_void,len:u32)->i32;}
        let mib=1024*1024u64;let total=24*mib;
        for (known,cancel) in [(true,false),(false,false),(true,true)] {
            let listener=TcpListener::bind("127.0.0.1:0").unwrap();
            let url=format!("http://{}/movie",listener.local_addr().unwrap());
            let origin=std::thread::spawn(move||{
                let (mut stream,_)=listener.accept().unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                stream.set_write_timeout(Some(Duration::from_secs(8))).unwrap();
                let mut request=Vec::new();
                while !request.ends_with(b"\r\n\r\n")&&request.len()<16384{
                    let mut b=[0];stream.read_exact(&mut b).unwrap();request.push(b[0]);
                }
                assert!(request.starts_with(b"GET /movie "));assert!(!request.windows(6).any(|v|v.eq_ignore_ascii_case(b"Range:")));
                write!(stream,"HTTP/1.1 200 OK\r\nConnection: close\r\n").unwrap();
                if known{write!(stream,"Content-Length: {total}\r\n").unwrap();}
                stream.write_all(b"\r\n").unwrap();
                // Distinct bytes across packet boundaries catch truncated,
                // duplicated or skipped prefixes, not just a length match.
                let mut block=[0u8;65536];
                for part in 0..total/block.len() as u64{
                    let base=part*block.len() as u64;
                    for (i,b) in block.iter_mut().enumerate(){*b=((base+i as u64)%251) as u8;}
                    if stream.write_all(&block).is_err(){
                        assert!(cancel,"origin failed before full response");return
                    }
                }
            });
            let cache=progressive_ram(url).unwrap();
            assert_eq!(cache.endpoint.cache.read_ahead(),12*mib);
            let (host,path)=cache.url.strip_prefix("http://").unwrap().split_once('/').unwrap();
            let mut client=TcpStream::connect(host).unwrap();
            client.set_read_timeout(Some(Duration::from_secs(6))).unwrap();
            // Small private receive window deterministically fills the
            // sender's bounded TCP buffer while the demux consumer pauses.
            let small=32768i32;
            assert_eq!(unsafe{setsockopt(client.as_raw_fd(),1,8,(&small as *const i32).cast(),4)},0);
            write!(client,"GET /{path} HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
            let mut reader=BufReader::new(client);
            let mut header=String::new();
            loop{let n=reader.read_line(&mut header).unwrap();assert!(n>0,"EOF in HTTP header");if header.ends_with("\r\n\r\n"){break;}}
            assert!(header.starts_with("HTTP/1.1 200"));
            assert_eq!(header.contains("Transfer-Encoding: chunked"),!known);
            // Wait for actual cache backpressure, and then require a quiet
            // cursor before sampling the waiting origin. This is not a
            // sleep-only test: the writer positively entered its wait.
            let until=Instant::now()+Duration::from_secs(12);
            let initial_timeouts=LOCAL_WRITE_TIMEOUTS.load(Ordering::Relaxed);
            let (frontier,wakes)=loop{
                let sample={let s=cache.endpoint.state.0.lock().unwrap();(s.writer_waiting,s.frontier,s.backpressure_wakes)};
                if sample.0&&LOCAL_WRITE_TIMEOUTS.load(Ordering::Relaxed)>initial_timeouts{
                    // The TCP peer may still acknowledge a small queued tail
                    // after an initial cache park. Require a real blocked
                    // write and a whole socket-timeout interval of stability.
                    std::thread::sleep(Duration::from_millis(1100));
                    let s=cache.endpoint.state.0.lock().unwrap();
                    if s.writer_waiting&&s.frontier==sample.1&&s.backpressure_wakes==sample.2{break (s.frontier,s.backpressure_wakes);}
                }
                assert!(Instant::now()<until,"origin never parked under paused local reader");
                std::thread::sleep(Duration::from_millis(5));
            };
            std::thread::sleep(Duration::from_millis(1500));
            {
                let s=cache.endpoint.state.0.lock().unwrap();
                assert!(s.writer_waiting,"paused prefetch unexpectedly resumed");
                assert_eq!(s.frontier,frontier);
                assert_eq!(s.backpressure_wakes,wakes,"parked origin woke without demand");
            }
            if cancel {
                // Keep the old response alive but unread: cancellation must
                // wake both the parked origin and the blocked local writer.
                let endpoint=cache.endpoint.clone();
                let started=Instant::now();drop(cache);
                let s=endpoint.state.0.lock().unwrap();
                let (s,_)=endpoint.state.1.wait_timeout_while(s,Duration::from_secs(3),|s|!s.done).unwrap();
                assert!(s.done&&!s.writer_waiting,"cancelled origin remained parked");
                drop(s);
                let mut buf=[0u8;IO_BLOCK];let mut delivered=0u64;
                loop{let n=reader.read(&mut buf).unwrap();if n==0{break}delivered+=n as u64;}
                assert!(delivered<total,"cancelled local reader kept sending full origin");
                assert!(started.elapsed()<Duration::from_secs(4),"cancel blocked: {:?}",started.elapsed());
                origin.join().unwrap();
                eprintln!("PAUSED_CACHE cancelled parked origin and socket in {:?}",started.elapsed());
                continue;
            }
            // The same response must survive >1s of full socket, including
            // complete unknown-length chunk framing and final terminator.
            let large=1024*1024i32;
            assert_eq!(unsafe{setsockopt(reader.get_ref().as_raw_fd(),1,8,(&large as *const i32).cast(),4)},0);
            let mut pos=0u64;let mut block=[0u8;IO_BLOCK];let mut line=String::new();
            loop{
                let n=if known{reader.read(&mut block).unwrap()}else{
                    line.clear();assert!(reader.read_line(&mut line).unwrap()>0,"missing chunk terminator");
                    let n=usize::from_str_radix(line.trim_end_matches("\r\n"),16).unwrap();
                    if n==0{line.clear();reader.read_line(&mut line).unwrap();assert_eq!(line,"\r\n");break;}
                    assert!(n<=block.len());reader.read_exact(&mut block[..n]).unwrap();
                    let mut crlf=[0;2];reader.read_exact(&mut crlf).unwrap();assert_eq!(&crlf,b"\r\n");n
                };
                if n==0{break;}
                for (i,&b) in block[..n].iter().enumerate(){assert_eq!(b,((pos+i as u64)%251) as u8,"body byte {}",pos+i as u64);}
                pos+=n as u64;
            }
            assert_eq!(pos,total,"paused response ended prematurely");
            assert_eq!(reader.read(&mut block).unwrap(),0);
            eprintln!("PAUSED_CACHE known={known} bytes={pos} stable_frontier={frontier} origin_backpressure_wakes_during_pause=0");
            drop(cache);origin.join().unwrap();
        }
    }

    #[test]
    #[ignore="single process-wide selected route; run alone with 16MiB pool"]
    fn parked_frontier_reader_retires_and_reselection_reuses_exact_origin() {
        use std::{io::{BufRead,BufReader,Read},net::TcpListener,time::{Duration,Instant}};
        // The single real origin deliberately stalls at the frontier while
        // the old decoder waits for a byte. No protected media or network
        // route other than this private loopback listener.
        let listener=TcpListener::bind("127.0.0.1:0").unwrap();
        let url=format!("http://{}/parked",listener.local_addr().unwrap());
        let (release,wait)=std::sync::mpsc::channel();
        let server=std::thread::spawn(move||{
            let (mut upstream,_)=listener.accept().unwrap();
            upstream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut request=Vec::new();
            while !request.ends_with(b"\r\n\r\n")&&request.len()<16384{
                let mut byte=[0];upstream.read_exact(&mut byte).unwrap();request.push(byte[0]);
            }
            assert!(request.starts_with(b"GET /parked "));
            upstream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\nABCD").unwrap();
            wait.recv_timeout(Duration::from_secs(8)).unwrap();
            upstream.write_all(b"EFGH").unwrap();
            listener.set_nonblocking(true).unwrap();
            assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock),"no second origin GET");
        });
        let old=progressive_ram(url).unwrap();
        assert!(!select_playback_cache(Some(&old.url)));
        let (host,path)=old.url.strip_prefix("http://").unwrap().split_once('/').unwrap();
        let connect=||{
            let mut c=TcpStream::connect(host).unwrap();
            c.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            write!(c,"GET /{path} HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
            let mut c=BufReader::new(c);
            let mut header=String::new();
            while !header.ends_with("\r\n\r\n"){assert!(c.read_line(&mut header).unwrap()>0);}
            assert!(header.starts_with("HTTP/1.1 200"));
            c
        };
        let mut stale=connect();
        let mut prefix=[0;4];stale.read_exact(&mut prefix).unwrap();
        assert_eq!(&prefix,b"ABCD");
        let generation=old.endpoint.seek_generation.load(Ordering::Acquire);
        assert_eq!(old.endpoint.readers.load(Ordering::Acquire),1);
        assert!(!select_playback_cache(None)); // deferred/new local row
        let retired=old.endpoint.seek_generation.load(Ordering::Acquire);
        assert_eq!(retired,generation+1);
        assert_eq!(stale.read(&mut [0]).unwrap(),0,"parked stale reader must close without origin progress");
        let deadline=Instant::now()+Duration::from_secs(1);
        while old.endpoint.readers.load(Ordering::Acquire)!=0{
            assert!(Instant::now()<deadline,"parked reader slot leaked");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(old.endpoint.cache.read(0,&mut prefix),4);
        assert_eq!(&prefix,b"ABCD");
        assert!(!old.endpoint.cache.reclaimed());
        assert!(local_request(&old.url,"").starts_with("HTTP/1.1 409"));
        assert_eq!(old.endpoint.seek_generation.load(Ordering::Acquire),retired,"late parked GET must not change reader generation");
        assert!(!select_playback_cache(Some(&old.url)));
        let mut resumed=connect();
        resumed.read_exact(&mut prefix).unwrap();assert_eq!(&prefix,b"ABCD");
        release.send(()).unwrap();
        let mut tail=Vec::new();resumed.read_to_end(&mut tail).unwrap();
        assert_eq!(tail,b"EFGH");
        assert_eq!(old.endpoint.seek_generation.load(Ordering::Acquire),retired+1);
        assert!(!old.endpoint.cache.reclaimed());
        server.join().unwrap();
        drop(old);
        select_playback_cache(None);
    }

    #[test]
    #[ignore="single process-wide selected route; run alone with 16MiB pool"]
    fn verified_range_refusal_prevents_silent_reselection_after_reclaim() {
        verified_route_refusal_prevents_silent_reselection_after_reclaim(false, false);
    }

    #[test]
    #[ignore="single process-wide selected route; run alone with 16MiB pool"]
    fn verified_identity_refusal_prevents_silent_reselection_after_reclaim() {
        verified_route_refusal_prevents_silent_reselection_after_reclaim(true, false);
    }

    #[test]
    #[ignore="single process-wide selected route; run alone with 16MiB pool"]
    fn verified_identity_refusal_while_selected_reclaims_on_next_park() {
        verified_route_refusal_prevents_silent_reselection_after_reclaim(true, true);
    }

    fn verified_route_refusal_prevents_silent_reselection_after_reclaim(
        changed_identity: bool, refusal_while_active: bool,
    ) {
        use std::{net::TcpListener, time::{Duration, Instant}};
        const PAGE: usize = 65536;
        const MIB: u64 = 1024 * 1024;
        const TAIL: u64 = 32 * MIB;
        const TOTAL: u64 = TAIL + 4096;
        // Both cases earn recoverability through a real, matching 206.
        // Case one sees a matching full 200 reject later arbitrary Range
        // before parking. Case two loses bytes while parked, then its
        // original producer receives a mismatched validator on resume,
        // either during another park or while reselected but not yet read.
        {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let url = format!("http://{}/retained", listener.local_addr().unwrap());
            let (release, wait) = std::sync::mpsc::channel();
            let server = std::thread::spawn(move || {
                let (mut original, req) = reconnect_fixture_request(&listener);
                assert!(req.starts_with("get /retained "));
                assert!(!req.contains("\r\nrange:"));
                write!(original, "HTTP/1.1 200 OK\r\nContent-Length: {TOTAL}\r\nETag: \"fixed\"\r\nConnection: close\r\n\r\n").unwrap();
                original.write_all(&[b'a'; PAGE]).unwrap();
                let (mut tail, req) = reconnect_fixture_request(&listener);
                assert!(req.contains(&format!("\r\nrange: bytes={TAIL}-{}\r\n", TOTAL-1)));
                assert!(req.contains("\r\nif-range: \"fixed\"\r\n"));
                write!(tail, "HTTP/1.1 206 Partial Content\r\nContent-Length: 4096\r\nContent-Range: bytes {TAIL}-{}/{TOTAL}\r\nETag: \"fixed\"\r\nConnection: close\r\n\r\n", TOTAL-1).unwrap();
                tail.write_all(&[b'z'; 4096]).unwrap();
                drop(tail);
                if changed_identity {
                    wait.recv_timeout(Duration::from_secs(8)).unwrap();
                    drop(original); // forces the exact committed-frontier retry
                    let (mut retry, req) = reconnect_fixture_request(&listener);
                    assert!(req.contains(&format!("\r\nrange: bytes={PAGE}-\r\n")));
                    assert!(req.contains("\r\nif-range: \"fixed\"\r\n"));
                    write!(retry, "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {PAGE}-{}/{TOTAL}\r\nETag: \"changed\"\r\nConnection: close\r\n\r\n", TOTAL-PAGE as u64, TOTAL-1).unwrap();
                } else {
                    let (mut refuse, req) = reconnect_fixture_request(&listener);
                    assert!(req.contains(&format!("\r\nrange: bytes={}-", 16*MIB)));
                    assert!(req.contains("\r\nif-range: \"fixed\"\r\n"));
                    write!(refuse, "HTTP/1.1 200 OK\r\nContent-Length: {TOTAL}\r\nETag: \"fixed\"\r\nConnection: close\r\n\r\n").unwrap();
                    drop(refuse);
                    wait.recv_timeout(Duration::from_secs(8)).unwrap();
                }
            });
            let old = progressive_ram(url.clone()).unwrap();
            assert_eq!(old.endpoint.cache.read_ahead(), 12*MIB);
            assert!(!select_playback_cache(Some(&old.url)));
            let prefix=local_request(&old.url, &format!("Range: bytes=0-{}\r\n",PAGE-1));
            assert_eq!(prefix.split_once("\r\n\r\n").unwrap().1.as_bytes(), &[b'a'; PAGE]);
            let tail=local_request(&old.url,&format!("Range: bytes={TAIL}-{}\r\n",TOTAL-1));
            assert_eq!(tail.split_once("\r\n\r\n").unwrap().1.as_bytes(), &[b'z';4096]);
            assert!(coherent_cache_stats(&old).range_verified);
            assert!(!old.endpoint.cache.reclaimed());
            let reader = if !changed_identity {
                let local_url = old.url.clone();
                // The old sequential producer deliberately has not advanced
                // through this missing region. Its local reader will retire
                // when the next route is selected, not fabricate the bytes.
                let reader=std::thread::spawn(move||
                    local_request(&local_url,&format!("Range: bytes={}-{}\r\n",16*MIB,16*MIB+4095)));
                let deadline=Instant::now()+Duration::from_secs(2);
                while !old.endpoint.range_unsupported.load(Ordering::Acquire) {
                    assert!(Instant::now()<deadline,"matching full response not rejected");
                    std::thread::sleep(Duration::from_millis(5));
                }
                assert!(old.endpoint.cache.has_byte(0));
                assert!(old.endpoint.cache.has_byte(TAIL));
                assert!(!old.endpoint.cache.reclaimed(),"refusal alone preserves retained bytes");
                Some(reader)
            } else {None};
            let other=progressive_ram(url).unwrap();
            assert!(!select_playback_cache(Some(&other.url)));
            if let Some(reader)=reader {let _=reader.join().unwrap();}
            let page=[b'b';PAGE];
            for i in 0..16*MIB/PAGE as u64 {
                assert!(other.endpoint.cache.write_sequential(i*PAGE as u64,&page,&other.endpoint.stop));
            }
            assert!(!old.endpoint.cache.has_byte(0),"real pressure must evict old header");
            assert!(!old.endpoint.cache.has_byte(TAIL),"real pressure must evict old tail");
            if changed_identity {
                assert!(!old.endpoint.cache.reclaimed(),"still verified before refused resume");
                // A selection with no reader (e.g. rapid queue navigation)
                // does not restore any of the previously evicted bytes.
                assert!(!select_playback_cache(Some(&old.url)));
                assert!(!old.endpoint.cache.has_byte(0));
                assert!(!old.endpoint.cache.has_byte(TAIL));
                if !refusal_while_active {
                    assert!(!select_playback_cache(Some(&other.url)));
                }
                release.send(()).unwrap();
                let deadline=Instant::now()+Duration::from_secs(3);
                loop {
                    let state=old.endpoint.state.0.lock().unwrap();
                    if state.done {
                        assert!(state.failed&&state.identity_refused);
                        break;
                    }
                    drop(state);
                    assert!(Instant::now()<deadline,"identity refusal not observed");
                    std::thread::sleep(Duration::from_millis(5));
                }
                if refusal_while_active {
                    assert!(!old.endpoint.cache.reclaimed(),"do not retire the active reader");
                    // Its next park, not an arbitrary active-reader cut,
                    // publishes the retained historical loss.
                    assert!(!select_playback_cache(Some(&other.url)));
                }
            } else {
                release.send(()).unwrap();
            }
            server.join().unwrap();
            assert!(old.endpoint.cache.reclaimed(),"missing bytes can no longer be recovered");
            assert!(!coherent_cache_stats(&old).range_verified);
            let deadline=Instant::now()+Duration::from_secs(1);
            loop {
                if let Some(health)=old.transfer_health() {
                    assert_eq!(health,"restart-required");
                    break;
                }
                assert!(Instant::now()<deadline,"health sample remained contended");
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(select_playback_cache(Some(&old.url)),"must not silently reopen reclaimed stream");
            drop(old);
            drop(other);
            select_playback_cache(None);
        }
    }

    #[test]
    #[ignore="single process-wide selected route; run alone with 16MiB pool"]
    fn pre_park_header_request_cannot_override_reselected_decoder() {
        use std::{io::{BufRead,BufReader,Read},net::TcpListener,time::Duration};
        let listener=TcpListener::bind("127.0.0.1:0").unwrap();
        let url=format!("http://{}/epoch",listener.local_addr().unwrap());
        let (first,first_wait)=std::sync::mpsc::channel();
        let (tail,tail_wait)=std::sync::mpsc::channel();
        let server=std::thread::spawn(move||{
            let (mut origin,_)=listener.accept().unwrap();
            origin.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut request=Vec::new();
            while !request.ends_with(b"\r\n\r\n")&&request.len()<16384{
                let mut byte=[0];origin.read_exact(&mut byte).unwrap();request.push(byte[0]);
            }
            assert!(request.starts_with(b"GET /epoch "));
            // Unknown-length source: the decoder's first request waits
            // before data/length arrives and subsequently holds a snapshot.
            origin.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n").unwrap();
            first_wait.recv_timeout(Duration::from_secs(6)).unwrap();
            origin.write_all(b"4\r\nABCD\r\n").unwrap();
            tail_wait.recv_timeout(Duration::from_secs(8)).unwrap();
            origin.write_all(b"4\r\nEFGH\r\n0\r\n\r\n").unwrap();
            listener.set_nonblocking(true).unwrap();
            assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock),"one origin GET only");
        });
        let cache=progressive_ram(url).unwrap();
        assert!(!select_playback_cache(Some(&cache.url)));
        let (ready,header_snapshot)=std::sync::mpsc::channel();
        let (go,resume_old)=std::sync::mpsc::channel();
        *READER_ADMISSION_GATE.lock().unwrap()=Some((cache.endpoint.cache.id(),ready,resume_old));
        let old_url=cache.url.clone();
        let old=std::thread::spawn(move||local_request(&old_url,""));
        first.send(()).unwrap();
        header_snapshot.recv_timeout(Duration::from_secs(4)).unwrap();
        assert_eq!(cache.endpoint.state.0.lock().unwrap().selection_epoch,0);
        assert_eq!(cache.endpoint.seek_generation.load(Ordering::Acquire),0);
        assert!(!select_playback_cache(None));
        assert!(!select_playback_cache(Some(&cache.url)));
        assert_eq!(cache.endpoint.state.0.lock().unwrap().selection_epoch,1);

        // Admit the current decoder while the pre-park request is still
        // stopped after its header snapshot. It must retain its generation.
        let (host,path)=cache.url.strip_prefix("http://").unwrap().split_once('/').unwrap();
        let mut fresh=TcpStream::connect(host).unwrap();
        fresh.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        write!(fresh,"GET /{path} HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
        let mut fresh=BufReader::new(fresh);
        let mut header=String::new();
        while !header.ends_with("\r\n\r\n"){assert!(fresh.read_line(&mut header).unwrap()>0);}
        assert!(header.starts_with("HTTP/1.1 200")&&header.contains("Transfer-Encoding: chunked"));
        let mut block=[0;9];fresh.read_exact(&mut block).unwrap();assert_eq!(&block,b"4\r\nABCD\r\n");
        let generation=cache.endpoint.seek_generation.load(Ordering::Acquire);
        go.send(()).unwrap();
        assert!(old.join().unwrap().starts_with("HTTP/1.1 409"));
        assert_eq!(cache.endpoint.seek_generation.load(Ordering::Acquire),generation);
        assert!(!cache.endpoint.cold_refused.load(Ordering::Acquire));
        assert!(!cache.endpoint.cache.reclaimed());
        tail.send(()).unwrap();
        let mut body=Vec::new();fresh.read_to_end(&mut body).unwrap();
        assert_eq!(body,b"4\r\nEFGH\r\n0\r\n\r\n");
        server.join().unwrap();
        drop(cache);
        select_playback_cache(None);
    }

    #[test]
    #[ignore="single process-wide selected route; run alone with 16MiB pool"]
    fn advancing_frontier_rechecks_cold_range_at_reader_admission() {
        use std::{io::{BufRead,BufReader,Read},net::TcpListener,sync::mpsc,time::Duration};
        const TARGET:u64=4+DIRECT_GAP+1;
        const TOTAL:u64=TARGET+1;
        let deadline=Duration::from_secs(4);
        for advance in [false,true] {
            let listener=TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let url=format!("http://{}/frontier",listener.local_addr().unwrap());
            let (step,step_wait)=mpsc::channel();
            let (finish,finish_wait)=mpsc::channel();
            let origin=std::thread::spawn(move||{
                let (mut stream,request)=reconnect_fixture_request(&listener);
                assert!(request.starts_with("get /frontier "));
                assert!(!request.contains("\r\nrange:"));
                stream.set_write_timeout(Some(deadline)).unwrap();
                // Known finite length, deliberately no representation validator.
                write!(stream,"HTTP/1.1 200 OK\r\nContent-Length: {TOTAL}\r\nConnection: close\r\n\r\nHEAD").unwrap();
                let mut remaining=TOTAL-4;
                if advance {
                    step_wait.recv_timeout(deadline).unwrap();
                    stream.write_all(b"A").unwrap();
                    remaining-=1;
                }
                // Wait until the local range has sent its decision, so the
                // requested target is not cached at either admission check.
                finish_wait.recv_timeout(deadline).unwrap();
                let fill=[b'x';IO_BLOCK];
                while remaining>1 {
                    let len=(remaining-1).min(fill.len() as u64) as usize;
                    stream.write_all(&fill[..len]).unwrap();
                    remaining-=len as u64;
                }
                stream.write_all(b"Z").unwrap();
                assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock),"one origin GET only");
            });
            let cache=progressive_ram(url).unwrap();
            assert!(!select_playback_cache(Some(&cache.url)));
            let (host,path)=cache.url.strip_prefix("http://").unwrap().split_once('/').unwrap();
            let read_header=|reader:&mut BufReader<TcpStream>| {
                let mut header=String::new();
                while !header.ends_with("\r\n\r\n"){
                    assert!(reader.read_line(&mut header).unwrap()>0);
                }
                header
            };
            let mut primary=TcpStream::connect(host).unwrap();
            primary.set_read_timeout(Some(deadline)).unwrap();
            write!(primary,"GET /{path} HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
            let mut primary=BufReader::new(primary);
            assert!(read_header(&mut primary).starts_with("HTTP/1.1 200"));
            let mut prefix=[0;4];
            primary.read_exact(&mut prefix).unwrap();
            assert_eq!(&prefix,b"HEAD");
            let generation=cache.endpoint.seek_generation.load(Ordering::Acquire);
            assert_ne!(generation,0);
            {
                let s=cache.endpoint.state.0.lock().unwrap();
                assert_eq!((s.frontier,s.selection_epoch),(4,0));
                assert!(!s.header_prefetch&&!s.failed);
                assert!(cache.endpoint.seek_entity.get().is_none());
                assert!(!cache.endpoint.cache.has_byte(TARGET));
                assert!(cache.endpoint.unavailable_unverified_cut(TARGET,s.frontier,s.identity_refused));
            }

            let (ready,snapshot)=mpsc::channel();
            let (go,resume)=mpsc::channel();
            {
                let mut gate=READER_ADMISSION_GATE.lock().unwrap();
                assert!(gate.is_none());
                *gate=Some((cache.endpoint.cache.id(),ready,resume));
            }
            let mut range=TcpStream::connect(host).unwrap();
            range.set_read_timeout(Some(deadline)).unwrap();
            write!(range,"GET /{path} HTTP/1.1\r\nHost: {host}\r\nRange: bytes={TARGET}-{TARGET}\r\n\r\n").unwrap();
            let mut range=BufReader::new(range);
            snapshot.recv_timeout(deadline).unwrap();
            assert_eq!(cache.endpoint.state.0.lock().unwrap().frontier,4);
            if advance {
                step.send(()).unwrap();
            }
            let expected_frontier=if advance {5}else{4};
            {
                let state=cache.endpoint.state.0.lock().unwrap();
                let (state,timeout)=cache.endpoint.state.1.wait_timeout_while(state,deadline,|s|s.frontier<expected_frontier).unwrap();
                assert!(!timeout.timed_out());
                assert_eq!((state.frontier,state.selection_epoch),(expected_frontier,0));
                assert!(!state.failed&&!state.identity_refused);
                assert!(!cache.endpoint.cache.has_byte(TARGET));
                if advance {
                    let mut byte=[0];
                    assert_eq!(cache.endpoint.cache.read(4,&mut byte),1);
                    assert_eq!(&byte,b"A");
                }
                assert_eq!(cache.endpoint.unavailable_unverified_cut(TARGET,state.frontier,state.identity_refused),!advance);
            }
            assert_eq!(cache.endpoint.seek_generation.load(Ordering::Acquire),generation);
            go.send(()).unwrap();
            let header=read_header(&mut range);
            let admitted_generation=cache.endpoint.seek_generation.load(Ordering::Acquire);
            let cold=take_cold_range_refusal(&cache.url);
            // Only after the decision release all remaining origin bytes.
            finish.send(()).unwrap();
            let mut body=Vec::new();
            range.read_to_end(&mut body).unwrap();
            let mut primary_tail=Vec::new();
            primary.read_to_end(&mut primary_tail).unwrap();
            origin.join().unwrap();
            drop(cache);
            select_playback_cache(None);

            if advance {
                assert!(header.starts_with("HTTP/1.1 206"),"advancing frontier rejected near range: {header:?}");
                assert!(header.contains(&format!("Content-Range: bytes {TARGET}-{TARGET}/{TOTAL}\r\n")));
                assert_eq!(&body,b"Z");
                assert_eq!(admitted_generation,generation.wrapping_add(1));
                assert!(!cold);
            }else{
                assert!(header.starts_with("HTTP/1.1 409"),"unchanged cold range admitted: {header:?}");
                assert!(body.is_empty());
                assert_eq!(admitted_generation,generation);
                assert!(cold);
                assert_eq!(primary_tail.len() as u64,TOTAL-4);
                assert_eq!(primary_tail.last(),Some(&b'Z'));
                assert!(primary_tail[..primary_tail.len()-1].iter().all(|&byte|byte==b'x'));
            }
        }
    }

    #[test]
    fn dropping_cache_wakes_waiting_reader() {
        use std::{
            io::Read,
            net::{TcpListener, TcpStream},
            time::Duration,
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = listener.local_addr().unwrap();
        let (release, server_wait) = std::sync::mpsc::channel();
        let (wrote_header, header_ready) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut upstream, _) = listener.accept().unwrap();
            upstream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n")
                .unwrap();
            wrote_header.send(()).unwrap();
            let _ = server_wait.recv_timeout(Duration::from_secs(5));
        });
        let path = tmp_path("cancelled");
        let cache = progressive(format!("http://{origin}/sample"), path.clone()).unwrap();
        assert!(header_ready
            .recv_timeout(Duration::from_millis(60))
            .is_err());
        let (host, route) = cache
            .url
            .strip_prefix("http://")
            .unwrap()
            .split_once('/')
            .unwrap();
        let mut downstream = TcpStream::connect(host).unwrap();
        downstream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        write!(
            downstream,
            "GET /{route} HTTP/1.1\r\nHost: {host}\r\nRange: bytes=99-99\r\n\r\n"
        )
        .unwrap();
        let mut header = Vec::new();
        let mut byte = [0];
        while !header.ends_with(b"\r\n\r\n") {
            downstream.read_exact(&mut byte).unwrap();
            header.push(byte[0]);
        }
        assert!(header.starts_with(b"HTTP/1.1 206"));
        drop(cache);
        assert_eq!(downstream.read(&mut byte).unwrap(), 0);
        release.send(()).unwrap();
        server.join().unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn truncated_source_is_terminal_not_adopted() {
        let (source, server) =
            loopback(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n123");
        let path = tmp_path("truncated");
        let cache = progressive(source, path.clone()).unwrap();
        let _ = local_request(&cache.url, "");
        server.join().unwrap();
        let state = cache.endpoint.state.0.lock().unwrap();
        let (state, _) = cache
            .endpoint
            .state
            .1
            .wait_timeout_while(state, std::time::Duration::from_secs(3), |s| !s.done)
            .unwrap();
        assert_eq!(
            (
                state.frontier,
                state.length,
                state.done,
                state.failed,
                state.admitted
            ),
            (3, Some(10), true, true, true)
        );
        drop(state);
        assert!(local_request(&cache.url, "").starts_with("HTTP/1.1 502"));
        drop(cache);
        assert!(!path.exists());
    }
}

// Direct libcurl transport. No process startup or shell argument handling.
#[link(name = "curl")]
extern "C" {
    fn curl_global_init(flags: std::ffi::c_long) -> i32;
    fn curl_url() -> *mut c_void;
    fn curl_url_set(handle: *mut c_void, part: i32, value: *const c_char, flags: u32) -> i32;
    fn curl_url_get(handle: *mut c_void, part: i32, value: *mut *mut c_char, flags: u32) -> i32;
    fn curl_url_cleanup(handle: *mut c_void);
    fn curl_free(value: *mut c_void);
    fn curl_easy_init() -> *mut c_void;
    fn curl_easy_setopt(h: *mut c_void, option: i32, ...) -> i32;
    fn curl_easy_perform(h: *mut c_void) -> i32;
    fn curl_multi_init() -> *mut c_void;
    fn curl_multi_add_handle(multi: *mut c_void, easy: *mut c_void) -> i32;
    fn curl_multi_remove_handle(multi: *mut c_void, easy: *mut c_void) -> i32;
    fn curl_multi_get_handles(multi: *mut c_void) -> *mut *mut c_void;
    fn curl_multi_cleanup(multi: *mut c_void) -> i32;
    fn curl_multi_info_read(multi: *mut c_void, queued: *mut i32) -> *mut CurlMessage;
    fn curl_multi_perform(multi: *mut c_void, running: *mut i32) -> i32;
    fn curl_multi_poll(
        multi: *mut c_void,
        extra: *mut c_void,
        extra_count: std::ffi::c_uint,
        timeout_ms: i32,
        events: *mut i32,
    ) -> i32;
    fn curl_easy_getinfo(h: *mut c_void, info: i32, ...) -> i32;
    fn curl_easy_cleanup(h: *mut c_void);
    fn curl_slist_append(list: *mut c_void, value: *const c_char) -> *mut c_void;
    fn curl_slist_free_all(list: *mut c_void);
}
fn curl_ready() -> bool {
    static INIT: std::sync::OnceLock<i32> = std::sync::OnceLock::new();
    *INIT.get_or_init(|| unsafe { curl_global_init(3) }) == 0
}
/// Structural validation through the very same linked HTTP transport's URL
/// parser. No transfer, lookup or normalized URL is returned to the caller.
pub(crate) fn valid_http_source(url: &std::ffi::CStr) -> bool {
    if !curl_ready() { return false; }
    // CURLUPART_URL=0, CURLUPART_HOST=5 (curl/urlapi.h).
    const URL: i32 = 0;
    const HOST: i32 = 5;
    unsafe {
        let parser = curl_url();
        if parser.is_null() { return false; }
        let mut host = std::ptr::null_mut();
        let valid = curl_url_set(parser, URL, url.as_ptr(), 0) == 0
            && curl_url_get(parser, HOST, &mut host, 0) == 0
            && !host.is_null() && *host != 0;
        if !host.is_null() { curl_free(host.cast()); }
        curl_url_cleanup(parser);
        valid
    }
}
// Use libcurl's own HTTP URL parser with CURLU_DISALLOW_USER. A genuine
// final HTTP(S) URL, without userinfo, is safe to use as a resolution base.
pub(crate) fn stateless_hls_url(url: &CStr) -> bool {
    if !curl_ready() { return false; }
    let raw = url.to_bytes();
    if !(raw.get(..7).is_some_and(|v|v.eq_ignore_ascii_case(b"http://"))
        || raw.get(..8).is_some_and(|v|v.eq_ignore_ascii_case(b"https://")))
        || raw.iter().any(|&b| b <= b' ' || b == b'\\' || b == 127) { return false; }
    unsafe {
        let parser = curl_url();
        if parser.is_null() { return false; }
        let mut host = std::ptr::null_mut();
        let valid = curl_url_set(parser, 0, url.as_ptr(), 1 << 5) == 0
            && curl_url_get(parser, 5, &mut host, 0) == 0
            && !host.is_null() && *host != 0;
        if !host.is_null() { curl_free(host.cast()); }
        curl_url_cleanup(parser);
        valid
    }
}
fn redirect_may_use_auth(value: &str) -> bool {
    let absolute = if let Some(rest) = value.strip_prefix("//") {
        format!("http://{rest}")
    } else if value.get(..7).is_some_and(|v|v.eq_ignore_ascii_case("http://"))
        || value.get(..8).is_some_and(|v|v.eq_ignore_ascii_case("https://")) {
        value.to_owned()
    } else { return false; };
    CString::new(absolute).ok().is_none_or(|url| !stateless_hls_url(&url))
}
// curl/multi.h: CURLMSG_DONE is 1. The result shares storage with a
// pointer, so the C union (including its alignment) must be represented.
#[repr(C)]
union CurlMessageData { whatever: *mut c_void, result: i32 }
#[repr(C)]
struct CurlMessage { kind: i32, easy: *mut c_void, data: CurlMessageData }

struct CurlHeaders(*mut c_void);
impl Drop for CurlHeaders {
    fn drop(&mut self) {
        unsafe { curl_slist_free_all(self.0) }
    }
}

struct Curl(*mut c_void);
impl Drop for Curl {
    fn drop(&mut self) {
        unsafe {
            curl_easy_cleanup(self.0);
        }
    }
}
// A single sparse range worker owns the connection pool and easy cookie
// jar. Successful capped responses can reuse both without sharing sessions
// across workers. Callback storage remains owned by the caller.
struct CurlMulti(*mut c_void);
impl CurlMulti {
    // The installed libcurl returns an owned, null-terminated snapshot,
    // even for an empty multi. This worker never adds any other easy;
    // require a positively empty list, not just absence of our pointer.
    fn proven_empty(&self)->bool{
        unsafe {
            let list=curl_multi_get_handles(self.0);
            if list.is_null(){return false;}
            let empty=(*list).is_null();
            curl_free(list.cast());
            empty
        }
    }
}
impl Drop for CurlMulti {
    fn drop(&mut self) { unsafe { curl_multi_cleanup(self.0); } }
}
struct RangeCurl {
    easy: Option<Curl>,
    multi: Option<CurlMulti>,
    attached: bool,
    poisoned: bool,
}
impl RangeCurl {
    fn new(url:&str)->Result<Self,String>{
        let easy=Curl::new_media(url)?;
        let multi=unsafe{curl_multi_init()};
        if multi.is_null(){return Err("curl multi allocation failed".into());}
        Ok(Self{easy:Some(easy),multi:Some(CurlMulti(multi)),attached:false,poisoned:false})
    }
    fn attach(&mut self)->Option<RangeAttachment<'_>>{
        if self.attached||self.poisoned{return None;}
        let easy=self.easy.as_ref()?.0;let multi=self.multi.as_ref()?.0;
        if unsafe{curl_multi_add_handle(multi,easy)}!=0{return None;}
        self.attached=true;
        Some(RangeAttachment{session:self,finished:false})
    }
    fn detach(&mut self)->bool{
        if !self.attached{return true;}
        let result=unsafe{curl_multi_remove_handle(self.multi.as_ref().unwrap().0,self.easy.as_ref().unwrap().0)};
        if result==0{self.attached=false;true}
        else{self.poisoned=true;false}
    }
}
struct RangeAttachment<'a>{session:&'a mut RangeCurl,finished:bool}
impl RangeAttachment<'_>{
    fn handle(&self)->*mut c_void{self.session.multi.as_ref().unwrap().0}
    fn finish(mut self)->bool{
        let ok=self.session.detach();
        self.finished=true;
        ok
    }
}
impl Drop for RangeAttachment<'_>{
    fn drop(&mut self){
        if !self.finished{let _=self.session.detach();}
    }
}
impl Drop for RangeCurl{
    fn drop(&mut self){
        // The worker never retries a failed detach. Valid handles removed
        // outside callbacks normally succeed; if libcurl reports an
        // unexpected error, retry removal during teardown while callback
        // and header storage is still live, never drive this stack again.
        if self.attached&&!self.detach(){
            if self.multi.as_ref().is_some_and(CurlMulti::proven_empty){
                // A removal error is not itself proof of attachment.
                // Only the documented empty snapshot permits cleanup.
                self.attached=false;
            }else{
                // The invariant is irrecoverable: never drive or clean an
                // ambiguously attached native pair. libcurl multi transfers
                // invoke output callbacks only while driven by their owner;
                // this stack is never exposed to another caller/thread.
                // Abandon it rather than freeing one handle out of order.
                static REPORTED:AtomicBool=AtomicBool::new(false);
                if !REPORTED.swap(true,Ordering::Relaxed){
                    eprintln!("MyVid: libcurl range attachment could not be retired; abandoning poisoned handles");
                }
                std::mem::forget(self.easy.take());
                std::mem::forget(self.multi.take());
                return;
            }
        }
        drop(self.easy.take());
        drop(self.multi.take());
    }
}
impl Curl {
    fn new(url: &str) -> Result<Self, String> {
        if !curl_ready() {
            return Err("curl initialization failed".into());
        }
        let h = Self(unsafe { curl_easy_init() });
        if h.0.is_null() {
            return Err("curl allocation failed".into());
        }
        let url = CString::new(url).map_err(|e| e.to_string())?;
        unsafe {
            // Initial and redirected targets are HTTP(S); a remote response
            // must never select a local-file or another transport scheme.
            let protocols = c"http,https";
            if curl_easy_setopt(h.0, 10002, url.as_ptr()) != 0
                || curl_easy_setopt(h.0, 10318, protocols.as_ptr()) != 0
                || curl_easy_setopt(h.0, 10319, protocols.as_ptr()) != 0
            {
                return Err("curl rejected HTTP transport options".into());
            }
        }
        h.long(265, 1); // Do not interpret proxy CONNECT headers as the GET entity.
        h.long(52, 1);
        h.long(45, 1);
        h.long(78, 10);
        h.long(99, 1);
        Ok(h)
    }
    // Media origins may establish a session while redirecting to a file.
    // An empty CURLOPT_COOKIEFILE enables libcurl's in-memory cookie engine
    // without reading or writing a cookie file. Each easy handle retains
    // only its own cookies, including libcurl's normal domain/path checks.
    // Separate range requests do not inherit the original handle's jar.
    fn new_media(url: &str) -> Result<Self, String> {
        let h = Self::new(url)?;
        // Playback backpressure can park an open transfer for minutes.
        // Let the kernel probe idle TCP peers without issuing extra HTTP
        // requests or waking the producer. Keep libcurl's default intervals.
        h.long(213, 1); // CURLOPT_TCP_KEEPALIVE
        if unsafe { curl_easy_setopt(h.0, 10031, c"".as_ptr()) } != 0 {
            return Err("curl rejected in-memory media cookie engine".into());
        }
        Ok(h)
    }
    fn long(&self, opt: i32, value: std::ffi::c_long) {
        unsafe {
            curl_easy_setopt(self.0, opt, value);
        }
    }
    fn perform(&self) -> i32 {
        unsafe { curl_easy_perform(self.0) }
    }
}
unsafe extern "C" fn header(data: *const u8, size: usize, n: usize, user: *mut c_void) -> usize {
    let len = size.saturating_mul(n);
    let out = &mut *user.cast::<Vec<u8>>();
    if out.len() + len > 65536 {
        return 0;
    }
    out.extend_from_slice(std::slice::from_raw_parts(data, len));
    len
}
unsafe extern "C" fn write_file(
    data: *const u8,
    size: usize,
    n: usize,
    user: *mut c_void,
) -> usize {
    let len = size.saturating_mul(n);
    if (&mut *user.cast::<std::fs::File>())
        .write_all(std::slice::from_raw_parts(data, len))
        .is_ok()
    {
        len
    } else {
        0
    }
}
/// Bounded, single HTTP exchange for small metadata and subtitles. No process
/// spawn, implicit redirects, or retry of quota-consuming POST requests.
pub(crate) struct HttpResponse {
    pub status: u16,
    pub headers: Vec<u8>,
    pub body: Vec<u8>,
}
impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        std::str::from_utf8(&self.headers)
            .ok()?
            .lines()
            .rev()
            .take_while(|line| !line.starts_with("HTTP/"))
            .find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case(name).then(|| value.trim())
            })
    }
}
pub(crate) fn bounded_http(
    url: &str,
    headers: &[String],
    post: Option<&[u8]>,
    limit: usize,
    // Only deterministic in-process tests may use plaintext loopback.
    loopback_test: bool,
) -> Result<HttpResponse, String> {
    struct Body {
        bytes: Vec<u8>,
        limit: usize,
        overflow: bool,
    }
    unsafe extern "C" fn receive(
        data: *const u8,
        size: usize,
        n: usize,
        user: *mut c_void,
    ) -> usize {
        let Some(len) = size.checked_mul(n) else {
            return 0;
        };
        let out = &mut *user.cast::<Body>();
        if len > out.limit.saturating_sub(out.bytes.len()) {
            out.overflow = true;
            return 0;
        }
        if len != 0 {
            out.bytes
                .extend_from_slice(std::slice::from_raw_parts(data, len));
        }
        len
    }
    if !url.starts_with("https://")
        && !(cfg!(test) && loopback_test && url.starts_with("http://127.0.0.1:"))
    {
        return Err("Subtitle HTTP requires HTTPS".into());
    }
    let curl = Curl::new(url)?;
    let mut list = CurlHeaders(std::ptr::null_mut());
    for line in headers {
        if line.len() > 16384 || line.bytes().any(|b| b < 32 || b == 127) {
            return Err("Invalid request header".into());
        }
        let line = CString::new(line.as_bytes()).map_err(|_| "Invalid request header")?;
        let next = unsafe { curl_slist_append(list.0, line.as_ptr()) };
        if next.is_null() {
            return Err("Could not allocate request headers".into());
        }
        list.0 = next;
    }
    let mut body = Body {
        bytes: Vec::new(),
        limit,
        overflow: false,
    };
    let mut response_headers = Vec::new();
    curl.long(45, 0); // read bounded error JSON as well as success.
    curl.long(52, 0); // never automatically forward credentials.
    curl.long(78, 5);
    curl.long(13, 20);
    curl.long(19, 1);
    curl.long(20, 10);
    let protocol = if cfg!(test) && loopback_test {
        c"http,https"
    } else {
        c"https"
    };
    if cfg!(test) && loopback_test {
        if unsafe { curl_easy_setopt(curl.0, 10177, c"127.0.0.1".as_ptr()) } != 0 {
            return Err("Failed to bypass proxy for loopback test".into());
        }
    }
    let configured = unsafe {
        curl_easy_setopt(curl.0, 10318, protocol.as_ptr())
            | curl_easy_setopt(curl.0, 10319, protocol.as_ptr())
            | curl_easy_setopt(curl.0, 10023, list.0)
            | curl_easy_setopt(
                curl.0,
                20011,
                receive as unsafe extern "C" fn(*const u8, usize, usize, *mut c_void) -> usize,
            )
            | curl_easy_setopt(curl.0, 10001, (&mut body as *mut Body).cast::<c_void>())
            | curl_easy_setopt(
                curl.0,
                20079,
                header as unsafe extern "C" fn(*const u8, usize, usize, *mut c_void) -> usize,
            )
            | curl_easy_setopt(
                curl.0,
                10029,
                (&mut response_headers as *mut Vec<u8>).cast::<c_void>(),
            )
            | curl_easy_setopt(curl.0, 10102, c"".as_ptr())
    };
    if configured != 0 {
        return Err("Could not configure HTTP request".into());
    }
    if let Some(post) = post {
        if post.len() > 65536 {
            return Err("Request body exceeds limit".into());
        }
        let rc = unsafe {
            curl_easy_setopt(curl.0, 30120, post.len() as i64)
                | curl_easy_setopt(curl.0, 10015, post.as_ptr())
        };
        if rc != 0 {
            return Err("Could not configure request body".into());
        }
    }
    let rc = curl.perform();
    if body.overflow {
        return Err("Response exceeds size limit".into());
    }
    if rc != 0 {
        return Err(format!("HTTP transfer failed (curl {rc})"));
    }
    let mut status: std::ffi::c_long = 0;
    if unsafe { curl_easy_getinfo(curl.0, 0x200002, &mut status) } != 0
        || !(100..=599).contains(&status)
    {
        return Err("Missing HTTP response status".into());
    }
    Ok(HttpResponse {
        status: status as u16,
        headers: response_headers,
        body: body.bytes,
    })
}

pub fn is_adaptive_manifest(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    path.rsplit_once('.').is_some_and(|(_, extension)| {
        extension.eq_ignore_ascii_case("m3u8") || extension.eq_ignore_ascii_case("mpd")
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RemoteKind {
    Media,
    Zip,
    Adaptive,
}

/// Decode URL/Content-Disposition filename suffixes, including RFC 5987
/// filename*=UTF-8''... . This is a hint only, never an extraction decision
/// made in place of libarchive's signature check.
fn archive_filename(name: &str) -> bool {
    let mut decoded = Vec::with_capacity(name.len());
    let mut bytes = name.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hex = |v: u8| (v as char).to_digit(16).map(|n| n as u8);
            let Some(high) = bytes.next().and_then(hex) else { return false; };
            let Some(low) = bytes.next().and_then(hex) else { return false; };
            decoded.push(high * 16 + low);
        } else {
            decoded.push(b);
        }
    }
    decoded.rsplit(|b| *b == b'.').next().is_some_and(|ext| {
        ext.eq_ignore_ascii_case(b"zip") || ext.eq_ignore_ascii_case(b"rar")
    }) && decoded.contains(&b'.')
}

fn disposition_archive(value: &str) -> bool {
    let mut start = 0;
    let mut quoted = false;
    let mut escaped = false;
    for (i, ch) in value.char_indices().chain(std::iter::once((value.len(), ';'))) {
        if escaped {
            escaped = false;
        } else if quoted && ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            quoted = !quoted;
        } else if ch == ';' && !quoted {
            let part = &value[start..i];
            start = i.saturating_add(1);
            if let Some((key, val)) = part.trim().split_once('=') {
                let key = key.trim();
                if (key.eq_ignore_ascii_case("filename") || key.eq_ignore_ascii_case("filename*"))
                    && archive_filename(val.trim().trim_matches('"'))
                {
                    return true;
                }
            }
        }
    }
    false
}

// The sniff uses at most eight representation bytes; a server ignoring
// Range is disconnected as soon as its first callback supplies them.
// No bytes or validators from this request are reused by playback.
fn remote_archive_signature(url: &str) -> Option<bool> {
    struct Prefix {
        status: u16,
        range: Option<(u64, u64, u64)>,
        encoded: bool,
        bad_range: bool,
        bytes: [u8; ARCHIVE_PROBE_BYTES],
        len: usize,
    }
    unsafe extern "C" fn headers(data: *const u8, size: usize, n: usize, user: *mut c_void) -> usize {
        let p = &mut *user.cast::<Prefix>();
        let count = size.saturating_mul(n);
        let line = String::from_utf8_lossy(std::slice::from_raw_parts(data, count));
        if line.get(..5).is_some_and(|v| v.eq_ignore_ascii_case("http/")) {
            p.status = line.split_ascii_whitespace().nth(1).and_then(|v| v.parse().ok()).unwrap_or(0);
            p.range = None;
            p.encoded = false;
            p.bad_range = false;
            p.len = 0;
        } else if let Some((key, value)) = line.split_once(':') {
            if key.eq_ignore_ascii_case("content-range") {
                let range = response_range(value.trim());
                p.bad_range |= range.is_none() || p.range.is_some();
                p.range = range;
            } else if key.eq_ignore_ascii_case("content-encoding") {
                p.encoded |= !value.trim().eq_ignore_ascii_case("identity");
            }
        }
        count
    }
    unsafe extern "C" fn body(data: *const u8, size: usize, n: usize, user: *mut c_void) -> usize {
        let p = &mut *user.cast::<Prefix>();
        let count = size.saturating_mul(n);
        if (300..400).contains(&p.status) {
            return count;
        }
        if p.encoded || p.bad_range || !matches!(p.status, 200 | 206)
            || (p.status == 206 && !p.range.is_some_and(|(start, end, total)| {
                start == 0 && end < total && end < ARCHIVE_PROBE_BYTES as u64
            }))
            || (p.status == 200 && p.range.is_some())
        {
            return 0;
        }
        let take = count.min(p.bytes.len() - p.len);
        p.bytes[p.len..p.len + take].copy_from_slice(std::slice::from_raw_parts(data, take));
        p.len += take;
        if p.len == p.bytes.len() { 0 } else { count }
    }
    let h = Curl::new_media(url).ok()?;
    h.long(155, 1500);
    let mut p = Prefix { status: 0, range: None, encoded: false, bad_range: false, bytes: [0; ARCHIVE_PROBE_BYTES], len: 0 };
    let user = (&mut p as *mut Prefix).cast::<c_void>();
    unsafe {
        if curl_easy_setopt(h.0, 10007, c"0-7".as_ptr()) != 0
            || curl_easy_setopt(h.0, 20079, headers as unsafe extern "C" fn(*const u8, usize, usize, *mut c_void) -> usize) != 0
            || curl_easy_setopt(h.0, 10029, user) != 0
            || curl_easy_setopt(h.0, 20011, body as unsafe extern "C" fn(*const u8, usize, usize, *mut c_void) -> usize) != 0
            || curl_easy_setopt(h.0, 10001, user) != 0 {
            return None;
        }
    }
    let rc = h.perform();
    // CURLE_WRITE_ERROR is intentional only after a full accepted prefix.
    let complete = p.len == ARCHIVE_PROBE_BYTES && rc == 23
        || rc == 0 && p.len != 0 && (p.status == 200
            || p.range.is_some_and(|(_, end, total)| end + 1 == total && total == p.len as u64));
    if complete {
        Some(archive_signature(&p.bytes[..p.len]))
    } else {
        None
    }
}

fn remote_suffix_kind(url: &str) -> Option<RemoteKind> {
    if is_adaptive_manifest(url) {
        return Some(RemoteKind::Adaptive);
    }
    let route = url.split(['?', '#']).next().unwrap_or(url);
    if archive_filename(route) {
        return Some(RemoteKind::Zip);
    }
    if let Some((_, ext)) = route.rsplit_once('.') {
        match ext.to_ascii_lowercase().as_str() {
            "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" | "ts" | "mpg" | "mpeg" | "mp3"
            | "m4a" | "aac" | "flac" | "ogg" | "oga" | "ogv" | "opus" | "wav" | "wmv" | "vob" => {
                return Some(RemoteKind::Media)
            }
            _ => {}
        }
    }
    None
}

/// Active source admission only needs to distinguish adaptive manifests:
/// their relative segments must still resolve against the true origin.
/// Do not issue a second body probe before the actual GET.
pub(crate) fn remote_hint(url: &str) -> RemoteKind {
    remote_suffix_kind(url).unwrap_or_else(|| remote_headers(url).1)
}

/// Keep the prior deferred/queued route resolution. Ordinary queued URLs
/// must not start live bodies until selected by playback.
pub(crate) fn remote_kind(url: &str) -> RemoteKind {
    if let Some(kind) = remote_suffix_kind(url) {
        return if kind == RemoteKind::Zip && remote_archive_signature(url) == Some(false) {
            RemoteKind::Media
        } else { kind };
    }
    let (ranges, hint) = remote_headers(url);
    if ranges && hint != RemoteKind::Adaptive {
        if let Some(archive) = remote_archive_signature(url) {
            return if archive { RemoteKind::Zip } else { RemoteKind::Media };
        }
    }
    hint
}

pub fn remote_info(url: &str) -> (bool, bool) {
    if is_adaptive_manifest(url) {
        return (true, false);
    }
    let (ranges, kind) = remote_headers(url);
    (ranges, kind == RemoteKind::Zip)
}

fn remote_headers(url: &str) -> (bool, RemoteKind) {
    let Ok(h) = Curl::new_media(url) else {
        return (false, RemoteKind::Media);
    };
    let mut headers = Vec::<u8>::new();
    h.long(44, 1);
    h.long(155, 1500);
    unsafe {
        curl_easy_setopt(
            h.0,
            20079,
            header as unsafe extern "C" fn(*const u8, usize, usize, *mut c_void) -> usize,
        );
        curl_easy_setopt(h.0, 10029, (&mut headers as *mut Vec<u8>).cast::<c_void>());
    }
    if h.perform() != 0 {
        return (false, RemoteKind::Media);
    }
    let headers = String::from_utf8_lossy(&headers).to_ascii_lowercase();
    let last = headers
        .trim_end()
        .rsplit("\r\n\r\n")
        .next()
        .unwrap_or(&headers);
    let mut lines = last.lines();
    if !lines
        .next()
        .and_then(|line| line.split_ascii_whitespace().nth(1))
        .and_then(|status| status.parse::<u16>().ok())
        .is_some_and(|status| (200..300).contains(&status))
    {
        return (false, RemoteKind::Media);
    }
    let (mut ranges, mut archive, mut adaptive) = (false, false, false);
    for (name, value) in lines.filter_map(|line| line.split_once(':')) {
        let value = value.trim();
        match name {
            "accept-ranges" => ranges = value.split(',').any(|v| v.trim() == "bytes"),
            "content-type" => match value.split(';').next().unwrap_or(value).trim() {
                "application/zip" | "application/x-zip" | "application/x-zip-compressed"
                | "application/rar" | "application/x-rar" | "application/x-rar-compressed"
                | "application/vnd.rar" => archive = true,
                "application/vnd.apple.mpegurl"
                | "application/x-mpegurl"
                | "audio/mpegurl"
                | "audio/x-mpegurl"
                | "application/dash+xml" => adaptive = true,
                _ => {}
            },
            "content-disposition" => archive |= disposition_archive(value),
            _ => {}
        }
    }
    (ranges, if archive { RemoteKind::Zip } else if adaptive { RemoteKind::Adaptive } else { RemoteKind::Media })
}
pub fn download(url: &str, path: &Path) -> Result<(), String> {
    download_cancelled(url, path, &std::sync::atomic::AtomicBool::new(false))
}

pub fn download_cancelled(
    url: &str,
    path: &Path,
    cancelled: &std::sync::atomic::AtomicBool,
) -> Result<(), String> {
    use std::sync::atomic::{AtomicBool, Ordering};
    unsafe extern "C" fn progress(user: *mut c_void, _: i64, _: i64, _: i64, _: i64) -> i32 {
        (&*user.cast::<AtomicBool>()).load(Ordering::Acquire) as i32
    }
    if cancelled.load(Ordering::Acquire) {
        return Err("Remote download cancelled".into());
    }
    let h = Curl::new_media(url)?;
    h.long(43, 0);
    h.long(19, 1);
    h.long(20, 30);
    unsafe {
        curl_easy_setopt(
            h.0,
            20011,
            write_file as unsafe extern "C" fn(*const u8, usize, usize, *mut c_void) -> usize,
        );
        curl_easy_setopt(
            h.0,
            20219,
            progress as unsafe extern "C" fn(*mut c_void, i64, i64, i64, i64) -> i32,
        );
        curl_easy_setopt(
            h.0,
            10057,
            (cancelled as *const AtomicBool).cast::<c_void>(),
        );
    }
    let mut opened = false;
    for _ in 0..3 {
        if cancelled.load(Ordering::Acquire) {
            break;
        }
        let mut file = std::fs::File::create(path).map_err(|e| e.to_string())?;
        opened = true;
        unsafe {
            curl_easy_setopt(
                h.0,
                10001,
                (&mut file as *mut std::fs::File).cast::<c_void>(),
            );
        }
        if h.perform() == 0 && !cancelled.load(Ordering::Acquire) {
            return Ok(());
        }
    }
    if opened {
        std::fs::remove_file(path).ok();
    }
    Err(if cancelled.load(Ordering::Acquire) {
        "Remote download cancelled"
    } else {
        "Remote download failed after three attempts"
    }
    .into())
}

const ZIP_NETWORK_IDLE: std::time::Duration = std::time::Duration::from_secs(30);

// libcurl's low-speed clock cannot distinguish time blocked by the
// application in a write callback from a slow origin. A ZIP with a full extraction/preview window must not
// interpret that intentional pause as an origin failure. Refresh only when
// an actual header or body callback completes, never on a progress poll.
struct ZipActivity {
    last: std::time::Instant,
    limit: std::time::Duration,
    #[cfg(test)]
    blocked: Option<Arc<AtomicBool>>,
}
impl ZipActivity {
    fn new(limit: std::time::Duration) -> Self {
        Self {
            last: std::time::Instant::now(),
            limit,
            #[cfg(test)]
            blocked: None,
        }
    }

    fn received(&mut self, now: std::time::Instant) {
        self.last = now;
    }

    fn expired(&self, now: std::time::Instant) -> bool {
        now.saturating_duration_since(self.last) >= self.limit
    }
}

/// Stream a remote ZIP directly into libarchive. Only completed entries are
/// announced; the final result additionally requires successful HTTP EOF.
pub fn extract_remote_streaming(
    url: &str,
    dir: &Path,
    cancelled: &std::sync::atomic::AtomicBool,
    max_extracted_bytes: u64,
    on_entry: impl FnMut(&str, &Path) -> Result<(), String>,
) -> Result<Vec<(String, PathBuf)>, String> {
    extract_remote_inner(
        url,
        dir,
        cancelled,
        max_extracted_bytes,
        on_entry,
        None,
        ZipActivity::new(ZIP_NETWORK_IDLE),
    )
}

pub fn extract_remote_with_preview(
    url: &str,
    dir: &Path,
    cancelled: &std::sync::atomic::AtomicBool,
    max_extracted_bytes: u64,
    lease: std::sync::Arc<dyn Send + Sync>,
    on_entry: impl FnMut(&str, &Path) -> Result<(), String>,
    mut notify: impl FnMut(ZipPreviewEvent<'_>) -> Result<(), String>,
) -> Result<Vec<(String, PathBuf)>, String> {
    extract_remote_inner(
        url,
        dir,
        cancelled,
        max_extracted_bytes,
        on_entry,
        Some(ZipPreview {
            lease,
            notify: &mut notify,
            used: false,
        }),
        ZipActivity::new(ZIP_NETWORK_IDLE),
    )
}

fn extract_remote_inner(
    url: &str,
    dir: &Path,
    cancelled: &std::sync::atomic::AtomicBool,
    max_extracted_bytes: u64,
    mut on_entry: impl FnMut(&str, &Path) -> Result<(), String>,
    mut preview: Option<ZipPreview<'_>>,
    activity: ZipActivity,
) -> Result<Vec<(String, PathBuf)>, String> {
    use std::{
        sync::{
            atomic::{AtomicBool, Ordering},
            mpsc::{self, Receiver, SyncSender},
        },
        time::{Duration, Instant},
    };
    type Block = Box<[u8; IO_BLOCK]>;
    struct Source<'a> {
        tx: SyncSender<(Block, usize)>,
        free: Receiver<Block>,
        cancel: &'a AtomicBool,
        stop: &'a AtomicBool,
        status: u16,
        wire_left: u64,
        activity: ZipActivity,
    }
    impl Source<'_> {
        fn stopped(&self) -> bool {
            self.stop.load(Ordering::Acquire) || self.cancel.load(Ordering::Acquire)
        }
    }
    struct Sink<'a> {
        rx: Receiver<(Block, usize)>,
        free: SyncSender<Block>,
        cancel: &'a AtomicBool,
        buffer: Option<Block>,
    }

    unsafe extern "C" fn headers(
        data: *const u8,
        size: usize,
        n: usize,
        user: *mut c_void,
    ) -> usize {
        let source = &mut *user.cast::<Source<'_>>();
        let count = size.saturating_mul(n);
        let line = std::slice::from_raw_parts(data, count);
        if count != 0 {
            source.activity.received(Instant::now());
        }
        if line
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"http/"))
        {
            source.status = std::str::from_utf8(line)
                .ok()
                .and_then(|line| line.split_ascii_whitespace().nth(1)?.parse().ok())
                .unwrap_or(0);
        }
        count
    }
    unsafe extern "C" fn output(
        data: *const u8,
        size: usize,
        n: usize,
        user: *mut c_void,
    ) -> usize {
        let source = &mut *user.cast::<Source<'_>>();
        let count = size.saturating_mul(n);
        if (300..400).contains(&source.status) {
            if count != 0 {
                source.activity.received(Instant::now());
            }
            return count;
        }
        if source.status != 200 || count > 65_536 || count == 0 {
            return 0;
        }
        let Some(left) = source.wire_left.checked_sub(count as u64) else {
            return 0;
        };
        source.wire_left = left;
        for chunk in std::slice::from_raw_parts(data, count).chunks(IO_BLOCK) {
            let mut block = loop {
                if source.stopped() {
                    return 0;
                }
                match source.free.recv_timeout(Duration::from_millis(100)) {
                    Ok(block) => break block,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        #[cfg(test)]
                        if let Some(blocked) = &source.activity.blocked {
                            blocked.store(true, Ordering::Release);
                        }
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => return 0,
                }
            };
            block[..chunk.len()].copy_from_slice(chunk);
            if source.tx.send((block, chunk.len())).is_err() {
                return 0;
            }
        }
        // Returning from backpressure grants a new true-idle interval.
        source.activity.received(Instant::now());
        count
    }

    unsafe extern "C" fn progress(user: *mut c_void, _: i64, _: i64, _: i64, _: i64) -> i32 {
        let source = &*user.cast::<Source<'_>>();
        (source.stopped() || source.activity.expired(Instant::now())) as i32
    }
    unsafe extern "C" fn input(
        _: *mut c_void,
        user: *mut c_void,
        out: *mut *const c_void,
    ) -> isize {
        let sink = &mut *user.cast::<Sink<'_>>();
        if let Some(block) = sink.buffer.take() {
            let _ = sink.free.send(block);
        }
        loop {
            if sink.cancel.load(Ordering::Acquire) {
                return -1;
            }
            match sink.rx.recv_timeout(Duration::from_millis(100)) {
                Ok((block, len)) => {
                    *out = block.as_ptr().cast();
                    sink.buffer = Some(block);
                    return len as isize;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => return 0,
            }
        }
    }
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        // A block is either free, being filled, queued, or lent to libarchive.
        // Both queues can hold the whole pool, so returning a block cannot block.
        let (tx, rx) = mpsc::sync_channel(ZIP_BLOCKS);
        let (return_block, free) = mpsc::sync_channel(ZIP_BLOCKS);
        for _ in 0..ZIP_BLOCKS {
            return_block.send(Box::new([0; IO_BLOCK])).unwrap();
        }
        let mut source = Source {
            tx,
            free,
            cancel: cancelled,
            stop: &stop,
            status: 0,
            wire_left: max_extracted_bytes.saturating_add(ZIP_WIRE_OVERHEAD),
            activity,
        };
        let worker = scope.spawn(move || {
            let h = Curl::new_media(url)?;
            h.long(43, 0);
            h.long(19, 0);
            h.long(20, 0);
            let user = (&mut source as *mut Source<'_>).cast::<c_void>();
            unsafe {
                curl_easy_setopt(
                    h.0,
                    20011,
                    output as unsafe extern "C" fn(*const u8, usize, usize, *mut c_void) -> usize,
                );
                curl_easy_setopt(h.0, 10001, user);
                curl_easy_setopt(
                    h.0,
                    20079,
                    headers as unsafe extern "C" fn(*const u8, usize, usize, *mut c_void) -> usize,
                );
                curl_easy_setopt(h.0, 10029, user);
                curl_easy_setopt(
                    h.0,
                    20219,
                    progress as unsafe extern "C" fn(*mut c_void, i64, i64, i64, i64) -> i32,
                );
                curl_easy_setopt(h.0, 10057, user);
            }
            source.activity.received(Instant::now());
            if h.perform() != 0 || source.status != 200 || source.stopped() {
                return Err("Remote archive transfer did not complete".into());
            }
            Ok::<(), String>(())
        });
        let mut sink = Sink {
            rx,
            free: return_block,
            cancel: cancelled,
            buffer: None,
        };
        let mut budget = ZipBudget::new(max_extracted_bytes);
        let result = (|| {
            let archive = new_archive()?;
            if unsafe {
                archive_read_open(
                    archive.0,
                    (&mut sink as *mut Sink<'_>).cast(),
                    None,
                    Some(input),
                    None,
                )
            } != 0
            {
                return Err("Cannot open streamed ZIP/RAR archive".into());
            }
            extract_entries(
                &archive,
                dir,
                0,
                cancelled,
                &mut budget,
                &mut [0; IO_BLOCK],
                &mut on_entry,
                preview.as_mut(),
            )
        })();
        if result.is_ok() {
            // ZIP reading can finish at the central directory before HTTP EOF.
            if let Some(block) = sink.buffer.take() {
                let _ = sink.free.send(block);
            }
            while !cancelled.load(Ordering::Acquire) {
                match sink.rx.recv_timeout(Duration::from_millis(100)) {
                    Ok((block, _)) => {
                        let _ = sink.free.send(block);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        }
        if result.is_err() || cancelled.load(Ordering::Acquire) {
            stop.store(true, Ordering::Release);
        }
        drop(sink);
        let transfer = worker
            .join()
            .map_err(|_| "Remote archive transfer worker failed")?;
        let entries = result?;
        transfer?;
        Ok(entries)
    })
}

/// Classify only an admitted source. In particular, do not pre-open every
/// ordinary queued URL: a paused one-shot origin may expire before playback.
pub(crate) enum SniffedRemote {
    Media(Progressive),
    Archive(CachedArchive),
}

/// Start exactly the GET which the chosen decoder/extractor will consume.
/// Every accepted prefix byte remains in the existing bounded byte cache.
/// The original representation is never probed with a separate body GET.
pub(crate) fn sniff_remote(
    source: String,
    cancelled: &AtomicBool,
    max_extracted_bytes: u64,
) -> Result<SniffedRemote, String> {
    use std::time::Duration;
    if cancelled.load(Ordering::Acquire) {
        return Err("Remote source cancelled".into());
    }
    let mut stream = progressive_with_admission(source, Admission::Peek)?;
    let endpoint = &stream.endpoint;
    let mut state = endpoint.state.0.lock().unwrap();
    // Permit the tiny prefix to use the existing bounded emergency reserve
    // if another currently playing source has pinned the normal byte pool.
    endpoint.cache.sequential_waiting(0, 0);
    endpoint.admit(&mut state, false);
    while state.frontier < ARCHIVE_PROBE_BYTES as u64 && !state.done {
        if cancelled.load(Ordering::Acquire) || endpoint.stop.load(Ordering::Acquire) {
            return Err("Remote source cancelled".into());
        }
        state = endpoint.state.1.wait_timeout(state, Duration::from_millis(100)).unwrap().0;
    }
    if cancelled.load(Ordering::Acquire) {
        return Err("Remote source cancelled".into());
    }
    if state.failed && state.frontier < ARCHIVE_PROBE_BYTES as u64 {
        return Err("Remote source failed before signature was available".into());
    }
    let mut prefix = [0; ARCHIVE_PROBE_BYTES];
    let available = state.frontier.min(prefix.len() as u64) as usize;
    if endpoint.cache.read(0, &mut prefix[..available]) != available {
        return Err("Remote signature prefix unavailable".into());
    }
    let mut hls = hls_signature(&prefix[..available]);
    if &prefix[..available] == b"#EXTM3U\r" {
        // Only this possible CRLF marker needs a ninth byte. Ordinary
        // media/archive probes remain exactly eight bytes and this byte
        // comes from the already admitted response, never another GET.
        while state.frontier < 9 && !state.done {
            if cancelled.load(Ordering::Acquire) || endpoint.stop.load(Ordering::Acquire) {
                return Err("Remote source cancelled".into());
            }
            state=endpoint.state.1.wait_timeout(state,Duration::from_millis(100)).unwrap().0;
        }
        if cancelled.load(Ordering::Acquire) || endpoint.stop.load(Ordering::Acquire) {
            return Err("Remote source cancelled".into());
        }
        if state.frontier >= 9 {
            let mut next=[0];
            if endpoint.cache.read(8,&mut next)!=1 { return Err("Remote signature prefix unavailable".into()); }
            hls=next[0]==b'\n';
        }
    }
    if hls {
        let Some((origin, protected)) = state.peek_origin.take() else {
            return Err("Adaptive manifest origin was not admitted".into());
        };
        if protected {
            return Err("Authenticated adaptive manifests require a supported direct HLS URL".into());
        }
        state.adaptive_origin = Some(origin);
        state.admission = Admission::PeekedMedia;
        endpoint.state.1.notify_all();
        drop(state);
        stream.admitted_hls = true;
        Ok(SniffedRemote::Media(stream))
    } else if archive_signature(&prefix[..available]) {
        state.peek_origin = None;
        let wire_limit = max_extracted_bytes.saturating_add(ZIP_WIRE_OVERHEAD);
        if state.frontier > wire_limit || state.length.is_some_and(|total| total > wire_limit) {
            return Err("Remote archive wire budget exceeded".into());
        }
        endpoint.cache.begin_archive(1);
        state.admission = Admission::Archive { wire_limit };
        endpoint.state.1.notify_all();
        drop(state);
        Ok(SniffedRemote::Archive(CachedArchive { stream, max_extracted_bytes }))
    } else {
        // Ordinary media is still capped at one prefix page while waiting
        // for its first real decoder request; no second origin is created.
        state.peek_origin = None;
        state.admission = Admission::PeekedMedia;
        endpoint.state.1.notify_all();
        drop(state);
        Ok(SniffedRemote::Media(stream))
    }
}

pub(crate) struct CachedArchive {
    stream: Progressive,
    max_extracted_bytes: u64,
}

struct CachedArchiveReader<'a> {
    endpoint: &'a CacheEndpoint,
    cancel: &'a AtomicBool,
    pos: u64,
    block: [u8; IO_BLOCK],
}

impl CachedArchiveReader<'_> {
    fn read(&mut self) -> Result<usize, &'static str> {
        use std::time::Duration;
        let endpoint = self.endpoint;
        let mut state = endpoint.state.0.lock().unwrap();
        loop {
            if self.cancel.load(Ordering::Acquire) || endpoint.stop.load(Ordering::Acquire) {
                return Err("Remote archive cancelled");
            }
            let available = self.block.len().min(state.frontier.saturating_sub(self.pos) as usize);
            if available != 0 {
                let len = endpoint.cache.read(self.pos, &mut self.block[..available]);
                if len == 0 {
                    return Err("Unconsumed archive bytes unavailable");
                }
                self.pos += len as u64;
                if !endpoint.cache.deliver_and_demand(1, self.pos, true) {
                    return Err("Remote archive reader superseded");
                }
                state.demand = self.pos;
                endpoint.state.1.notify_all();
                return Ok(len);
            }
            if state.done {
                return if state.failed {
                    Err("Remote archive did not complete")
                } else {
                    Ok(0)
                };
            }
            endpoint.cache.sequential_waiting(1, self.pos);
            state = endpoint.state.1.wait_timeout(state, Duration::from_millis(100)).unwrap().0;
        }
    }
}

unsafe extern "C" fn cached_archive_input(
    _: *mut c_void,
    user: *mut c_void,
    out: *mut *const c_void,
) -> isize {
    let reader = &mut *user.cast::<CachedArchiveReader<'_>>();
    match reader.read() {
        Ok(len) => {
            *out = reader.block.as_ptr().cast();
            len as isize
        }
        Err(_) => -1,
    }
}

impl CachedArchive {
    pub(crate) fn extract_streaming(
        self,
        dir: &Path,
        cancelled: &AtomicBool,
        mut on_entry: impl FnMut(&str, &Path) -> Result<(), String>,
    ) -> Result<Vec<(String, PathBuf)>, String> {
        self.extract(dir, cancelled, &mut on_entry, None)
    }

    pub(crate) fn extract_with_preview(
        self,
        dir: &Path,
        cancelled: &AtomicBool,
        lease: Arc<dyn Send + Sync>,
        mut on_entry: impl FnMut(&str, &Path) -> Result<(), String>,
        mut notify: impl FnMut(ZipPreviewEvent<'_>) -> Result<(), String>,
    ) -> Result<Vec<(String, PathBuf)>, String> {
        self.extract(dir, cancelled, &mut on_entry, Some(ZipPreview {
            lease,
            notify: &mut notify,
            used: false,
        }))
    }

    fn extract(
        self,
        dir: &Path,
        cancelled: &AtomicBool,
        on_entry: &mut dyn FnMut(&str, &Path) -> Result<(), String>,
        mut preview: Option<ZipPreview<'_>>,
    ) -> Result<Vec<(String, PathBuf)>, String> {
        let mut reader = CachedArchiveReader {
            endpoint: &self.stream.endpoint,
            cancel: cancelled,
            pos: 0,
            block: [0; IO_BLOCK],
        };
        let result = {
            let archive = new_archive()?;
            if unsafe {
                archive_read_open(archive.0, (&mut reader as *mut CachedArchiveReader<'_>).cast(), None,
                    Some(cached_archive_input), None)
            } != 0 {
                return Err("Cannot open classified ZIP/RAR archive".into());
            }
            extract_entries(&archive, dir, 0, cancelled, &mut ZipBudget::new(self.max_extracted_bytes),
                &mut [0; IO_BLOCK], on_entry, preview.as_mut())?
        };
        // Libarchive can reach the central directory before the origin EOF.
        // Preserve the original stream-completion requirement and wire limit.
        while reader.read().map_err(str::to_owned)? != 0 {}
        Ok(result)
    }
}

/// Process-bounded compressed byte cache. No media bytes are written to disk.
pub struct Progressive {
    pub url: String,
    endpoint: Arc<CacheEndpoint>,
    admitted_hls: bool,
}
impl Progressive {
    pub(crate) fn admitted_hls(&self) -> bool { self.admitted_hls }
    pub(crate) fn finish_consumed_zip_preview(&self) {
        if self.endpoint.file.is_none() {
            return;
        }
        let mut state = self.endpoint.state.0.lock().unwrap();
        if !state.done {
            if let Some(length) = state.length {
                if state.demand < length {
                    state.demand = length;
                    self.endpoint.state.1.notify_all();
                }
            }
        }
    }

    pub(crate) fn extracted_zip(&self) -> bool {
        self.endpoint.file.is_some()
    }

    pub(crate) fn cache_identity(&self) -> u64 { self.endpoint.cache.id() }

    #[cfg(test)]
    pub(crate) fn test_reader_generation(&self) -> u64 {
        self.endpoint.seek_generation.load(Ordering::Acquire)
    }

    pub(crate) fn transfer_health(&self)->Option<&'static str>{
        if self.extracted_zip(){return None;}
        if self.endpoint.cache.try_reclaimed()?{return Some("restart-required");}
        let s=self.endpoint.state.0.try_lock().ok()?;
        Some(match s.range_health {
            RangeHealth::Retrying=>"retrying",
            RangeHealth::Active|RangeHealth::Ready=>"downloading",
            RangeHealth::Failed=>"restart-required",
            RangeHealth::Idle if s.retrying=>"retrying",
            RangeHealth::Idle if s.failed=>"restart-required",
            RangeHealth::Idle if s.done=>"complete",
            RangeHealth::Idle=>"downloading",
        })
    }
    pub(crate) fn cache_stats(&self) -> Option<CacheStats> {
        self.cache_stats_with_probe(None).map(|(stats,_)|stats)
    }
    pub(crate) fn cache_stats_with_probe(&self,probe:Option<u64>)->Option<(CacheStats,Option<(u64,u64)>)>{
        if self.endpoint.file.is_some(){return None}
        let state = self.endpoint.state.0.try_lock().ok()?;
        let (mut stats,media) = self.endpoint.cache.stats_with_probe(probe)?;
        stats.source_length = state.length.or_else(||(state.done&&!state.failed).then_some(state.frontier));
        stats.strong_validator=self.endpoint.seek_entity.get().is_some()&&!state.identity_refused;
        Some((stats,media))
    }
}
impl Drop for Progressive {
    fn drop(&mut self) {
        self.endpoint.stop.store(true, Ordering::Release);
        // Serialize notification against an origin entering its wait.
        // The atomic cancellation flag is checked while holding this lock.
        {let _state=self.endpoint.state.0.lock();self.endpoint.state.1.notify_all();}
        self.endpoint.cache.wake_waiters();
        if let Ok(hub) = cache_hub() {
            hub.routes.lock().unwrap().remove(&self.endpoint.cache.id());
        }
    }
}
#[derive(Clone, Copy)]
enum ByteRange {
    From(u64, Option<u64>),
    Suffix(u64),
}
impl ByteRange {
    fn resolve(self, total: u64) -> Option<(u64, Option<u64>)> {
        let last = total.checked_sub(1)?;
        match self {
            Self::From(start, end) if start <= last => {
                Some((start, Some(end.unwrap_or(last).min(last))))
            }
            Self::Suffix(length) if length > 0 => Some((total.saturating_sub(length), Some(last))),
            _ => None,
        }
    }
}

fn parse_range(raw: &str) -> Result<ByteRange, ()> {
    let (unit, value) = raw.split_once('=').ok_or(())?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return Err(());
    }
    let (a, b) = value.split_once('-').ok_or(())?;
    let number = |s: &str| -> Result<u64, ()> {
        if s.is_empty() || !s.bytes().all(|v| v.is_ascii_digit()) {
            return Err(());
        }
        s.parse().map_err(|_| ())
    };
    if a.is_empty() {
        return Ok(ByteRange::Suffix(number(b)?));
    }
    let start = number(a)?;
    let end = if b.is_empty() { None } else { Some(number(b)?) };
    if end.is_some_and(|e| e < start) {
        return Err(());
    }
    Ok(ByteRange::From(start, end))
}

#[derive(Clone)]
struct SeekEntity {
    url: CString,
    validator: RangeValidator,
    length: u64,
}

#[derive(Clone, PartialEq, Eq)]
enum RangeValidator {
    Tag(String),
    Modified(String),
}

impl RangeValidator {
    fn value(&self) -> &str {
        match self {
            Self::Tag(s) | Self::Modified(s) => s,
        }
    }
}

#[derive(Default)]
enum HeaderValue {
    #[default]
    Missing,
    Single(String),
    Ambiguous,
}

impl HeaderValue {
    fn record(&mut self, value: &str) {
        *self = if matches!(self, Self::Missing) && value.len() <= 1024 {
            Self::Single(value.to_owned())
        } else {
            Self::Ambiguous
        };
    }

    fn value(&self) -> Option<&str> {
        match self {
            Self::Single(s) => Some(s),
            _ => None,
        }
    }
}

#[derive(Default)]
struct ResponseValidators {
    tag: HeaderValue,
    modified: HeaderValue,
    date: HeaderValue,
}

impl ResponseValidators {
    fn record(&mut self, name: &str, value: &str) {
        if name.eq_ignore_ascii_case("etag") {
            self.tag.record(value);
        } else if name.eq_ignore_ascii_case("last-modified") {
            self.modified.record(value);
        } else if name.eq_ignore_ascii_case("date") {
            self.date.record(value);
        }
    }

    fn strong(&self) -> Option<RangeValidator> {
        if !matches!(self.tag, HeaderValue::Missing) {
            // Never substitute a date for a weak or ambiguous entity tag.
            let tag = self.tag.value()?;
            return strong_tag(tag).then(|| RangeValidator::Tag(tag.to_owned()));
        }
        let modified = self.modified.value()?;
        let modified_at = http_date(modified)?;
        let response_at = http_date(self.date.value()?)?;
        // RFC 9110 section 8.8.2.2: a recipient may treat Last-Modified
        // as strong when the stored Date is at least 60 seconds later.
        (response_at - modified_at >= 60).then(|| RangeValidator::Modified(modified.to_owned()))
    }
}

fn http_date(value: &str) -> Option<i64> {
    // Accept only the unambiguous IMF-fixdate form emitted by HTTP/1.1.
    // Legacy/malformed forms conservatively disable date-based seeking.
    let b = value.as_bytes();
    if b.len() != 29
        || &b[3..5] != b", "
        || b[7] != b' '
        || b[11] != b' '
        || b[16] != b' '
        || b[19] != b':'
        || b[22] != b':'
        || &b[25..] != b" GMT"
    {
        return None;
    }
    let n = |a: usize, z: usize| -> Option<i64> {
        b[a..z].iter().try_fold(0i64, |v, c| {
            c.is_ascii_digit().then(|| v * 10 + i64::from(*c - b'0'))
        })
    };
    let day = n(5, 7)?;
    let month = [
        b"Jan", b"Feb", b"Mar", b"Apr", b"May", b"Jun", b"Jul", b"Aug", b"Sep", b"Oct", b"Nov",
        b"Dec",
    ]
    .iter()
    .position(|m| &b[8..11] == *m)?;
    let year = n(12, 16)?;
    let (hour, minute, second) = (n(17, 19)?, n(20, 22)?, n(23, 25)?);
    if year < 1970 || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let leap = |y: i64| y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let prior_leaps = |y: i64| (y - 1) / 4 - (y - 1) / 100 + (y - 1) / 400;
    let months = [
        31,
        if leap(year) { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if day < 1 || day > months[month] {
        return None;
    }
    let days = 365 * (year - 1970) + prior_leaps(year) - prior_leaps(1970)
        + months[..month].iter().sum::<i64>()
        + day
        - 1;
    if &b[..3] != [b"Sun", b"Mon", b"Tue", b"Wed", b"Thu", b"Fri", b"Sat"][(days as usize + 4) % 7]
    {
        return None;
    }
    Some(days * 86400 + hour * 3600 + minute * 60 + second)
}

fn strong_tag(s: &str) -> bool {
    s.len() >= 2
        && s.len() <= 1024
        && s.starts_with('"')
        && s.ends_with('"')
        && s.as_bytes()[1..s.len() - 1]
            .iter()
            .all(|&b| b == 0x21 || (0x23..=0x7e).contains(&b))
}

fn response_range(s: &str) -> Option<(u64, u64, u64)> {
    let (scheme, value) = s.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (interval, total) = value.split_once('/')?;
    let (start, end) = interval.split_once('-')?;
    let number = |v: &str| {
        if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
            None
        } else {
            v.parse::<u64>().ok()
        }
    };
    Some((number(start)?, number(end)?, number(total)?))
}

// A CDN may cap an open-ended range to a smaller contiguous response.
// Only the precise requested start and identified total can extend the
// primary frontier; the admitted exclusive end also fences body writes.
fn progressive_response_end(
    range: Option<(u64, u64, u64)>,
    length: Option<u64>,
    start: u64,
    total: u64,
) -> Option<u64> {
    let (first, last, representation_size) = range?;
    if first != start || representation_size != total || last < first || last >= total {
        return None;
    }
    let end = last.checked_add(1)?;
    (length == Some(end - first)).then_some(end)
}

// The range relay may likewise receive a capped contiguous 206, but
// unlike the primary open-ended transfer it has a finite requested end.
fn finite_range_response_end(
    range: Option<(u64, u64, u64)>,
    length: Option<u64>,
    expected: (u64, u64, u64),
) -> Option<u64> {
    let end = progressive_response_end(range, length, expected.0, expected.2)?;
    (end <= expected.1.checked_add(1)?).then_some(end)
}

// An incomplete 206 block has not admitted representation bytes or
// changed its identity. A safe retry may omit as-yet unseen fields, but
// any fields already present must agree with the exact requested interval
// and validator. Shared by primary and finite-range producer ownership.
fn partial_range_compatible(
    range: Option<(u64,u64,u64)>, length: Option<u64>, expected:(u64,u64,u64),
    validators:&ResponseValidators, validator:&RangeValidator,
) -> bool {
    let Some(span)=expected.1.checked_sub(expected.0).and_then(|n|n.checked_add(1))else{return false;};
    length.is_none_or(|len|len>0&&len<=span)
        && range.is_none_or(|(first,last,total)|first==expected.0
            && last>=first&&last<=expected.1&&last<total&&total==expected.2
            && length.is_none_or(|len|len==last-first+1))
        && match validator {
            RangeValidator::Tag(tag)=>matches!(&validators.tag,HeaderValue::Missing)
                || validators.tag.value()==Some(tag.as_str()),
            RangeValidator::Modified(modified)=>matches!(&validators.tag,HeaderValue::Missing)
                && (matches!(&validators.modified,HeaderValue::Missing)
                    || validators.modified.value()==Some(modified.as_str()))
                && validators.strong().is_none_or(|v|v==*validator),
        }
}

fn progressive_body_end(frontier: u64, len: u64, response_end: Option<u64>) -> Option<u64> {
    let end = frontier.checked_add(len)?;
    response_end.is_none_or(|limit| end <= limit).then_some(end)
}

enum RandomRead {
    Sequential,
    Finished,
}

// Focused regression fence: observe the final origin failure before the
// warm/cold consumer first inspects admission. Never compiled into release.
#[cfg(test)]
static RANGE_TEST_CONSUMER_AFTER_ORIGIN: AtomicU64 = AtomicU64::new(0);

/// Relay a far seek directly from the byte-addressable origin without
/// advancing the primary sequential frontier. Admit the first missing
/// segment of the exact identified representation before sending cold
/// response headers; verify each subsequent capped segment independently.
fn relay_random_range(
    entity: &SeekEntity,
    start: u64,
    origin_start:u64,
    end: u64,
    stream: &mut std::net::TcpStream,
    response: &str,
    stop: &std::sync::atomic::AtomicBool,
    seek_generation: &std::sync::atomic::AtomicU64,
    generation: u64,
    known_unsupported: &std::sync::atomic::AtomicBool,
    cache: &ByteCache,
    transfer:&CacheState,
) -> RandomRead {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::{sync::Condvar, time::Duration};
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Admission {
        Pending,
        Accepted,
        Refused,
        Failed,
    }
    struct Pipe {
        admission: Admission,
        frontier: u64,
        delivered: u64,
        done: bool,
    }
    struct Relay<'a> {
        entity: &'a SeekEntity,
        cache: &'a ByteCache,
        stop: &'a AtomicBool,
        seek_generation: &'a AtomicU64,
        cancelled: &'a AtomicBool,
        pipe: &'a (Mutex<Pipe>, Condvar),
        transfer:&'a CacheState,
        read_ahead: u64,
        generation: u64,
        client_start:u64,
        expected: (u64, u64, u64),
        response_end: Option<u64>,
        remaining: u64,
        status: u16,
        length: Option<u64>,
        range: Option<(u64, u64, u64)>,
        validators: ResponseValidators,
        invalid: bool,
        final_headers: bool,
        committed: bool,
        refused_range: bool,
        activity: std::time::Instant,
    }
    impl Relay<'_> {
        fn current(&self) -> bool {
            !self.stop.load(Ordering::Acquire)
                && !self.cancelled.load(Ordering::Acquire)
                && self.seek_generation.load(Ordering::Acquire) == self.generation
        }
    }
    unsafe extern "C" fn progress(ptr: *mut c_void, _: i64, _: i64, _: i64, _: i64) -> i32 {
        (!(&*ptr.cast::<Relay<'_>>()).current()) as i32
    }
    unsafe extern "C" fn headers(
        data: *const u8,
        size: usize,
        n: usize,
        ptr: *mut c_void,
    ) -> usize {
        let relay = &mut *ptr.cast::<Relay<'_>>();
        if !relay.current() {
            return 0;
        }
        relay.activity = std::time::Instant::now();
        let len = size.saturating_mul(n);
        let line = String::from_utf8_lossy(std::slice::from_raw_parts(data, len));
        if line
            .get(..5)
            .is_some_and(|v| v.eq_ignore_ascii_case("http/"))
        {
            relay.status = line
                .split_whitespace()
                .nth(1)
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            relay.length = None;
            relay.range = None;
            relay.validators = ResponseValidators::default();
            relay.invalid = false;
            relay.final_headers = false;
        } else if line == "\r\n" {
            if (100..200).contains(&relay.status) || relay.committed {
                return len;
            }
            relay.final_headers = true;
            let response_end = finite_range_response_end(relay.range, relay.length, relay.expected);
            if relay.status != 206
                || relay.invalid
                || response_end.is_none()
                || relay.validators.strong().as_ref() != Some(&relay.entity.validator)
            {
                // A matching full response can only mean Range was ignored;
                // a changed validator, redirect or mismatched 206 cannot
                // justify fallback or client bytes.
                relay.refused_range = relay.status == 200
                    && !relay.invalid
                    && relay.length == Some(relay.entity.length)
                    && relay.validators.strong().as_ref() == Some(&relay.entity.validator);
                return 0;
            }
            if !relay.current(){return 0;}
            let first=relay.pipe.0.lock().unwrap().admission==Admission::Pending;
            if first&&!relay.cache.range_verified(relay.generation,relay.client_start){return 0;}
            let end=response_end.unwrap();
            relay.response_end=Some(end);
            relay.remaining=end-relay.expected.0;
            relay.committed=true;
            update_range_health(relay.transfer, || relay.current(), |s| {
                s.range_health=RangeHealth::Active;
                if s.writer_waiting { relay.transfer.1.notify_all(); }
            });
            relay.pipe.0.lock().unwrap().admission=Admission::Accepted;
            relay.pipe.1.notify_all();
        } else if !relay.committed {
            if let Some((name, value)) = line.split_once(':') {
                let value = value.trim();
                if name.eq_ignore_ascii_case("content-length") {
                    let length = value.parse::<u64>().ok();
                    relay.invalid |=
                        length.is_none() || relay.length.is_some_and(|old| Some(old) != length);
                    relay.length = length;
                } else if name.eq_ignore_ascii_case("content-range") {
                    let range = response_range(value);
                    relay.invalid |= relay.range.is_some() || range.is_none();
                    relay.range = range;
                } else if name.eq_ignore_ascii_case("content-encoding") {
                    relay.invalid |= !value.eq_ignore_ascii_case("identity");
                } else {
                    relay.validators.record(name, value);
                }
            }
        }
        len
    }
    unsafe extern "C" fn write(data: *const u8, size: usize, n: usize, ptr: *mut c_void) -> usize {
        let relay = &mut *ptr.cast::<Relay<'_>>();
        let len = size.saturating_mul(n);
        if !relay.current() || !relay.committed || len as u64 > relay.remaining {
            return 0;
        }
        let Some(limit)=relay.response_end else{return 0;};
        let Some(start)=limit.checked_sub(relay.remaining) else{return 0;};
        let Some(end)=progressive_body_end(start,len as u64,Some(limit)) else{return 0;};
        let bytes = std::slice::from_raw_parts(data, len);
        let mut pipe = relay.pipe.0.lock().unwrap();
        while end > pipe.delivered.saturating_add(relay.read_ahead) {
            if !relay.current() {
                return 0;
            }
            pipe = relay
                .pipe
                .1
                .wait_timeout(pipe, Duration::from_millis(100))
                .unwrap()
                .0;
        }
        if !relay.current() {
            return 0;
        }
        drop(pipe);
        // Same bounded pool as ordinary reads. Publish the frontier only
        // after the exact validated bytes are available; no second payload queue.
        if !relay.cache.write_while(start, bytes, ||relay.current()) {
            return 0;
        }
        relay.pipe.0.lock().unwrap().frontier = end;
        relay.pipe.1.notify_all();
        relay.activity = std::time::Instant::now();
        relay.remaining -= len as u64;
        len
    }
    let Some(url) = entity.url.to_str().ok() else {
        return RandomRead::Sequential;
    };
    let Some(tag) = CString::new(format!("If-Range: {}", entity.validator.value())).ok() else {
        return RandomRead::Sequential;
    };
    let origin_end=end.saturating_add(cache.read_ahead()).min(entity.length-1);
    if origin_start>origin_end{return RandomRead::Sequential;}
    // Keep superseding a relay quick even if its old local socket is idle
    // and full. An unchanged paused client can resume the same transfer.
    let _ = stream.set_write_timeout(Some(Duration::from_millis(100)));
    let cancelled = AtomicBool::new(false);
    let pipe = (
        Mutex::new(Pipe {
            admission: Admission::Pending,
            delivered: start,
            frontier: origin_start,
            done: false,
        }),
        Condvar::new(),
    );
    let current =
        || !stop.load(Ordering::Acquire) && seek_generation.load(Ordering::Acquire) == generation;
    let refuse_range = || {
        // Serialize the permanent route policy against selection and
        // reader supersession, using the established state -> pool order.
        let _state = transfer.0.lock().unwrap();
        if current() {
            known_unsupported.store(true, Ordering::Release);
            cache.range_unavailable();
            transfer.1.notify_all();
        }
    };
    let make_relay = |next:u64| Relay {
        entity,
        cache,
        stop,
        seek_generation,
        cancelled: &cancelled,
        pipe: &pipe,
        transfer,
        read_ahead: cache.read_ahead(),
        generation,
        client_start:start,
        expected: (next, origin_end, entity.length),
        response_end: None,
        remaining: 0,
        status: 0,
        length: None,
        range: None,
        validators: ResponseValidators::default(),
        invalid: false,
        final_headers: false,
        committed: false,
        refused_range: false,
        activity: std::time::Instant::now(),
    };
    let run = |next:u64, session:&mut RangeCurl, headers_list:&CurlHeaders, relay:&mut Relay<'_>| -> (Admission,bool) {
        let Ok(range)=CString::new(format!("{next}-{origin_end}")) else{return (Admission::Failed,false)};
        if headers_list.0.is_null() {
            return (Admission::Failed,false);
        }
        let ptr = (relay as *mut Relay<'_>).cast::<c_void>();
        let Some(curl)=session.easy.as_ref() else{return (Admission::Failed,false);};
        let easy=curl.0;

        curl.long(52, 0); // The exact effective URL was already proven by the original GET.
        curl.long(43, 0);
        // Open/idle availability remains bounded, but a paused reader does
        // not impose a wall-clock deadline on the duration of a valid body.
        curl.long(20, 0);
        let setup = unsafe {
            curl_easy_setopt(curl.0, 10007, range.as_ptr())
                | curl_easy_setopt(curl.0, 10023, headers_list.0)
                | curl_easy_setopt(
                    curl.0,
                    20079,
                    headers as unsafe extern "C" fn(*const u8, usize, usize, *mut c_void) -> usize,
                )
                | curl_easy_setopt(curl.0, 10029, ptr)
                | curl_easy_setopt(
                    curl.0,
                    20011,
                    write as unsafe extern "C" fn(*const u8, usize, usize, *mut c_void) -> usize,
                )
                | curl_easy_setopt(curl.0, 10001, ptr)
                | curl_easy_setopt(
                    curl.0,
                    20219,
                    progress as unsafe extern "C" fn(*mut c_void, i64, i64, i64, i64) -> i32,
                )
                | curl_easy_setopt(curl.0, 10057, ptr)
        };
        if setup != 0 {
            return (Admission::Failed,false);
        }
        // Unlike easy_perform's idle progress callbacks, this also observes
        // supersession within one short poll when the origin sends nothing.
        let Some(attachment)=session.attach() else{return (Admission::Failed,false);};
        let multi=attachment.handle();
        let mut completed_code = None;
        let mut stalled = false;
        unsafe {
            let mut running = 0;
            while relay.current() {
                if curl_multi_perform(multi, &mut running) != 0 { break; }
                // The message belongs to this exact perform and must be
                // consumed before removing its easy handle/multi owner.
                let mut queued=0;
                loop {
                    let message=curl_multi_info_read(multi,&mut queued);
                    if message.is_null() { break; }
                    if (*message).kind==1 && (*message).easy==easy {
                        completed_code=Some((*message).data.result);
                    }
                }
                if running==0 { break; }
                if relay.activity.elapsed()>=std::time::Duration::from_secs(30) {
                    stalled=true;break;
                }
                if curl_multi_poll(multi, std::ptr::null_mut(), 0, 25, std::ptr::null_mut())!=0 { break; }
            }
        }
        // Detach before the relay's callback storage can change. Keep the
        // multi connection pool for the worker's next capped response.
        if !attachment.finish(){return (Admission::Failed,false);}
        // A complete capped 206 continues at its admitted exclusive end.
        // A truncated validated response retries only at the committed
        // frontier; changed validators, refused ranges and invalid 206s
        // remain terminal.
        if relay.committed {
            let capped=relay.response_end.is_some_and(|end|end<=relay.expected.1);
            (Admission::Accepted,(relay.remaining!=0||capped)&&relay.current())
        } else if relay.refused_range {
            (Admission::Refused,false)
        } else {
            // A closed connection can yield CURLE_OK even after a
            // partial 206 header block. It has not admitted any bytes:
            // retry the same validator and frontier, never a complete
            // refused or malformed response. The same bounded empty
            // attempt budget applies as for a body interruption.
            let incomplete=!relay.final_headers&&!relay.invalid
                && matches!(relay.status,0|100|102|103|206)
                && partial_range_compatible(relay.range,relay.length,relay.expected,
                    &relay.validators,&relay.entity.validator);
            let interrupted=stalled||completed_code.is_some_and(|code|code==0||transient_media_network_error(code,false));
            let origin_error=(500..600).contains(&relay.status)
                || (relay.status==408 && relay.final_headers && !relay.invalid && relay.range.is_none());
            (Admission::Failed,relay.current()&&(origin_error||incomplete&&interrupted))
        }
    };
    let result = std::thread::scope(|scope| {
        let worker = std::thread::Builder::new()
            .name("myvid-range-origin".into())
            .spawn_scoped(scope, || {
                let mut admission=Admission::Pending;
                update_range_health(transfer, current, |s| s.range_health=RangeHealth::Active);
                // One private handle remembers only this range worker's
                // session cookies. No jar crosses a worker/selection boundary.
                // Callback storage and headers outlive the easy handle.
                let mut relay=make_relay(origin_start);
                let headers_list=CurlHeaders(unsafe { curl_slist_append(std::ptr::null_mut(), tag.as_ptr()) });
                let mut session=RangeCurl::new(url);
                let mut consecutive_no_progress=0u32;
                if session.is_err(){admission=Admission::Failed;}
                while let Ok(session)=&mut session {
                    if !current()||cancelled.load(Ordering::Acquire){break;}
                    let next=pipe.0.lock().unwrap().frontier;
                    if next>origin_end{admission=Admission::Accepted;break;}
                    relay=make_relay(next);
                    let (outcome,retry)=run(next,session,&headers_list,&mut relay);admission=outcome;
                    if outcome==Admission::Refused{refuse_range();}
                    if !retry{break;}
                    let frontier=pipe.0.lock().unwrap().frontier;
                    if frontier>next{
                        consecutive_no_progress=0;
                        // Only fully committed, advancing capped segments
                        // avoid a failure backoff. The next request retains
                        // the original end, entity and reader generation.
                        if relay.committed&&relay.remaining==0&&relay.response_end==Some(frontier){
                            continue;
                        }
                    }else{
                        consecutive_no_progress+=1;
                        if consecutive_no_progress>=3{break;}
                    }
                    update_range_health(transfer, current, |s| s.range_health=RangeHealth::Retrying);
                    let until=std::time::Instant::now()+Duration::from_millis(150u64<<consecutive_no_progress);
                    while current()&&!cancelled.load(Ordering::Acquire)&&std::time::Instant::now()<until{
                        let p=pipe.0.lock().unwrap();drop(pipe.1.wait_timeout(p,Duration::from_millis(25)).unwrap());
                    }
                }
                let mut p=pipe.0.lock().unwrap();
                update_range_health(transfer, || current()&&!cancelled.load(Ordering::Acquire), |s| {
                    s.range_health=if p.frontier>origin_end {RangeHealth::Ready}else if admission==Admission::Refused {RangeHealth::Idle}else{RangeHealth::Failed};
                });
                // A previously admitted client can never be switched back to
                // an unrelated full response after sending bytes.
                if p.admission!=Admission::Accepted{p.admission=admission;}
                p.done=true;
                pipe.1.notify_all();
            });
        if worker.is_err() {
            return RandomRead::Sequential;
        }
        // Always signal cancellation before the scoped producer joins.
        let mut consumer_complete=false;
        let mut consume = || {
            let mut p = pipe.0.lock().unwrap();
            #[cfg(test)]
            if RANGE_TEST_CONSUMER_AFTER_ORIGIN
                .compare_exchange(cache.id(),0,Ordering::AcqRel,Ordering::Acquire).is_ok()
            {
                p=pipe.1.wait_timeout_while(p,Duration::from_secs(5),|p|!p.done).unwrap().0;
                if !p.done {
                    cancelled.store(true,Ordering::Release);
                    drop(p);
                    pipe.1.notify_all();cache.wake_waiters();
                    panic!("fixture origin did not finish before admission");
                }
            }
            while current() && p.admission == Admission::Pending && origin_start==start {
                p = pipe
                    .1
                    .wait_timeout(p, Duration::from_millis(100))
                    .unwrap()
                    .0;
            }
            if !current() {
                return RandomRead::Finished;
            }
            match p.admission {
                Admission::Refused => {
                    // The worker already published the refusal before
                    // marking this pipe terminal. No stale consumer write.
                    return RandomRead::Sequential;
                }
                Admission::Pending | Admission::Failed if origin_start>start => {
                    // A speculative refill is not admission of the cached
                    // prefix. A fast origin failure must not turn an otherwise
                    // warm read into 502 (or lose already retained bytes).
                    // The frontier is the first missing byte; a failed refill
                    // can never extend it or fabricate a complete response.
                }
                Admission::Failed | Admission::Pending => {
                    drop(p);
                    if !response.is_empty() {
                        let _ = stream.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    }
                    return RandomRead::Finished;
                }
                Admission::Accepted => {}
            }
            drop(p);
            let send = |stream: &mut std::net::TcpStream, mut bytes: &[u8]| {
                while current() && !bytes.is_empty() {
                    match stream.write(bytes) {
                        Ok(0) => return false,
                        Ok(n) => bytes = &bytes[n..],
                        Err(e)
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::WouldBlock
                                    | std::io::ErrorKind::TimedOut
                                    | std::io::ErrorKind::Interrupted
                            ) => {}
                        Err(_) => return false,
                    }
                }
                bytes.is_empty()
            };
            if !send(stream, response.as_bytes()) {
                return RandomRead::Finished;
            }
            let mut pos = start;
            let mut buf = [0u8; IO_BLOCK];
            while current() && pos <= end {
                let mut p = pipe.0.lock().unwrap();
                while current() && p.frontier <= pos && !p.done {
                    p = pipe
                        .1
                        .wait_timeout(p, Duration::from_millis(100))
                        .unwrap()
                        .0;
                }
                let len=(buf.len() as u64).min(p.frontier.saturating_sub(pos)).min(end.saturating_add(1).saturating_sub(pos)) as usize;
                drop(p);
                if !current() || len == 0 {
                    break;
                }
                let n = cache.read(pos, &mut buf[..len]);
                if n == 0 || !send(stream, &buf[..n]) {
                    break;
                }
                pos += n as u64;
                if cache.range_delivered(generation, pos) {
                    let s=transfer.0.lock().unwrap();
                    if s.writer_waiting{transfer.1.notify_all();}
                }
                pipe.0.lock().unwrap().delivered = pos;
                pipe.1.notify_all();
            }
            consumer_complete=pos>end&&current();
            RandomRead::Finished
        };
        let result=consume();
        // Close a completed finite local response promptly while the
        // scoped origin fills the bounded future window. A superseding
        // reader or actual disconnect still cancels immediately.
        if consumer_complete&&current(){
            let _=stream.shutdown(std::net::Shutdown::Write);
        }else{cancelled.store(true,Ordering::Release);cache.wake_waiters();}
        pipe.1.notify_all();
        result
    });
    update_range_health(transfer, || current()&&cancelled.load(Ordering::Acquire), |s| {
        if matches!(s.range_health,RangeHealth::Active|RangeHealth::Retrying){s.range_health=RangeHealth::Idle;}
    });
    cache.range_finished(generation);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
    result
}

const CACHE_READ_AHEAD: u64 = 8 * 1024 * 1024;
const DIRECT_GAP: u64 = 256 * 1024;

#[derive(Default,Clone,Copy,PartialEq,Eq)]
enum RangeHealth {#[default] Idle,Active,Retrying,Ready,Failed}
// The first actual response stays in the same progressive endpoint. Until
// its signature is classified only one page of unread bytes may accumulate.
// Archive extraction thereafter uses a sequential reader, not HTTP loopback.
const DISPATCH_PREFIX_WINDOW: u64 = 64 * 1024;
const ARCHIVE_STREAM_AHEAD: u64 = 2 * IO_BLOCK as u64;
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Admission {
    #[default]
    Playback,
    Peek,
    PeekedMedia,
    Archive { wire_limit: u64 },
}

#[derive(Default)]
struct Transfer {
    admission: Admission,
    // Only the active signature probe needs the actual final root URL.
    // No cookie value or auth header is exported from libcurl.
    peek_origin: Option<(CString, bool)>,
    adaptive_origin: Option<CString>,
    adaptive_protected: bool,
    // Unlike seek_generation, this changes only when playlist selection
    // retires this endpoint. An admitted request may not cross that boundary
    // even if the endpoint is already selected again when its headers arrive.
    selection_epoch:u64,
    frontier: u64,
    length: Option<u64>,
    done: bool,
    failed: bool,
    demand: u64,
    admitted: bool,
    header_prefetch: bool,
    identity_refused: bool,
    retrying:bool,
    range_health:RangeHealth,
    writer_waiting:bool,
    #[cfg(test)]
    backpressure_wakes:u64,
}
type CacheState = (std::sync::Mutex<Transfer>, std::sync::Condvar);

// Reader generation changes and asynchronous range-health publications
// share the transfer mutex. Checking ownership before acquiring that
// mutex lets a superseded origin overwrite a newer reader's health.
fn update_range_health(
    state: &CacheState,
    current: impl FnOnce() -> bool,
    change: impl FnOnce(&mut Transfer),
) {
    let mut s = state.0.lock().unwrap();
    if current() {
        change(&mut s);
    }
}

pub fn progressive(source: String, _legacy_spool_path: PathBuf) -> Result<Progressive, String> {
    progressive_ram(source)
}

pub(crate) fn progressive_ram(source: String) -> Result<Progressive, String> {
    progressive_with_admission(source, Admission::Playback)
}

// The existing resumable network failures do not include TLS/authentication
// errors, rejected response headers, or an explicit caller cancellation.
fn transient_media_network_error(result:i32,stalled:bool)->bool {
    matches!(result,6|7|16|18|28|52|55|56|92)||result==42&&stalled
}

fn preadmission_retry_status(status:u16)->bool {
    // No final media response, an incomplete ordinary 200, or an
    // informational/followed redirect response before media admission.
    matches!(status,0|100|102|103|200|301|302|303|307|308)
}

fn progressive_with_admission(source: String, admission: Admission) -> Result<Progressive, String> {
    use std::{sync::Condvar, time::Duration};
    let hub = cache_hub()?;
    let stop = Arc::new(AtomicBool::new(false));
    let state = Arc::new((Mutex::new(Transfer { admission, ..Transfer::default() }), Condvar::new()));
    let seek_entity = Arc::new(OnceLock::<SeekEntity>::new());
    let cache = Arc::new(ByteCache::new());
    struct Writer {
        cache: Arc<ByteCache>,
        state: Arc<CacheState>,
        stop: Arc<AtomicBool>,
        status: u16,
        length: Option<u64>,
        validators: ResponseValidators,
        content_range: Option<(u64, u64, u64)>,
        encoded: bool,
        bad_headers: bool,
        header_block_complete: bool,
        started: bool,
        resume_from: Option<u64>,
        response_end: Option<u64>,
        original_validator: Option<RangeValidator>,
        original_url: Option<CString>,
        seek_entity: Arc<std::sync::OnceLock<SeekEntity>>,
        handle: usize,
        last_activity: std::time::Instant,
        stalled: bool,
        ready: bool,
        read_ahead: u64,
        track_adaptive: bool,
        protected_admission: bool,
    }

    unsafe extern "C" fn write(data: *const u8, size: usize, n: usize, user: *mut c_void) -> usize {
        let w = &mut *user.cast::<Writer>();
        let len = size.saturating_mul(n);
        if w.stop.load(Ordering::Acquire) {
            return 0;
        }
        if !w.ready {
            return if (300..400).contains(&w.status) {
                len
            } else {
                0
            };
        }
        let Ok(mut s) = w.state.0.lock() else {
            return 0;
        };
        let Some(end) = progressive_body_end(s.frontier, len as u64, w.response_end) else {
            return 0;
        };
        if s.length.is_some_and(|total| end > total) {
            return 0;
        }
        // Only a real sequential reader grants read-ahead, even when the
        // origin has no declared length. A validated direct range is independent.
        loop {
            if w.cache.parked_or_reclaimed(){
                s.writer_waiting=false;
                drop(s);
                if !w.cache.wait_until_selected(&w.stop){return 0;}
                s=match w.state.0.lock(){Ok(s)=>s,Err(_)=>return 0};
                continue;
            }
            let grant = match s.admission {
                Admission::Peek | Admission::PeekedMedia => DISPATCH_PREFIX_WINDOW,
                Admission::Archive { wire_limit } => {
                    if end > wire_limit { return 0; }
                    s.demand.saturating_add(ARCHIVE_STREAM_AHEAD)
                }
                Admission::Playback => w.cache.sequential_limit(s.demand, w.read_ahead),
            };
            if end <= grant { break; }
            if w.stop.load(Ordering::Acquire) {
                s.writer_waiting=false;return 0;
            }
            // All changes to demand/current cursor and cancellation
            // synchronize notifications with this state lock. A paused
            // reader with a full future window need not wake every 100ms.
            s.writer_waiting=true;
            s = match w.state.1.wait(s) {
                Ok(s) => s,
                Err(_) => return 0,
            };
            #[cfg(test)]
            {s.backpressure_wakes+=1;}
        }
        s.writer_waiting=false;
        if w.stop.load(Ordering::Acquire) {
            return 0;
        }
        let offset = s.frontier;
        drop(s);
        if !w
            .cache
            .write_sequential(offset, std::slice::from_raw_parts(data, len), &w.stop)
        {
            return 0;
        }
        s = match w.state.0.lock() {
            Ok(s) => s,
            Err(_) => return 0,
        };
        s.frontier = end;
        s.retrying=false;
        w.last_activity = std::time::Instant::now();
        w.state.1.notify_all();
        len
    }
    unsafe extern "C" fn receive_headers(
        data: *const u8,
        size: usize,
        n: usize,
        user: *mut c_void,
    ) -> usize {
        let w = &mut *user.cast::<Writer>();
        let len = size.saturating_mul(n);
        w.last_activity = std::time::Instant::now();
        let line = String::from_utf8_lossy(std::slice::from_raw_parts(data, len));
        if line
            .get(..5)
            .is_some_and(|v| v.eq_ignore_ascii_case("http/"))
        {
            w.status = line
                .split_whitespace()
                .nth(1)
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            w.length = None;
            w.validators = ResponseValidators::default();
            w.content_range = None;
            w.encoded = false;
            w.bad_headers = false;
            w.header_block_complete = false;
            w.ready = false;
            w.response_end = None;
            return len;
        }
        // Track scoped auth/cookie presence through every redirect, retry
        // and final trailer. No credential value enters the route receipt.
        if let Some((name, value)) = w.track_adaptive.then(||line.split_once(':')).flatten() {
            if ["set-cookie", "set-cookie2", "cookie", "authorization", "proxy-authorization",
                "www-authenticate", "proxy-authenticate", "authentication-info"]
                .iter().any(|key| name.eq_ignore_ascii_case(key))
                || name.eq_ignore_ascii_case("location") && redirect_may_use_auth(value.trim())
            {
                w.protected_admission = true;
                if let Ok(mut state) = w.state.0.lock() {
                    if let Some((_, protected)) = state.peek_origin.as_mut() { *protected = true; }
                    if state.adaptive_origin.is_some() { state.adaptive_protected = true; }
                }
            }
        }
        if line == "\r\n" {
            w.header_block_complete=true;
            if matches!(w.status, 100..=199 | 300..=399) {
                return len;
            }
            if w.ready {
                return len;
            } // HTTP trailers are not another entity.
            let Ok(mut state) = w.state.0.lock() else {
                return 0;
            };
            if w.bad_headers || w.encoded {
                return 0;
            }
            let mut url = std::ptr::null::<c_char>();
            if curl_easy_getinfo(w.handle as *mut c_void, 0x100001, &mut url) != 0 || url.is_null()
            {
                return 0;
            }
            let url = CStr::from_ptr(url);
            if let Some(start) = w.resume_from {
                // A transient origin error contains no representation bytes
                // and is retryable under the previous exact validator.
                if matches!(w.status,408|500..=599){return 0;}
                let Some(total) = state.length else {
                    return 0;
                };
                let end = progressive_response_end(w.content_range, w.length, start, total);
                if w.status != 206
                    || state.frontier != start
                    || end.is_none()
                    || w.validators.strong().as_ref() != w.original_validator.as_ref()
                    || w.original_url.as_deref() != Some(url)
                {
                    state.identity_refused = true;
                    w.cache.range_unavailable();
                    return 0;
                }
                w.response_end = end;
                if state.admission == Admission::Playback {
                    w.cache.range_recovered();
                }
            } else {
                if w.status != 200 || w.started || w.content_range.is_some() {
                    return 0;
                }
                w.original_validator = w.validators.strong();
                w.original_url = Some(url.to_owned());
                if let Some((validator, length)) = w.original_validator.as_ref().zip(w.length) {
                    let _ = w.seek_entity.set(SeekEntity {
                        url: url.to_owned(),
                        validator: validator.clone(),
                        length,
                    });
                }
                if state.admission == Admission::Peek {
                    let protected = w.protected_admission || !stateless_hls_url(url);
                    state.peek_origin = Some((url.to_owned(), protected));
                }
                w.started = true;
                state.length = w.length;
                w.response_end = w.length;
            }
            w.ready = true;
            w.state.1.notify_all();
        } else if !w.ready {
            if let Some((name, value)) = line.split_once(':') {
                let value = value.trim();
                if name.eq_ignore_ascii_case("content-length") {
                    let length = value.parse::<u64>().ok();
                    w.bad_headers |=
                        length.is_none() || w.length.is_some_and(|old| Some(old) != length);
                    w.length = length;
                } else if name.eq_ignore_ascii_case("content-range") {
                    let range = response_range(value);
                    w.bad_headers |= range.is_none() || w.content_range.is_some();
                    w.content_range = range;
                } else if name.eq_ignore_ascii_case("content-encoding") {
                    w.encoded |= !value.eq_ignore_ascii_case("identity");
                } else {
                    w.validators.record(name, value);
                }
            }
        }
        len
    }
    unsafe extern "C" fn progress(user: *mut c_void, _: i64, _: i64, _: i64, _: i64) -> i32 {
        let w = &mut *user.cast::<Writer>();
        if w.stop.load(Ordering::Acquire) {
            return 1;
        }
        // The body callback refreshes this clock after returning from
        // intentional backpressure; libcurl's low-speed timer cannot make
        // that distinction.
        if w.last_activity.elapsed() >= Duration::from_secs(30) {
            w.stalled = true;
            return 1;
        }
        0
    }
    let protected_admission = admission == Admission::Peek
        && CString::new(source.as_str()).ok().is_none_or(|url| !stateless_hls_url(&url));
    let mut writer = Writer {
        cache: cache.clone(),
        state: state.clone(),
        stop: stop.clone(),
        status: 0,
        length: None,
        validators: ResponseValidators::default(),
        content_range: None,
        encoded: false,
        bad_headers: false,
        header_block_complete: false,
        started: false,
        resume_from: None,
        response_end: None,
        original_validator: None,
        original_url: None,
        seek_entity: Arc::clone(&seek_entity),
        handle: 0,
        last_activity: std::time::Instant::now(),
        stalled: false,
        ready: false,
        read_ahead: cache.read_ahead(),
        track_adaptive: admission == Admission::Peek,
        protected_admission,
    };
    let begin = Box::new(move || {
        let result: Result<(), String> = (|| {
            // A reconnect belongs to the same admitted transfer, including
            // its private cookie engine. Do not share that jar with separate
            // range workers or other playlist items.
            let mut headers = CurlHeaders(std::ptr::null_mut());
            let h = Curl::new_media(&source)?;
            unsafe {
                curl_easy_setopt(
                    h.0,
                    20011,
                    write as unsafe extern "C" fn(*const u8, usize, usize, *mut c_void) -> usize,
                );
                curl_easy_setopt(h.0, 10001, (&mut writer as *mut Writer).cast::<c_void>());
                curl_easy_setopt(
                    h.0,
                    20079,
                    receive_headers as unsafe extern "C" fn(*const u8, usize, usize, *mut c_void) -> usize,
                );
                curl_easy_setopt(h.0, 10029, (&mut writer as *mut Writer).cast::<c_void>());
                curl_easy_setopt(
                    h.0,
                    20219,
                    progress as unsafe extern "C" fn(*mut c_void, i64, i64, i64, i64) -> i32,
                );
                curl_easy_setopt(h.0, 10057, (&mut writer as *mut Writer).cast::<c_void>());
            }
            h.long(43, 0);
            let mut consecutive_no_progress = 0u32;
            loop {
                if writer.stop.load(Ordering::Acquire) {
                    break;
                }
                let attempt_frontier = writer.state.0.lock().unwrap().frontier;
                if let Some(offset) = writer.resume_from {
                    if headers.0.is_null() {
                        let etag = writer.original_validator.as_ref().ok_or("Missing strong validator")?;
                        let entry = CString::new(format!("If-Range: {}", etag.value())).map_err(|e| e.to_string())?;
                        headers.0 = unsafe { curl_slist_append(std::ptr::null_mut(), entry.as_ptr()) };
                    }
                    let range = CString::new(format!("{offset}-")).map_err(|e| e.to_string())?;
                    if headers.0.is_null()
                        || unsafe {
                            curl_easy_setopt(h.0, 10007, range.as_ptr()) != 0
                                || curl_easy_setopt(h.0, 10023, headers.0) != 0
                        }
                    {
                        return Err("Cannot authorize range resume".into());
                    }
                }
                writer.ready = false;
                writer.response_end = None;
                writer.status = 0;
                writer.length=None;
                writer.validators=ResponseValidators::default();
                writer.content_range=None;
                writer.encoded=false;
                writer.bad_headers=false;
                writer.header_block_complete=false;
                writer.handle = h.0 as usize;
                writer.last_activity = std::time::Instant::now();
                writer.stalled = false;
                let result = h.perform();
                writer.handle = 0;
                let state = writer.state.0.lock().unwrap();
                if result == 0
                    && writer.ready
                    && state.length.is_none_or(|total| total == state.frontier)
                {
                    return Ok(());
                }
                let offset = state.frontier;
                // libcurl can report CURLE_OK when the connection
                // ends after a 200/206 status line but before its header
                // terminator (notably without Content-Length). This is
                // neither admission nor a complete successful transfer.
                // Only this exact incomplete compatible block may join
                // the ordinary bounded reconnect policy; a completed
                // redirect, malformed header, or changed identity cannot.
                let incomplete_compatible=!writer.ready&&!writer.header_block_complete
                    && !writer.bad_headers&&!writer.encoded
                    && match writer.resume_from {
                        None=>writer.status==200&&writer.content_range.is_none(),
                        Some(start)=>writer.status==206&&offset==start&&attempt_frontier==start
                            && state.length.zip(writer.original_validator.as_ref()).is_some_and(|(total,validator)|{
                                total.checked_sub(1).is_some_and(|last|start<=last
                                    && partial_range_compatible(writer.content_range,writer.length,(start,last,total),
                                        &writer.validators,validator))
                            }),
                    };
                let network_failure=transient_media_network_error(result,writer.stalled);
                // Once a range is requested, a disconnected partial
                // response that already contradicted the validator or
                // interval is not transient merely because curl reports
                // CURLE_PARTIAL_FILE/RECV_ERROR. Existing informative or
                // followed redirect statuses remain pre-admission.
                let retryable_network_failure=network_failure&&(writer.ready||writer.resume_from.is_none()
                    || matches!(writer.status,0|100|102|103|301|302|303|307|308)
                    || incomplete_compatible);
                let transient=retryable_network_failure||result==0&&incomplete_compatible;
                // A failed connection before *any* admitted final headers
                // or representation bytes may retry the original GET.
                // No decoder-visible length, cache frontier or seek
                // identity has been published. This cannot authorize a
                // replay of admitted (even bodyless/unvalidated) headers.
                // A complete pre-admission 408 or 5xx is an HTTP-returned
                // error or the explicit header callback refusal, not a
                // failed media write. Match direct HTTP's bounded recovery:
                // only a proven final error status, before any entity,
                // can retry the original GET. An encoded error page is
                // irrelevant because its body is never admitted.
                // A timed-out GET can also occur after a seek or a cut.
                // Retry the same If-Range and offset without admitting the
                // error body. A partial status line is never sufficient.
                let http_retry=matches!(result,22|23) && writer.header_block_complete
                    && matches!(writer.status,408|500..=599)
                    && !writer.bad_headers && writer.content_range.is_none();
                let initial_retry=(transient && preadmission_retry_status(writer.status)
                    && !writer.encoded || http_retry)
                    && !writer.started && !writer.ready
                    && !writer.bad_headers && writer.content_range.is_none()
                    && writer.resume_from.is_none()
                    && writer.original_validator.is_none() && writer.original_url.is_none()
                    && writer.seek_entity.get().is_none()
                    && state.length.is_none() && offset==0 && attempt_frontier==0;
                let completed_segment = result == 0
                    && writer.ready
                    && writer.resume_from.is_some()
                    && writer.response_end == Some(offset)
                    && offset > attempt_frontier;
                if state.identity_refused || writer.cache.reclaimed() || writer.stop.load(Ordering::Acquire) {
                    break;
                }
                if !initial_retry {
                    // Once admitted, only the same identified representation
                    // may continue from the committed frontier.
                    let Some(total)=state.length else{break;};
                    if !(completed_segment||transient||writer.resume_from.is_some()&&((500..600).contains(&writer.status)||http_retry))
                        || (!writer.ready&&writer.resume_from.is_none())
                        || writer.original_validator.is_none()
                        // A complete, strongly identified 200 header can authorize an
                        // exact Range from zero when the network failed before body bytes.
                        || offset>=total
                    {
                        break;
                    }
                }
                // Bound consecutive unsuccessful attempts, not the total
                // number of network interruptions in an hours-long stream.
                // Only bytes committed under the admitted entity advance the
                // frontier; empty/503 attempts never renew the budget.
                if offset > attempt_frontier {
                    consecutive_no_progress = 0;
                } else {
                    consecutive_no_progress += 1;
                    if consecutive_no_progress >= 3 {
                        break;
                    }
                }
                drop(state);
                if !initial_retry { writer.resume_from = Some(offset); }
                // A complete, advancing response is not a transport error.
                // Reuse this handle/session immediately for the next segment
                // (no backoff or transient retrying indicator).
                if completed_segment {
                    continue;
                }
                writer.state.0.lock().unwrap().retrying=true;
                let delay = Duration::from_millis(120u64 << consecutive_no_progress);
                let guard = writer.state.0.lock().unwrap();
                drop(writer.state.1.wait_timeout_while(guard, delay, |_| {
                    !writer.stop.load(Ordering::Acquire)
                }).unwrap());
            }
            Err("download failed".into())
        })();
        let mut s = writer.state.0.lock().unwrap();
        s.done = true;
        s.retrying=false;
        s.failed = result.is_err();
        writer.state.1.notify_all();
    });
    let id = cache.id();
    let endpoint = Arc::new(CacheEndpoint {
        state,
        stop,
        cache,
        file: None,
        _file_lease: None,
        seek_entity,
        seek_generation: AtomicU64::new(0),
        range_unsupported: AtomicBool::new(false),
        cold_refused: AtomicBool::new(false),
        relay_slot: Mutex::new(()),
        readers: AtomicUsize::new(0),
        begin: Mutex::new(Some(begin)),
    });
    hub.routes
        .lock()
        .unwrap()
        .insert(id, Arc::downgrade(&endpoint));
    Ok(Progressive {
        url: format!("http://{}/media/{id}", hub.address),
        endpoint,
        admitted_hls: false,
    })
}

use std::{
    collections::HashMap,
    net::{SocketAddr, TcpStream},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex, OnceLock, Weak,
    },
};
type CacheRoutes = Mutex<HashMap<u64, Weak<CacheEndpoint>>>;
struct CacheEndpoint {
    state: Arc<CacheState>,
    stop: Arc<AtomicBool>,
    cache: Arc<ByteCache>,
    file: Option<std::fs::File>,
    _file_lease: Option<Arc<dyn Send + Sync>>,
    seek_entity: Arc<OnceLock<SeekEntity>>,
    seek_generation: AtomicU64,
    range_unsupported: AtomicBool,
    cold_refused: AtomicBool,
    relay_slot: Mutex<()>,
    readers: AtomicUsize,
    begin: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}
impl CacheEndpoint {
    fn admit(&self, s: &mut Transfer, head: bool) {
        if s.admitted { return; }
        s.admitted = true;
        s.header_prefetch = head;
        if let Some(begin) = self.begin.lock().unwrap().take() {
            if std::thread::Builder::new().name("myvid-origin".into()).spawn(begin).is_err() {
                s.done = true;
                s.failed = true;
            }
        }
    }

    fn unavailable_unverified_cut(&self, pos:u64, frontier:u64, identity_refused:bool)->bool {
        self.file.is_none()
            && (self.seek_entity.get().is_none() || self.range_unsupported.load(Ordering::Acquire) || identity_refused)
            && (pos>frontier.saturating_add(DIRECT_GAP) || pos<frontier)
            && !self.cache.has_byte(pos)
    }
    fn read(&self, offset: u64, bytes: &mut [u8]) -> std::io::Result<usize> {
        let Some(file) = &self.file else {
            return Ok(self.cache.read(offset, bytes));
        };
        use std::os::unix::fs::FileExt;
        let state = self.state.0.lock().unwrap();
        if state.failed {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let n = bytes
            .len()
            .min(state.frontier.saturating_sub(offset) as usize);
        drop(state);
        if n == 0 {
            return Ok(0);
        }
        let actual = file.read_at(&mut bytes[..n], offset)?;
        if actual == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        Ok(actual)
    }
}
struct CacheHub {
    address: SocketAddr,
    routes: Arc<CacheRoutes>,
}
struct ReaderSlot<'a>(&'a AtomicUsize);
impl<'a> ReaderSlot<'a> {
    fn claim(count: &'a AtomicUsize, limit: usize) -> Option<Self> {
        if count.fetch_add(1, Ordering::AcqRel) >= limit {
            count.fetch_sub(1, Ordering::Release);
            return None;
        }
        Some(Self(count))
    }
}
impl Drop for ReaderSlot<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

static HUB: OnceLock<Result<CacheHub, String>> = OnceLock::new();

fn registered_cache_route(path:&str)->Option<(&'static CacheHub,u64)> {
    let hub=HUB.get()?.as_ref().ok()?;
    let (authority,id)=path.strip_prefix("http://")?.split_once("/media/")?;
    if authority.parse::<SocketAddr>().ok()!=Some(hub.address)
        || id.is_empty() || !id.bytes().all(|b|b.is_ascii_digit())
        || id.starts_with('0') {return None;}
    Some((hub,id.parse().ok()?))
}
fn live_cache_route(path:&str)->Option<Arc<CacheEndpoint>> {
    let (hub,id)=registered_cache_route(path)?;
    let route=hub.routes.lock().ok()?.get(&id)?.upgrade()?;
    (!route.stop.load(Ordering::Acquire)&&route.file.is_none()).then_some(route)
}
/// A known demux index cut can be refused before disturbing the current
/// packet position/decoder. Never infer a byte cut from an average bitrate.
pub(crate) fn unavailable_unverified_cut(path:&str,pos:u64)->bool {
    let Some(ep)=live_cache_route(path) else{return false;};
    let Ok(state)=ep.state.0.lock() else{return false;};
    !state.failed&&ep.unavailable_unverified_cut(pos,state.frontier,state.identity_refused)
}
/// Set the selected playlist RAM route before opening it (or clear the
/// active route for a placeholder/local file). The pool itself observes
/// pressure, not an arbitrary timer or a forced network restart.
pub(crate) fn select_playback_cache(path:Option<&str>)->bool {
    // Playlist updates are exceptionally infrequent, unlike cache reads.
    // Serialize only selection and use the existing state -> pool order
    // to park and invalidate a former reader against late HTTP admission.
    static SELECTION:Mutex<()>=Mutex::new(());
    let _selection=SELECTION.lock().unwrap();
    let route=path.and_then(live_cache_route);
    let next=route.as_ref().map(|route|route.cache.id());
    let previous=ByteCache::active_playback().filter(|id|Some(*id)!=next)
        .and_then(|id|HUB.get().and_then(|hub|hub.as_ref().ok())
            .and_then(|hub|hub.routes.lock().ok()?.get(&id)?.upgrade()));
    if let Some(previous)=previous {
        // The retained origin is intentionally parked, not cancelled. Its
        // former demuxer reader must leave even if no more bytes arrive.
        // Invalidate before publishing the parked cursor; while holding
        // transfer state no late reader can change generation in between.
        let mut state=previous.state.0.lock().unwrap();
        state.selection_epoch=state.selection_epoch.wrapping_add(1);
        let generation=previous.seek_generation.fetch_add(1,Ordering::AcqRel).wrapping_add(1);
        previous.cache.retire_reader(generation);
        let (reclaimed,_)=ByteCache::select_playback(route.as_ref().map(|route|route.cache.as_ref()));
        previous.state.1.notify_all();
        reclaimed
    }else{
        ByteCache::select_playback(route.as_ref().map(|route|route.cache.as_ref())).0
    }
}
// A registered local route is still the sole owner of the admitted bytes.
pub(crate) fn admitted_hls_origin(path: &str) -> Option<CString> {
    let endpoint = live_cache_route(path)?;
    let origin = endpoint.state.0.lock().ok()?.adaptive_origin.clone();
    origin
}
// The local reader can deliver its last known byte just before libcurl
// reports transfer completion. Do not open a child until the root is
// wholly verified and no later scoped-auth header/trailer was observed.
pub(crate) fn admitted_hls_complete(path: &str, cancel: impl Fn() -> bool) -> bool {
    let Some(endpoint) = live_cache_route(path) else { return false; };
    let mut state = endpoint.state.0.lock().unwrap();
    loop {
        if cancel() || endpoint.stop.load(Ordering::Acquire) || state.adaptive_origin.is_none()
            || state.adaptive_protected || state.failed { return false; }
        if state.done { return true; }
        state = endpoint.state.1.wait_timeout(state, std::time::Duration::from_millis(50)).unwrap().0;
    }
}
// Use the actual bounded cache allocator and normal selected-route park
// rules in the private controller pressure test. No state flags are forged,
// no origin is opened, and only the owned 16 MiB test pool is filled.
#[cfg(test)]
pub(crate) fn test_reclaim_parked_hls(path:&str)->bool{
    assert_eq!(std::env::var("MYVID_COMPRESSED_CACHE_MIB").as_deref(),Ok("16"));
    let old=live_cache_route(path).expect("admitted HLS route");
    assert!(old.state.0.lock().unwrap().adaptive_origin.is_some());
    assert!(old.cache.parked_or_reclaimed()&&!old.cache.reclaimed());
    let filler=progressive_ram("http://127.0.0.1:9/myvid-fixture-never-opened".into()).unwrap();
    assert!(!select_playback_cache(Some(&filler.url)));
    let page=[0u8;64*1024];
    for i in 0..16*1024*1024/page.len(){
        assert!(filler.endpoint.cache.write_sequential((i*page.len()) as u64,&page,&filler.endpoint.stop));
    }
    let reclaimed=old.cache.reclaimed()&&!old.cache.has_byte(0);
    drop(filler);
    select_playback_cache(None);
    reclaimed
}
pub(crate) fn is_ram_cache_route(path:&str)->bool {
    live_cache_route(path).is_some()
}
pub(crate) fn take_cold_range_refusal(path:&str)->bool {
    live_cache_route(path).is_some_and(|ep|ep.cold_refused.swap(false,Ordering::AcqRel))
}
/// Only our registered, admitted, finite ETag-backed RAM representation.
/// No locks are waited on, and looking up a route never starts the hub.
pub(crate) fn verified_progressive_seek(path: &str) -> bool {
    let Some((hub,id))=registered_cache_route(path) else{return false;};
    let endpoint = hub.routes.try_lock().ok()
        .and_then(|routes| routes.get(&id).and_then(Weak::upgrade));
    let Some(ep) = endpoint else { return false; };
    let Some(entity) = ep.seek_entity.get() else { return false; };
    if ep.file.is_some() || ep.stop.load(Ordering::Acquire)
        || ep.range_unsupported.load(Ordering::Acquire)
        || !matches!(&entity.validator, RangeValidator::Tag(tag) if strong_tag(tag)) {
        return false;
    }
    ep.state.0.try_lock().is_ok_and(|s| s.admitted && entity.length > 0
        && s.length == Some(entity.length) && !s.failed && !s.identity_refused
        && !s.retrying && !matches!(s.range_health, RangeHealth::Retrying | RangeHealth::Failed))
}

fn cache_hub() -> Result<&'static CacheHub, String> {
    use std::{net::TcpListener, time::Duration};
    HUB.get_or_init(|| {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        let address = listener.local_addr().map_err(|e| e.to_string())?;
        let routes = Arc::new(Mutex::new(HashMap::new()));
        let clients = routes.clone();
        std::thread::Builder::new()
            .name("myvid-loopback".into())
            .spawn(move || {
                static READERS: AtomicUsize = AtomicUsize::new(0);
                loop {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let Some(slot) = ReaderSlot::claim(&READERS, 32) else {
                                continue;
                            };
                            let clients = clients.clone();
                            let _ = std::thread::Builder::new()
                                .name("myvid-loopback-read".into())
                                .spawn(move || {
                                    let _slot = slot;
                                    serve_cached_reader(stream, &clients);
                                });
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(10)),
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(CacheHub { address, routes })
    })
    .as_ref()
    .map_err(Clone::clone)
}

// A timeout is only backpressure, not a failed representation. Keep
// advancing the exact bytes already accepted by the loopback socket.
// std::io::Write::write_all handles successful short writes; this adapter
// only waits through transient interruption while the reader still owns
// its generation. BrokenPipe/Reset and cancellation stop promptly.
#[cfg(test)]
static LOCAL_WRITE_TIMEOUTS:AtomicU64=AtomicU64::new(0);
#[cfg(test)]
type ReaderAdmissionGate=(u64,std::sync::mpsc::Sender<()>,std::sync::mpsc::Receiver<()>);
#[cfg(test)]
static READER_ADMISSION_GATE:Mutex<Option<ReaderAdmissionGate>>=Mutex::new(None);
#[cfg(test)]
fn reader_admission_gate(id:u64){
    let gate={
        let mut g=READER_ADMISSION_GATE.lock().unwrap();
        if g.as_ref().is_some_and(|(target,_,_)|*target==id){g.take()}else{None}
    };
    if let Some((_,ready,go))=gate{
        ready.send(()).unwrap();
        go.recv_timeout(std::time::Duration::from_secs(6)).unwrap();
    }
}
struct CurrentWriter<'a,F>{stream:&'a mut TcpStream,current:&'a F}
impl<F:Fn()->bool> Write for CurrentWriter<'_,F>{
    fn write(&mut self,bytes:&[u8])->std::io::Result<usize>{
        use std::io::ErrorKind::*;
        while (self.current)(){
            match self.stream.write(bytes){
                Err(e) if matches!(e.kind(),WouldBlock|TimedOut|Interrupted)=>{
                    #[cfg(test)]
                    if matches!(e.kind(),WouldBlock|TimedOut){LOCAL_WRITE_TIMEOUTS.fetch_add(1,Ordering::Relaxed);}
                    continue
                },
                result=>return result,
            }
        }
        Err(std::io::Error::from(BrokenPipe))
    }
    fn flush(&mut self)->std::io::Result<()>{self.stream.flush()}
}
fn serve_cached_reader(mut stream: TcpStream, routes: &CacheRoutes) {
    use std::{io::Read, time::Duration};
    let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
    let mut request_bytes = Vec::new();
    let mut buffer = [0u8; 1024];
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while request_bytes.len() < 16384 && std::time::Instant::now() < deadline {
        let Ok(n) = stream.read(&mut buffer) else {
            return;
        };
        if n == 0 {
            return;
        }
        if request_bytes.len() + n > 16384 {
            return;
        }
        // A split terminator can start up to three bytes before this read.
        let scan_from = request_bytes.len().saturating_sub(3);
        request_bytes.extend_from_slice(&buffer[..n]);
        if request_bytes[scan_from..].windows(4).any(|bytes| bytes == b"\r\n\r\n") {
            break;
        }
    }
    let Ok(request) = std::str::from_utf8(&request_bytes) else {
        return;
    };
    let Some((headers, _)) = request.split_once("\r\n\r\n") else {
        return;
    };
    let mut lines = headers.split("\r\n");
    let mut method = lines.next().unwrap_or("").split_whitespace();
    let verb = method.next();
    let head = verb == Some("HEAD");
    if !(head || verb == Some("GET")) {
        return;
    }
    let Some(id) = method
        .next()
        .and_then(|path| path.strip_prefix("/media/"))
        .and_then(|id| id.parse::<u64>().ok())
    else {
        return;
    };
    let Some(endpoint) = routes.lock().unwrap().get(&id).and_then(Weak::upgrade) else {
        return;
    };
    let Some(_reader_slot) = ReaderSlot::claim(&endpoint.readers, 8) else {
        return;
    };
    let CacheEndpoint {
        state,
        stop,
        seek_entity,
        seek_generation,
        range_unsupported,
        relay_slot,
        cache,
        file,
        ..
    } = endpoint.as_ref();
    if stop.load(Ordering::Acquire) {
        return;
    }
    let parked_status=||if file.is_none(){cache.unavailable_reader_status()}else{None};
    let reject=|stream:&mut TcpStream,status:&str| {
        let _=write!(stream,"HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    };
    if let Some(status)=parked_status(){reject(&mut stream,status);return;}
    let chunk_capable = method.next() == Some("HTTP/1.1");
    let raw_range = lines
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("range"))
        .map(|(_, v)| v.trim());
    let range = raw_range.map(parse_range).transpose();
    drop(request_bytes);
    let mut s = state.0.lock().unwrap();
    // Selection can race a late request after its initial status check.
    if let Some(status)=parked_status(){drop(s);reject(&mut stream,status);return;}
    let admitted_epoch=s.selection_epoch;
    let admission_status=|state:&Transfer|parked_status().or_else(||
        (state.selection_epoch!=admitted_epoch).then_some("409 Conflict"));
    match s.admission {
        Admission::Peek | Admission::Archive { .. } => {
            // These sources have no public decoder consumer until the
            // classifier decides. An archive must have only one reader.
            drop(s);
            let _ = stream.write_all(b"HTTP/1.1 409 Conflict\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            return;
        }
        Admission::PeekedMedia => {
            s.admission = Admission::Playback;
            s.header_prefetch = head;
            state.1.notify_all();
        }
        Admission::Playback => {}
    }
    endpoint.admit(&mut s, head);
    while s.length.is_none() && s.frontier == 0 && !s.done && !stop.load(Ordering::Acquire) {
        if let Some(status)=admission_status(&s){drop(s);reject(&mut stream,status);return;}
        s = state
            .1
            .wait_timeout(s, Duration::from_millis(100))
            .unwrap()
            .0;
    }
    if let Some(status)=admission_status(&s){drop(s);reject(&mut stream,status);return;}
    let total = s.length.or(if s.done && !s.failed {
        Some(s.frontier)
    } else {
        None
    });
    if stop.load(Ordering::Acquire) {
        return;
    }
    drop(s);
    #[cfg(test)]
    reader_admission_gate(id);
    let partial = range.as_ref().is_ok_and(|r| r.is_some()) && total.is_some();
    let bounds = match (range, total) {
        (Ok(Some(range)), Some(n)) => range.resolve(n),
        (Ok(Some(ByteRange::From(0, None))), None) | (Ok(None), _) => {
            Some((0, total.and_then(|n| n.checked_sub(1))))
        }
        _ => None,
    };
    let Some((start, end)) = bounds else {
        let _ = write!(stream,"HTTP/1.1 416 Range Not Satisfiable\r\n{}Content-Length: 0\r\nConnection: close\r\n\r\n",
                        total.map(|n| format!("Content-Range: bytes */{n}\r\n")).unwrap_or_default());
        return;
    };
    let mut response = format!(
        "HTTP/1.1 {}\r\nConnection: close\r\n",
        if partial {
            "206 Partial Content"
        } else {
            "200 OK"
        }
    );
    if let Some(n) = total {
        response.push_str("Accept-Ranges: bytes\r\n");
        if partial {
            response.push_str(&format!(
                "Content-Range: bytes {}-{}/{}\r\n",
                start,
                end.unwrap(),
                n
            ));
        }
    }
    let chunked = total.is_none() && chunk_capable;
    if chunked {
        response.push_str("Transfer-Encoding: chunked\r\n");
    } else if total == Some(0) {
        response.push_str("Content-Length: 0\r\n");
    }
    if let Some(e) = end {
        if e < start {
            return;
        }
        response.push_str(&format!("Content-Length: {}\r\n", e - start + 1));
    }
    response.push_str("\r\n");
    let (generation, frontier, done, failed) = {
        let mut s = state.0.lock().unwrap();
        // A rapid park -> reselect can clear parked before this old GET
        // reaches admission. Its original epoch must still match. Never
        // publish a stale cold refusal or mutate the new reader's pins.
        if let Some(status)=admission_status(&s){drop(s);reject(&mut stream,status);return;}
        // The origin or a range worker may have changed the frontier or
        // identity policy since framing the response. Decide from the
        // same transfer snapshot that admits the reader generation.
        let (frontier, done, failed) = (s.frontier, s.done, s.failed);
        // An unvalidated cold random range cannot safely attach to this
        // representation. Matroska probes distant Chapters during open and
        // deferred Cues during seek; scanning across the gap evicts the same
        // origin's unread prefix, causes long stalls and can break normal
        // playback. Refuse before generation/cursor mutation so FFmpeg retains
        // its old connection. Cached/nearby sequential reads and validated
        // sparse ranges remain available, without a second unverified GET.
        // A HEAD-only prefetch has no primary reader to lose. Preserve the
        // bounded first tail read when the remaining finite body is small.
        // Actual demuxer probes follow its first GET and cannot use this path.
        let prefetched_tail=s.header_prefetch&&seek_generation.load(Ordering::Acquire)==0
            && frontier>0 && start>=frontier
            && total.is_some_and(|n|n.saturating_sub(frontier)<=cache.read_ahead().min(CACHE_READ_AHEAD));
        let unavailable=!head&&!failed&&endpoint.unavailable_unverified_cut(start,frontier,s.identity_refused);
        if unavailable&&!prefetched_tail {
            endpoint.cold_refused.store(true,Ordering::Release);
            drop(s);reject(&mut stream,"409 Conflict");return;
        }
        let generation = if head {seek_generation.load(Ordering::Acquire)}else{
        let generation = if unavailable {
            // Exactly one first reader may use the header-prefetch exception.
            if seek_generation.compare_exchange(0,1,Ordering::AcqRel,Ordering::Acquire).is_err(){
                drop(s);
                endpoint.cold_refused.store(true,Ordering::Release);
                let _=stream.write_all(b"HTTP/1.1 409 Conflict\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                return;
            }
            1
        } else {
            seek_generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
        };
        // Range health describes this reader, not a stale failed or
        // cancelled relay. The original sequential failure and identity
        // refusal remain separately sticky until genuinely recovered.
        s.range_health = RangeHealth::Idle;
        if file.is_none(){cache.begin_read(generation,start);}
        state.1.notify_all();
        generation
        };
        (generation, frontier, done, failed)
    };
    let current =
        || !stop.load(Ordering::Acquire) && seek_generation.load(Ordering::Acquire) == generation;
    let relay = |pos, end, stream: &mut std::net::TcpStream, header: &str| {
        if state.0.lock().unwrap().identity_refused {
            return RandomRead::Sequential;
        }
        if let Some((entity, end)) = seek_entity.get().zip(end) {
            if range_unsupported.load(Ordering::Acquire) {
                return RandomRead::Sequential;
            }
            let _relay = loop {
                if !current() {
                    return RandomRead::Finished;
                }
                if let Ok(slot) = relay_slot.try_lock() {
                    break slot;
                }
                std::thread::sleep(Duration::from_millis(5));
            };
            if !current() {
                return RandomRead::Finished;
            }
            if !range_unsupported.load(Ordering::Acquire) {
                let missing=cache.contiguous_end(pos);
                return relay_random_range(
                    entity,
                    pos,
                    missing,
                    end,
                    stream,
                    header,
                    &stop,
                    &seek_generation,
                    generation,
                    &range_unsupported,
                    &cache,
                    state,
                );
            }
        }
        RandomRead::Sequential
    };
    let mut pos = start;
    let mut buf = [0u8; IO_BLOCK];
    if failed
        && (file.is_some() || seek_entity.get().is_none() && end.is_none_or(|e| e >= frontier))
    {
        let _ = stream.write_all(
            b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        return;
    }
    let refill_needed=|pos:u64,frontier:u64,failed:bool| {
        if file.is_some()||seek_entity.get().is_none()||range_unsupported.load(Ordering::Acquire)||end.is_none(){return false;}
        let missing=cache.contiguous_end(pos);
        let target=seek_entity.get().unwrap().length.saturating_sub(1).min(pos.saturating_add(cache.read_ahead()));
        // Do not reopen an origin for a few cached lookahead bytes: one
        // MiB of hysteresis amortizes socket churn without waiting for EOF.
        let deficit=target.saturating_add(1).saturating_sub(missing);
        missing<=target&&(missing==pos||deficit>=1024*1024)&&
            (missing<frontier||pos>frontier.saturating_add(DIRECT_GAP)||failed)
    };
    if !head&&refill_needed(start,frontier,failed)&&matches!(relay(start,end,&mut stream,&response),RandomRead::Finished){return;}
    if !head && total != Some(0) && endpoint.read(start, &mut buf[..1]).unwrap_or(0) == 0 {
        let evicted = start < frontier;
        if evicted || failed || start > frontier.saturating_add(DIRECT_GAP) {
            if matches!(
                relay(start, end, &mut stream, &response),
                RandomRead::Finished
            ) {
                return;
            }
        }
        if evicted || failed || done {
            let status = if evicted && !failed {
                "410 Gone"
            } else {
                "502 Bad Gateway"
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            return;
        }
    }
    if (CurrentWriter{stream:&mut stream,current:&current}).write_all(response.as_bytes()).is_err() || head || total == Some(0) {
        return;
    }
    let mut next_prefill_check=pos.saturating_add(1024*1024);
    while current() && end.is_none_or(|e| pos <= e) {
        // A warm seek may begin with an already full window but no active
        // range producer. Re-evaluate as the consumer advances rather than
        // waiting for its first cache miss. One lookup per MiB is enough.
        if pos>=next_prefill_check {
            next_prefill_check=pos.saturating_add(1024*1024);
            let (frontier,failed)={let s=state.0.lock().unwrap();(s.frontier,s.failed)};
            if refill_needed(pos,frontier,failed)&&matches!(relay(pos,end,&mut stream,""),RandomRead::Finished){return;}
        }
        let limit = end.map_or(buf.len(), |e| (e - pos + 1).min(buf.len() as u64) as usize);
        let Ok(len) = endpoint.read(pos, &mut buf[..limit]) else {
            return;
        };
        if len == 0 {
            let mut s = state.0.lock().unwrap();
            if !current(){return;}
            // Re-read after a new sequential publication raced the
            // first lookup; only a positively missing old byte
            // can be treated as an eviction.
            if s.frontier > pos
                && (file.is_some() && !s.failed || cache.read(pos, &mut buf[..1]) != 0)
            {
                drop(s);
                continue;
            }
            if s.frontier > pos || s.failed {
                drop(s);
                let _ = relay(pos, end, &mut stream, "");
                return;
            }
            if pos > s.frontier.saturating_add(DIRECT_GAP)
                && seek_entity.get().is_some()
                && !range_unsupported.load(Ordering::Acquire)
                && !s.identity_refused
            {
                // A warm sparse seek may consume its cached bytes first.
                // Continue from that exact range boundary, not the distant
                // original prefix, after the local window is exhausted.
                drop(s);
                if matches!(relay(pos, end, &mut stream, ""), RandomRead::Finished) {
                    return;
                }
                s = state.0.lock().unwrap();
            }
            if s.done {
                if chunked && !s.failed && current() {
                    drop(s);
                    let _ = (CurrentWriter{stream:&mut stream,current:&current}).write_all(b"0\r\n\r\n");
                }
                return;
            }
            if file.is_none() {
                cache.sequential_waiting(generation, pos);
            }
            if pos > s.demand {
                if file.is_some() || cache.sequential_demand(generation, pos) {
                    s.demand = pos;
                    state.1.notify_all();
                }
            }
            drop(state.1.wait_timeout(s, Duration::from_millis(100)).unwrap());
            continue;
        }
        {
            let mut writer=CurrentWriter{stream:&mut stream,current:&current};
            if (chunked && write!(writer,"{len:x}\r\n").is_err())
                || writer.write_all(&buf[..len]).is_err()
                || (chunked && writer.write_all(b"\r\n").is_err())
            {break;}
        }
        pos += len as u64;
        let mut s = state.0.lock().unwrap();
        if !current(){return;}
        // Consuming a far sparse range must not make the original
        // sequential producer download all skipped bytes.
        let sequential = pos <= s.frontier && pos > s.demand;
        let current = file.is_some() || cache.deliver_and_demand(generation, pos, sequential);
        if current {
            if sequential{s.demand=pos;}
            if sequential||(s.writer_waiting&&pos<=s.demand){state.1.notify_all();}
        }
    }
}
