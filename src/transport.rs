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

/// Probe headers without consuming a one-shot media response.
pub fn remote_info(url: &str) -> (bool, bool) {
    let output = std::process::Command::new("curl")
        .args(["-fsIL", "--max-time", "1.5", "--", url])
        .output();
    let Ok(output) = output else {
        return (false, false);
    };
    if !output.status.success() {
        return (false, false);
    }
    let headers = String::from_utf8_lossy(&output.stdout).to_ascii_lowercase();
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
/// Download to disk, never hold the media in memory. Restart failed non-range
/// responses from byte zero. Curl is already a required system dependency.
pub fn download(url: &str, path: &Path) -> Result<(), String> {
    for _ in 0..3 {
        let status = std::process::Command::new("curl")
            .args(["-fLsS", "--connect-timeout", "10", "--output"])
            .arg(path)
            .args(["--", url])
            .status()
            .map_err(|e| e.to_string())?;
        if status.success() {
            return Ok(());
        }
    }
    Err("Remote download failed after three attempts".into())
}
