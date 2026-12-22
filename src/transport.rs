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
        unsafe {
            archive_read_free(self.0);
        }
    }
}
pub fn extract(path: &Path, dir: &Path, depth: u8) -> Result<Vec<(String, PathBuf)>, String> {
    if depth > 8 {
        return Err("ZIP nesting exceeds 8".into());
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let name = CString::new(path.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
    let a = Archive(unsafe { archive_read_new() });
    if a.0.is_null() {
        return Err("archive allocation failed".into());
    }
    unsafe {
        archive_read_support_format_zip(a.0);
        if archive_read_open_filename(a.0, name.as_ptr(), 65536) != 0 {
            return Err("cannot open ZIP".into());
        }
    }
    let mut result = Vec::new();
    let mut index = 0;
    let mut buffer = [0u8; 65536];
    loop {
        let mut entry = std::ptr::null_mut();
        let status = unsafe { archive_read_next_header(a.0, &mut entry) };
        if status == 1 {
            break;
        }
        if status != 0 {
            return Err("invalid ZIP header".into());
        }
        if unsafe { archive_entry_filetype(entry) } != 0o100000 {
            continue;
        }
        let raw = unsafe { archive_entry_pathname(entry) };
        if raw.is_null() {
            continue;
        }
        let name = unsafe { CStr::from_ptr(raw) }
            .to_string_lossy()
            .into_owned();
        let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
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
        let mut file = std::fs::File::create(&target).map_err(|e| e.to_string())?;
        loop {
            let n = unsafe { archive_read_data(a.0, buffer.as_mut_ptr().cast(), buffer.len()) };
            if n == 0 {
                break;
            }
            if n < 0 {
                return Err("ZIP extraction failed".into());
            }
            file.write_all(&buffer[..n as usize])
                .map_err(|e| e.to_string())?;
        }
        drop(file);
        if ext == "zip" {
            result.extend(extract(
                &target,
                &dir.join(format!("nested-{index}")),
                depth + 1,
            )?);
            std::fs::remove_file(target).ok();
        } else {
            result.push((name, target));
        }
    }
    result.sort_by(|a, b| a.0.cmp(&b.0));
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
}

// Direct libcurl transport. No process startup or shell argument handling.
#[link(name = "curl")]
extern "C" {
    fn curl_global_init(flags: std::ffi::c_long) -> i32;
    fn curl_easy_init() -> *mut c_void;
    fn curl_easy_setopt(h: *mut c_void, option: i32, ...) -> i32;
    fn curl_easy_perform(h: *mut c_void) -> i32;
    fn curl_easy_cleanup(h: *mut c_void);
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
            curl_easy_setopt(h.0, 10002, url.as_ptr());
        }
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
/// Probe headers without consuming a one-shot media response.
pub fn remote_info(url: &str) -> (bool, bool) {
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
    let h = Curl::new(url)?;
    unsafe {
        curl_easy_setopt(
            h.0,
            20011,
            write_file as unsafe extern "C" fn(*const u8, usize, usize, *mut c_void) -> usize,
        );
    }
    for _ in 0..3 {
        let mut file = std::fs::File::create(path).map_err(|e| e.to_string())?;
        unsafe {
            curl_easy_setopt(
                h.0,
                10001,
                (&mut file as *mut std::fs::File).cast::<c_void>(),
            );
        }
        if h.perform() == 0 {
            return Ok(());
        }
    }
    Err("Remote download failed after three attempts".into())
}

/// Disk-backed HTTP cache. Readers can seek ahead and wait for the requested
/// bytes without forcing another upstream request.
pub struct Progressive {
    pub url: String,
    pub stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
}
impl Drop for Progressive {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
    }
}
pub fn progressive(source: String, path: PathBuf) -> Result<Progressive, String> {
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
        Mutex::new((0u64, None::<u64>, false, false)),
        Condvar::new(),
    ));
    let file = std::fs::File::create(&path).map_err(|e| e.to_string())?;
    struct Writer {
        file: std::fs::File,
        state: Arc<(Mutex<(u64, Option<u64>, bool, bool)>, Condvar)>,
        stop: Arc<AtomicBool>,
        skip: u64,
    }
    unsafe extern "C" fn write(data: *const u8, size: usize, n: usize, user: *mut c_void) -> usize {
        let w = &mut *user.cast::<Writer>();
        let len = size.saturating_mul(n);
        if w.stop.load(Ordering::Acquire) {
            return 0;
        }
        let skip = w.skip.min(len as u64) as usize;
        w.skip -= skip as u64;
        if w.file
            .write_all(std::slice::from_raw_parts(data.add(skip), len - skip))
            .is_err()
        {
            return 0;
        }
        let mut s = w.state.0.lock().unwrap();
        s.0 += (len - skip) as u64;
        w.state.1.notify_all();
        len
    }
    unsafe extern "C" fn headers(
        data: *const u8,
        size: usize,
        n: usize,
        user: *mut c_void,
    ) -> usize {
        let w = &mut *user.cast::<Writer>();
        let len = size.saturating_mul(n);
        let line =
            String::from_utf8_lossy(std::slice::from_raw_parts(data, len)).to_ascii_lowercase();
        let mut s = w.state.0.lock().unwrap();
        if line.starts_with("http/") {
            s.1 = None;
        }
        if let Some(v) = line.strip_prefix("content-length:") {
            s.1 = v.trim().parse().ok();
        }
        w.state.1.notify_all();
        len
    }
    unsafe extern "C" fn progress(user: *mut c_void, _: i64, _: i64, _: i64, _: i64) -> i32 {
        (&*user.cast::<Writer>()).stop.load(Ordering::Acquire) as i32
    }
    let mut writer = Writer {
        file,
        state: state.clone(),
        stop: stop.clone(),
        skip: 0,
    };
    std::thread::spawn(move || {
        let result: Result<(), String> = (|| {
            let h = Curl::new(&source)?;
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
                    headers as unsafe extern "C" fn(*const u8, usize, usize, *mut c_void) -> usize,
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
            h.long(19, 1);
            h.long(20, 30);
            for _ in 0..3 {
                if writer.stop.load(Ordering::Acquire) {
                    break;
                }
                writer.skip = writer.state.0.lock().unwrap().0;
                if h.perform() == 0 && writer.skip == 0 {
                    return Ok(());
                }
            }
            Err("download failed".into())
        })();
        let mut s = writer.state.0.lock().unwrap();
        s.2 = true;
        s.3 = result.is_err();
        writer.state.1.notify_all();
    });
    let cancel = stop.clone();
    std::thread::spawn(move || {
        while !cancel.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            };
            let state = state.clone();
            let path = path.clone();
            let stop = cancel.clone();
            std::thread::spawn(move || {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                let mut request = Vec::new();
                let mut byte = [0u8; 1];
                while request.len() < 16384 && stream.read_exact(&mut byte).is_ok() {
                    request.push(byte[0]);
                    if request.ends_with(b"\r\n\r\n") {
                        break;
                    }
                }
                let request = String::from_utf8_lossy(&request);
                let head = request.starts_with("HEAD ");
                let range = request.lines().find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("range: bytes=")
                        .map(str::to_owned)
                });
                let (start, end) = range
                    .as_deref()
                    .and_then(|r| r.split_once('-'))
                    .map(|(a, b)| (a.parse::<u64>().unwrap_or(0), b.parse::<u64>().ok()))
                    .unwrap_or((0, None));
                let mut s = state.0.lock().unwrap();
                while s.1.is_none() && s.0 == 0 && !s.2 && !stop.load(Ordering::Acquire) {
                    s = state
                        .1
                        .wait_timeout(s, Duration::from_millis(100))
                        .unwrap()
                        .0;
                }
                let total = s.1.or(if s.2 { Some(s.0) } else { None });
                drop(s);
                if total.is_some_and(|n| start >= n) {
                    let _=write!(stream,"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{}\r\nConnection: close\r\n\r\n",total.unwrap());
                    return;
                }
                let end = total.map(|n| end.unwrap_or(n - 1).min(n - 1)).or(end);
                let partial = range.is_some() && total.is_some();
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
                if let Some(e) = end {
                    if e < start {
                        return;
                    }
                    response.push_str(&format!("Content-Length: {}\r\n", e - start + 1));
                }
                response.push_str("\r\n");
                if stream.write_all(response.as_bytes()).is_err() || head {
                    return;
                }
                let Ok(mut file) = std::fs::File::open(path) else {
                    return;
                };
                if file.seek(SeekFrom::Start(start)).is_err() {
                    return;
                }
                let mut pos = start;
                let mut buf = [0u8; 65536];
                while !stop.load(Ordering::Acquire) {
                    let mut s = state.0.lock().unwrap();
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
                    drop(s);
                    if available == 0 {
                        break;
                    }
                    let len = available.min(buf.len() as u64) as usize;
                    if file.read_exact(&mut buf[..len]).is_err()
                        || stream.write_all(&buf[..len]).is_err()
                    {
                        break;
                    }
                    pos += len as u64;
                }
            });
        }
    });
    Ok(Progressive { url, stop })
}
