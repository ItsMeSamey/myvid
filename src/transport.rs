// Native ZIP extraction, with bounded streaming reads and no scripting runtime.
use std::{
    ffi::{c_char, c_void, CStr, CString},
    io::Write,
    path::{Path, PathBuf},
};
#[link(name = "archive")]
extern "C" {
    fn archive_read_new() -> *mut c_void;
    fn archive_read_support_format_zip(a: *mut c_void) -> i32;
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

pub fn extract(path: &Path, dir: &Path, depth: u8) -> Result<Vec<(String, PathBuf)>, String> {
    extract_cancelled(path, dir, depth, &std::sync::atomic::AtomicBool::new(false))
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
) -> Result<Vec<(String, PathBuf)>, String> {
    use std::sync::atomic::Ordering;
    if cancelled.load(Ordering::Acquire) {
        return Err("ZIP extraction cancelled".into());
    }
    if depth > 8 {
        return Err("ZIP nesting exceeds 8".into());
    }
    let name = CString::new(path.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
    let a = new_archive()?;
    if unsafe { archive_read_open_filename(a.0, name.as_ptr(), IO_BLOCK) } != 0 {
        return Err("cannot open ZIP".into());
    }
    extract_entries(&a, dir, depth, cancelled, budget, buffer, on_entry)
}

fn new_archive() -> Result<Archive, String> {
    let a = Archive(unsafe { archive_read_new() });
    if a.0.is_null() {
        return Err("archive allocation failed".into());
    }
    if unsafe { archive_read_support_format_zip(a.0) } != 0 {
        return Err("ZIP support unavailable".into());
    }
    Ok(a)
}

fn extract_entries(
    a: &Archive,
    dir: &Path,
    depth: u8,
    cancelled: &std::sync::atomic::AtomicBool,
    budget: &mut ZipBudget,
    buffer: &mut [u8; IO_BLOCK],
    on_entry: &mut dyn FnMut(&str, &Path) -> Result<(), String>,
) -> Result<Vec<(String, PathBuf)>, String> {
    use std::sync::atomic::Ordering;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut result = Vec::new();
    let mut index = 0;
    loop {
        if cancelled.load(Ordering::Acquire) {
            return Err("ZIP extraction cancelled".into());
        }
        let mut entry = std::ptr::null_mut();
        let status = unsafe { archive_read_next_header(a.0, &mut entry) };
        if status == 1 {
            break;
        }
        if status != 0 {
            return Err("invalid ZIP header".into());
        }
        budget.entries = budget
            .entries
            .checked_sub(1)
            .ok_or("ZIP entry count exceeds limit")?;
        if unsafe { archive_entry_filetype(entry) } != 0o100000 {
            continue;
        }
        let raw = unsafe { archive_entry_pathname(entry) };
        if raw.is_null() {
            continue;
        }
        let raw = unsafe { CStr::from_ptr(raw) };
        if raw.to_bytes().len() > ZIP_NAME_BYTES {
            return Err("ZIP entry name exceeds limit".into());
        }
        let name = raw.to_string_lossy();
        let Some((_, ext)) = name.rsplit_once('.') else {
            continue;
        };
        let ext = ext.to_ascii_lowercase();
        if !matches!(
            ext.as_str(),
            "zip"
                | "mkv"
                | "mp4"
                | "webm"
                | "avi"
                | "mov"
                | "m4v"
                | "ts"
                | "mpg"
                | "mpeg"
                | "mp3"
                | "flac"
                | "m4a"
                | "ogg"
                | "wav"
                | "wmv"
                | "vob"
                | "srt"
                | "ass"
                | "ssa"
                | "vtt"
        ) {
            continue;
        }
        index += 1;
        let target = dir.join(format!("{index}.{ext}"));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(|e| e.to_string())?;
        let written = (|| loop {
            if cancelled.load(Ordering::Acquire) {
                return Err("ZIP extraction cancelled".into());
            }
            let n = unsafe { archive_read_data(a.0, buffer.as_mut_ptr().cast(), buffer.len()) };
            if n == 0 {
                return Ok(());
            }
            if n < 0 {
                return Err("ZIP extraction failed".into());
            }
            if n as u64 > budget.bytes {
                return Err("ZIP extraction disk budget exhausted".into());
            }
            budget.bytes -= n as u64;
            file.write_all(&buffer[..n as usize])
                .map_err(|e| e.to_string())?;
        })();
        drop(file);
        if let Err(error) = written {
            let _ = std::fs::remove_file(&target);
            return Err(error);
        }
        if cancelled.load(Ordering::Acquire) {
            let _ = std::fs::remove_file(&target);
            return Err("ZIP extraction cancelled".into());
        }
        if ext == "zip" {
            let inner = extract_file(
                &target,
                &dir.join(format!("nested-{index}")),
                depth + 1,
                cancelled,
                budget,
                buffer,
                on_entry,
            );
            let _ = std::fs::remove_file(&target);
            result.extend(inner?);
        } else {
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
        let host = url
            .strip_prefix("http://")
            .unwrap()
            .split('/')
            .next()
            .unwrap();
        let mut stream = std::net::TcpStream::connect(host).unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        write!(
            stream,
            "GET /media HTTP/1.1\r\nHost: {host}\r\n{headers}\r\n"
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
        std::fs::remove_file(path).unwrap();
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
        std::fs::remove_file(path).unwrap();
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
        header_ready.recv_timeout(Duration::from_secs(3)).unwrap();
        let host = cache
            .url
            .strip_prefix("http://")
            .unwrap()
            .split('/')
            .next()
            .unwrap();
        let mut downstream = TcpStream::connect(host).unwrap();
        downstream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        write!(
            downstream,
            "GET /media HTTP/1.1\r\nHost: {host}\r\nRange: bytes=99-99\r\n\r\n"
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
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn truncated_source_is_terminal_not_adopted() {
        let (source, server) =
            loopback(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n123");
        let path = tmp_path("truncated");
        let cache = progressive(source, path.clone()).unwrap();
        server.join().unwrap();
        let state = cache.wake.0.lock().unwrap();
        let (state, _) = cache
            .wake
            .1
            .wait_timeout_while(state, std::time::Duration::from_secs(3), |s| !s.2)
            .unwrap();
        assert_eq!(*state, (3, Some(10), true, true, 0));
        drop(state);
        assert!(local_request(&cache.url, "").starts_with("HTTP/1.1 502"));
        drop(cache);
        std::fs::remove_file(path).unwrap();
    }
}

// Direct libcurl transport. No process startup or shell argument handling.
#[link(name = "curl")]
extern "C" {
    fn curl_global_init(flags: std::ffi::c_long) -> i32;
    fn curl_easy_init() -> *mut c_void;
    fn curl_easy_setopt(h: *mut c_void, option: i32, ...) -> i32;
    fn curl_easy_perform(h: *mut c_void) -> i32;
    fn curl_multi_init() -> *mut c_void;
    fn curl_multi_add_handle(multi: *mut c_void, easy: *mut c_void) -> i32;
    fn curl_multi_remove_handle(multi: *mut c_void, easy: *mut c_void) -> i32;
    fn curl_multi_cleanup(multi: *mut c_void) -> i32;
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
impl Curl {
    fn new(url: &str) -> Result<Self, String> {
        static INIT: std::sync::OnceLock<i32> = std::sync::OnceLock::new();
        if *INIT.get_or_init(|| unsafe { curl_global_init(3) }) != 0 {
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
pub fn is_adaptive_manifest(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    path.rsplit_once('.').is_some_and(|(_, extension)| {
        extension.eq_ignore_ascii_case("m3u8") || extension.eq_ignore_ascii_case("mpd")
    })
}

/// Probe headers without consuming a one-shot media response.
pub fn remote_info(url: &str) -> (bool, bool) {
    if is_adaptive_manifest(url) {
        return (true, false);
    }
    let Ok(h) = Curl::new(url) else {
        return (false, false);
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
        return (false, false);
    }
    let headers = String::from_utf8_lossy(&headers).to_ascii_lowercase();
    let last = headers
        .trim_end()
        .rsplit("\r\n\r\n")
        .next()
        .unwrap_or(&headers);
    (
        last.lines().any(|l| l.trim() == "accept-ranges: bytes"),
        last.contains("content-type: application/zip")
            || last.contains("content-type: application/x-zip")
            || last.contains(".zip\""),
    )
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
    let h = Curl::new(url)?;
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

/// Stream a remote ZIP directly into libarchive. Only completed entries are
/// announced; the final result additionally requires successful HTTP EOF.
pub fn extract_remote_streaming(
    url: &str,
    dir: &Path,
    cancelled: &std::sync::atomic::AtomicBool,
    max_extracted_bytes: u64,
    mut on_entry: impl FnMut(&str, &Path) -> Result<(), String>,
) -> Result<Vec<(String, PathBuf)>, String> {
    use std::{
        sync::{
            atomic::{AtomicBool, Ordering},
            mpsc::{self, Receiver, SyncSender},
        },
        time::Duration,
    };
    type Block = Box<[u8; IO_BLOCK]>;
    struct Source<'a> {
        tx: SyncSender<(Block, usize)>,
        free: Receiver<Block>,
        cancel: &'a AtomicBool,
        stop: &'a AtomicBool,
        status: u16,
        wire_left: u64,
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
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return 0,
                }
            };
            block[..chunk.len()].copy_from_slice(chunk);
            if source.tx.send((block, chunk.len())).is_err() {
                return 0;
            }
        }
        count
    }

    unsafe extern "C" fn progress(user: *mut c_void, _: i64, _: i64, _: i64, _: i64) -> i32 {
        (&*user.cast::<Source<'_>>()).stopped() as i32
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
        };
        let worker = scope.spawn(move || {
            let h = Curl::new(url)?;
            h.long(43, 0);
            h.long(19, 1);
            h.long(20, 30);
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
            if h.perform() != 0 || source.status != 200 || source.stopped() {
                return Err("Remote ZIP transfer did not complete".into());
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
                return Err("cannot open streamed ZIP".into());
            }
            extract_entries(
                &archive,
                dir,
                0,
                cancelled,
                &mut budget,
                &mut [0; IO_BLOCK],
                &mut on_entry,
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
            .map_err(|_| "Remote ZIP transfer worker failed")?;
        let entries = result?;
        transfer?;
        Ok(entries)
    })
}

/// Disk-backed HTTP cache. Readers can seek ahead and wait for the requested
/// bytes without forcing another upstream request.
pub struct Progressive {
    pub url: String,
    pub stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    wake: std::sync::Arc<CacheState>,
}
impl Drop for Progressive {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        self.wake.1.notify_all();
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
    tag: String,
    length: u64,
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

enum RandomRead {
    Sequential,
    Finished,
}

/// Relay a far seek directly from the byte-addressable origin. It never
/// modifies the disk spool or its contiguous position. Before committing
/// HTTP headers downstream, establish that this exact original resource
/// granted the entire requested interval without representation change.
fn relay_random_range(
    entity: &SeekEntity,
    start: u64,
    end: u64,
    stream: &mut std::net::TcpStream,
    response: &str,
    stop: &std::sync::atomic::AtomicBool,
    seek_generation: &std::sync::atomic::AtomicU64,
    generation: u64,
    known_unsupported: &std::sync::atomic::AtomicBool,
) -> RandomRead {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    struct Relay<'a> {
        entity: &'a SeekEntity,
        stream: &'a mut std::net::TcpStream,
        response: &'a str,
        stop: &'a AtomicBool,
        seek_generation: &'a AtomicU64,
        generation: u64,
        expected: (u64, u64, u64),
        remaining: u64,
        status: u16,
        length: Option<u64>,
        range: Option<(u64, u64, u64)>,
        tag_matches: Option<bool>,
        invalid: bool,
        committed: bool,
        refused_range: bool,
    }
    impl Relay<'_> {
        fn current(&self) -> bool {
            !self.stop.load(Ordering::Acquire)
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
            relay.tag_matches = None;
            relay.invalid = false;
        } else if line == "\r\n" {
            if (100..200).contains(&relay.status) || relay.committed {
                return len;
            }
            if relay.status != 206
                || relay.invalid
                || relay.length != Some(relay.remaining)
                || relay.range != Some(relay.expected)
                || relay.tag_matches != Some(true)
            {
                // A matching full response can only mean Range was ignored;
                // a changed validator, redirect or mismatched 206 cannot
                // justify fallback or client bytes.
                relay.refused_range = relay.status == 200
                    && !relay.invalid
                    && relay.length == Some(relay.entity.length)
                    && relay.tag_matches == Some(true);
                return 0;
            }
            relay.committed = true;
            if relay.stream.write_all(relay.response.as_bytes()).is_err() {
                return 0;
            }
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
                } else if name.eq_ignore_ascii_case("etag") {
                    relay.invalid |= relay.tag_matches.is_some();
                    relay.tag_matches = Some(strong_tag(value) && value == relay.entity.tag);
                } else if name.eq_ignore_ascii_case("content-encoding") {
                    relay.invalid |= !value.eq_ignore_ascii_case("identity");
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
        if relay
            .stream
            .write_all(std::slice::from_raw_parts(data, len))
            .is_err()
        {
            return 0;
        }
        relay.remaining -= len as u64;
        len
    }
    let Some(url) = entity.url.to_str().ok() else {
        return RandomRead::Sequential;
    };
    let Some(tag) = CString::new(format!("If-Range: {}", entity.tag)).ok() else {
        return RandomRead::Sequential;
    };
    let Some(range) = CString::new(format!("{start}-{end}")).ok() else {
        return RandomRead::Sequential;
    };
    let headers_list =
        CurlHeaders(unsafe { curl_slist_append(std::ptr::null_mut(), tag.as_ptr()) });
    let Ok(curl) = Curl::new(url) else {
        return RandomRead::Sequential;
    };
    if headers_list.0.is_null() {
        return RandomRead::Sequential;
    }
    let mut relay = Relay {
        entity,
        stream,
        response,
        stop,
        seek_generation,
        generation,
        expected: (start, end, entity.length),
        remaining: end - start + 1,
        status: 0,
        length: None,
        range: None,
        tag_matches: None,
        invalid: false,
        committed: false,
        refused_range: false,
    };
    let ptr = (&mut relay as *mut Relay<'_>).cast::<c_void>();
    curl.long(52, 0); // The exact effective URL was already proven by the original GET.
    curl.long(43, 0);
    curl.long(19, 1);
    curl.long(20, 15);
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
        return RandomRead::Sequential;
    }
    // Unlike easy_perform's idle progress callbacks, this also observes
    // supersession within one short poll when the origin sends nothing.
    let multi = unsafe { curl_multi_init() };
    if multi.is_null() {
        return RandomRead::Sequential;
    }
    unsafe {
        if curl_multi_add_handle(multi, curl.0) != 0 {
            curl_multi_cleanup(multi);
            return RandomRead::Sequential;
        }
        let mut running = 0;
        while !stop.load(Ordering::Acquire) && seek_generation.load(Ordering::Acquire) == generation
        {
            if curl_multi_perform(multi, &mut running) != 0
                || running == 0
                || curl_multi_poll(multi, std::ptr::null_mut(), 0, 25, std::ptr::null_mut()) != 0
            {
                break;
            }
        }
        curl_multi_remove_handle(multi, curl.0);
        curl_multi_cleanup(multi);
    }
    if !relay.current() || relay.committed {
        return RandomRead::Finished;
    }
    if relay.refused_range {
        known_unsupported.store(true, Ordering::Release);
        return RandomRead::Sequential;
    }
    // Returning an honest failure here avoids silently changing the entity
    // or restarting the original GET after a mismatched 206.
    let _ = relay
        .stream
        .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    RandomRead::Finished
}

const CACHE_READ_AHEAD: u64 = 4 * 1024 * 1024;

type CacheState = (
    // downloaded, known length, complete, failed, highest requested cursor
    std::sync::Mutex<(u64, Option<u64>, bool, bool, u64)>,
    std::sync::Condvar,
);

pub fn progressive(source: String, path: PathBuf) -> Result<Progressive, String> {
    progressive_inner(source, path, None)
}

pub fn progressive_with_lease(
    source: String,
    path: PathBuf,
    lease: std::sync::Arc<dyn Send + Sync>,
) -> Result<Progressive, String> {
    progressive_inner(source, path, Some(lease))
}

fn progressive_inner(
    source: String,
    path: PathBuf,
    lease: Option<std::sync::Arc<dyn Send + Sync>>,
) -> Result<Progressive, String> {
    use std::{
        io::{Read, Seek, SeekFrom},
        net::TcpListener,
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc, Condvar, Mutex,
        },
        time::Duration,
    };
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let url = format!(
        "http://{}/media",
        listener.local_addr().map_err(|e| e.to_string())?
    );
    let stop = Arc::new(AtomicBool::new(false));
    // downloaded bytes, expected total, completed, failed
    let state = Arc::new((
        Mutex::new((0u64, None::<u64>, false, false, 0)),
        Condvar::new(),
    ));
    let seek_entity = Arc::new(std::sync::OnceLock::<SeekEntity>::new());
    let seek_generation = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let range_unsupported = Arc::new(AtomicBool::new(false));
    let relay_slot = Arc::new(Mutex::new(()));
    let file = std::fs::File::create(&path).map_err(|e| e.to_string())?;
    struct Writer {
        file: std::fs::File,
        state: Arc<CacheState>,
        stop: Arc<AtomicBool>,
        status: u16,
        length: Option<u64>,
        response_tag: Option<String>,
        content_range: Option<(u64, u64, u64)>,
        encoded: bool,
        bad_headers: bool,
        started: bool,
        resume_from: Option<u64>,
        original_tag: Option<String>,
        original_url: Option<CString>,
        seek_entity: Arc<std::sync::OnceLock<SeekEntity>>,
        handle: usize,
        last_activity: std::time::Instant,
        stalled: bool,
        ready: bool,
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
        let Some(end) = s.0.checked_add(len as u64) else {
            return 0;
        };
        if s.1.is_some_and(|total| end > total) {
            return 0;
        }
        // Sequential reads grant cache space as they consume it. An explicit
        // far seek grants the prefix up to that offset, needed for tail-
        // indexed media. An unknown-length origin has no reliable seek target.
        while s.1.is_some() && end > s.4.saturating_add(CACHE_READ_AHEAD) {
            if w.stop.load(Ordering::Acquire) {
                return 0;
            }
            s = match w.state.1.wait_timeout(s, Duration::from_millis(100)) {
                Ok((s, _)) => s,
                Err(_) => return 0,
            };
        }
        if w.stop.load(Ordering::Acquire) {
            return 0;
        }
        drop(s);
        if w.file
            .write_all(std::slice::from_raw_parts(data, len))
            .is_err()
        {
            return 0;
        }
        s = match w.state.0.lock() {
            Ok(s) => s,
            Err(_) => return 0,
        };
        s.0 = end;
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
            w.response_tag = None;
            w.content_range = None;
            w.encoded = false;
            w.bad_headers = false;
            w.ready = false;
            return len;
        }
        if line == "\r\n" {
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
                let Some(total) = state.1 else {
                    return 0;
                };
                if w.status != 206
                    || state.0 != start
                    || w.content_range != Some((start, total - 1, total))
                    || w.length != Some(total - start)
                    || w.response_tag.as_ref() != w.original_tag.as_ref()
                    || w.original_url.as_deref() != Some(url)
                {
                    return 0;
                }
            } else {
                if w.status != 200 || w.started || w.content_range.is_some() {
                    return 0;
                }
                w.original_tag = w.response_tag.take();
                w.original_url = Some(url.to_owned());
                if let Some((tag, length)) = w.original_tag.as_ref().zip(w.length) {
                    let _ = w.seek_entity.set(SeekEntity {
                        url: url.to_owned(),
                        tag: tag.clone(),
                        length,
                    });
                }
                w.started = true;
                state.1 = w.length;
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
                } else if name.eq_ignore_ascii_case("etag") {
                    if strong_tag(value) {
                        w.bad_headers |= w.response_tag.is_some();
                        w.response_tag = Some(value.into());
                    }
                } else if name.eq_ignore_ascii_case("content-encoding") {
                    w.encoded |= !value.eq_ignore_ascii_case("identity");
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
    let mut writer = Writer {
        file,
        state: state.clone(),
        stop: stop.clone(),
        status: 0,
        length: None,
        response_tag: None,
        content_range: None,
        encoded: false,
        bad_headers: false,
        started: false,
        resume_from: None,
        original_tag: None,
        original_url: None,
        seek_entity: Arc::clone(&seek_entity),
        handle: 0,
        last_activity: std::time::Instant::now(),
        stalled: false,
        ready: false,
    };
    let producer_lease = lease.clone();
    std::thread::spawn(move || {
        let _lease = producer_lease;
        let result: Result<(), String> = (|| {
            for _ in 0..3 {
                if writer.stop.load(Ordering::Acquire) {
                    break;
                }
                let mut headers = CurlHeaders(std::ptr::null_mut());
                let h = Curl::new(&source)?;
                unsafe {
                    curl_easy_setopt(
                        h.0,
                        20011,
                        write
                            as unsafe extern "C" fn(*const u8, usize, usize, *mut c_void) -> usize,
                    );
                    curl_easy_setopt(h.0, 10001, (&mut writer as *mut Writer).cast::<c_void>());
                    curl_easy_setopt(
                        h.0,
                        20079,
                        receive_headers
                            as unsafe extern "C" fn(*const u8, usize, usize, *mut c_void) -> usize,
                    );
                    curl_easy_setopt(h.0, 10029, (&mut writer as *mut Writer).cast::<c_void>());
                }
                unsafe {
                    curl_easy_setopt(
                        h.0,
                        20219,
                        progress as unsafe extern "C" fn(*mut c_void, i64, i64, i64, i64) -> i32,
                    );
                    curl_easy_setopt(h.0, 10057, (&mut writer as *mut Writer).cast::<c_void>());
                }
                h.long(43, 0);

                if let Some(offset) = writer.resume_from {
                    let etag = writer
                        .original_tag
                        .as_ref()
                        .ok_or("Missing strong validator")?;
                    let entry =
                        CString::new(format!("If-Range: {etag}")).map_err(|e| e.to_string())?;
                    headers.0 = unsafe { curl_slist_append(std::ptr::null_mut(), entry.as_ptr()) };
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
                writer.handle = h.0 as usize;
                writer.last_activity = std::time::Instant::now();
                writer.stalled = false;
                let result = h.perform();
                writer.handle = 0;
                let state = writer.state.0.lock().unwrap();
                if result == 0 && writer.ready && state.1.is_none_or(|total| total == state.0) {
                    return Ok(());
                }
                // No blind replay: restarts attach only to the same identified
                // representation and only after a resumable network failure.
                let Some(total) = state.1 else {
                    break;
                };
                let offset = state.0;
                if !(matches!(result, 18 | 28 | 55 | 56 | 92) || result == 42 && writer.stalled)
                    || !writer.ready
                    || writer.original_tag.is_none()
                    || offset == 0
                    || offset >= total
                    || writer
                        .resume_from
                        .is_some_and(|previous| offset <= previous)
                {
                    break;
                }
                drop(state);
                writer.resume_from = Some(offset);
            }
            Err("download failed".into())
        })();
        let mut s = writer.state.0.lock().unwrap();
        s.2 = true;
        s.3 = result.is_err();
        writer.state.1.notify_all();
    });
    let wake = state.clone();
    let cancel = stop.clone();
    let readers = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    struct ReaderSlot(Arc<std::sync::atomic::AtomicUsize>);
    impl Drop for ReaderSlot {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::Release);
        }
    }
    std::thread::spawn(move || {
        while !cancel.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            };
            if readers.fetch_add(1, Ordering::Acquire) >= 8 {
                readers.fetch_sub(1, Ordering::Release);
                continue;
            }
            let slot = ReaderSlot(readers.clone());
            let state = state.clone();
            let path = path.clone();
            let stop = cancel.clone();
            let reader_lease = lease.clone();
            let seek_entity = Arc::clone(&seek_entity);
            let seek_generation = Arc::clone(&seek_generation);
            let range_unsupported = Arc::clone(&range_unsupported);
            let relay_slot = Arc::clone(&relay_slot);
            std::thread::spawn(move || {
                let _lease = reader_lease;
                let _slot = slot;
                let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
                let mut request_bytes = Vec::new();
                let mut buffer = [0u8; 1024];
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                while request_bytes.len() < 16384
                    && !stop.load(Ordering::Acquire)
                    && std::time::Instant::now() < deadline
                {
                    let Ok(n) = stream.read(&mut buffer) else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    if request_bytes.len() + n > 16384 {
                        return;
                    }
                    request_bytes.extend_from_slice(&buffer[..n]);
                    if request_bytes.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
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
                if !(head || verb == Some("GET")) || method.next() != Some("/media") {
                    return;
                }
                let chunk_capable = method.next() == Some("HTTP/1.1");
                let raw_range = lines
                    .filter_map(|line| line.split_once(':'))
                    .find(|(name, _)| name.eq_ignore_ascii_case("range"))
                    .map(|(_, v)| v.trim());
                let range = raw_range.map(parse_range).transpose();
                drop(request_bytes);
                let mut s = state.0.lock().unwrap();
                while s.1.is_none() && s.0 == 0 && !s.2 && !stop.load(Ordering::Acquire) {
                    s = state
                        .1
                        .wait_timeout(s, Duration::from_millis(100))
                        .unwrap()
                        .0;
                }
                let total = s.1.or(if s.2 && !s.3 { Some(s.0) } else { None });
                if stop.load(Ordering::Acquire) {
                    return;
                }
                if s.3 {
                    let _ = stream.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    return;
                }
                let contiguous = s.0;
                drop(s);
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
                if partial && !head {
                    // Revoke earlier random seeks even if this seek hits
                    // the existing contiguous cache and needs no request.
                    let generation = seek_generation
                        .fetch_add(1, Ordering::AcqRel)
                        .wrapping_add(1);
                    if start > contiguous.saturating_add(256 * 1024)
                        && !range_unsupported.load(Ordering::Acquire)
                    {
                        if let Some((entity, end)) = seek_entity.get().zip(end) {
                            // Only the newest generation can acquire the relay.
                            // Never stack multiple foreign transfer buffers while an
                            // older origin is still acknowledging cancellation.
                            let _relay = loop {
                                if stop.load(Ordering::Acquire)
                                    || seek_generation.load(Ordering::Acquire) != generation
                                {
                                    return;
                                }
                                if let Ok(slot) = relay_slot.try_lock() {
                                    break slot;
                                }
                                std::thread::sleep(Duration::from_millis(5));
                            };
                            if stop.load(Ordering::Acquire)
                                || seek_generation.load(Ordering::Acquire) != generation
                            {
                                return;
                            }
                            if !range_unsupported.load(Ordering::Acquire)
                                && matches!(
                                    relay_random_range(
                                        entity,
                                        start,
                                        end,
                                        &mut stream,
                                        &response,
                                        &stop,
                                        &seek_generation,
                                        generation,
                                        &range_unsupported
                                    ),
                                    RandomRead::Finished
                                )
                            {
                                return;
                            }
                        }
                    }
                }
                if stream.write_all(response.as_bytes()).is_err() || head || total == Some(0) {
                    return;
                }
                let Ok(mut file) = std::fs::File::open(path) else {
                    return;
                };
                if file.seek(SeekFrom::Start(start)).is_err() {
                    return;
                }
                let mut pos = start;
                let mut buf = [0u8; IO_BLOCK];
                while !stop.load(Ordering::Acquire) && end.is_none_or(|e| pos <= e) {
                    let mut s = state.0.lock().unwrap();
                    if pos > s.4 {
                        s.4 = pos;
                        state.1.notify_all();
                    }
                    while s.0 <= pos && !s.2 && !stop.load(Ordering::Acquire) {
                        s = state
                            .1
                            .wait_timeout(s, Duration::from_millis(100))
                            .unwrap()
                            .0;
                    }
                    let available = s.0.saturating_sub(pos).min(
                        end.map(|e| e.saturating_add(1).saturating_sub(pos))
                            .unwrap_or(u64::MAX),
                    );
                    let clean_eof = s.2 && !s.3 && !stop.load(Ordering::Acquire);
                    drop(s);
                    if available == 0 {
                        if chunked && clean_eof {
                            let _ = stream.write_all(b"0\r\n\r\n");
                        }
                        break;
                    }
                    let len = available.min(buf.len() as u64) as usize;
                    if file.read_exact(&mut buf[..len]).is_err()
                        || (chunked && write!(stream, "{len:x}\r\n").is_err())
                        || stream.write_all(&buf[..len]).is_err()
                        || (chunked && stream.write_all(b"\r\n").is_err())
                    {
                        break;
                    }
                    pos += len as u64;
                }
            });
        }
    });
    Ok(Progressive { url, stop, wake })
}
