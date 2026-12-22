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
