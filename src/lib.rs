use serde_json::Value;
use std::{
    ffi::{c_char, c_int, c_void, CStr, CString},
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    ptr,
    sync::mpsc::{self, Receiver},
    thread,
};
type Handle = *mut c_void;
#[link(name = "mpv")]
extern "C" {
    fn mpv_create() -> Handle;
    fn mpv_initialize(h: Handle) -> c_int;
    fn mpv_set_option_string(h: Handle, k: *const c_char, v: *const c_char) -> c_int;
    fn mpv_command(h: Handle, args: *const *const c_char) -> c_int;
    fn mpv_get_property_string(h: Handle, k: *const c_char) -> *mut c_char;
    fn mpv_free(p: *mut c_void);
    fn mpv_terminate_destroy(h: Handle);
}
fn cs(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap()
}
fn input(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}
fn opt(h: Handle, k: &str, v: &str) {
    unsafe {
        mpv_set_option_string(h, cs(k).as_ptr(), cs(v).as_ptr());
    }
}
fn command(h: Handle, args: &[&str]) -> i32 {
    let a: Vec<_> = args.iter().map(|s| cs(s)).collect();
    let p: Vec<_> = a
        .iter()
        .map(|s| s.as_ptr())
        .chain(std::iter::once(ptr::null()))
        .collect();
    unsafe { mpv_command(h, p.as_ptr()) }
}
fn prop(h: Handle, k: &str) -> String {
    unsafe {
        let p = mpv_get_property_string(h, cs(k).as_ptr());
        let s = input(p);
        if !p.is_null() {
            mpv_free(p.cast())
        }
        s
    }
}
struct Adapter {
    child: Child,
    rx: Receiver<String>,
    temp: std::path::PathBuf,
}
impl Drop for Adapter {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.temp);
    }
}
struct Player {
    h: Handle,
    adapter: Option<Adapter>,
    status: String,
    pending: Vec<String>,
}
fn player<'a>(p: *mut c_void) -> &'a mut Player {
    unsafe { &mut *p.cast::<Player>() }
}
#[no_mangle]
pub extern "C" fn my_new() -> *mut c_void {
    let h = unsafe { mpv_create() };
    if h.is_null() {
        return ptr::null_mut();
    }
    for (k, v) in [
        ("config", "no"),
        ("vo", "libmpv"),
        ("hwdec", "auto-safe"),
        ("gpu-hwdec-interop", "auto"),
        ("audio-pitch-correction", "yes"),
        ("cache", "auto"),
        ("demuxer-max-bytes", "32MiB"),
        ("demuxer-max-back-bytes", "8MiB"),
        ("demuxer-readahead-secs", "12"),
        ("vd-lavc-threads", "2"),
        ("hwdec-extra-frames", "2"),
        ("sub-auto", "fuzzy"),
        ("keep-open", "yes"),
        ("idle", "yes"),
        ("terminal", "no"),
        ("ytdl", "no"),
        ("scale", "bilinear"),
        ("dscale", "bilinear"),
        ("cscale", "bilinear"),
    ] {
        opt(h, k, v);
    }
    if let Ok(hwdec) = std::env::var("MYVID_HWDEC") {
        opt(h, "hwdec", &hwdec);
    }
    if unsafe { mpv_initialize(h) } < 0 {
        unsafe { mpv_terminate_destroy(h) };
        return ptr::null_mut();
    }
    Box::into_raw(Box::new(Player {
        h,
        adapter: None,
        status: String::new(),
        pending: vec![],
    }))
    .cast()
}
#[no_mangle]
pub extern "C" fn my_handle(p: *mut c_void) -> Handle {
    player(p).h
}
#[no_mangle]
pub extern "C" fn my_drop(p: *mut c_void) {
    if !p.is_null() {
        let p = unsafe { Box::from_raw(p.cast::<Player>()) };
        unsafe { mpv_terminate_destroy(p.h) };
        drop(p)
    }
}
#[no_mangle]
pub extern "C" fn my_cmd(
    p: *mut c_void,
    a: *const c_char,
    b: *const c_char,
    c: *const c_char,
) -> i32 {
    let a = input(a);
    let b = input(b);
    let c = input(c);
    let mut args = vec![a.as_str()];
    if !b.is_empty() {
        args.push(&b)
    }
    if !c.is_empty() {
        args.push(&c)
    }
    command(player(p).h, &args)
}
#[no_mangle]
pub extern "C" fn my_prop(p: *mut c_void, k: *const c_char) -> *mut c_char {
    cs(&prop(player(p).h, &input(k))).into_raw()
}
#[no_mangle]
pub extern "C" fn my_free(p: *mut c_char) {
    if !p.is_null() {
        unsafe { drop(CString::from_raw(p)) }
    }
}
fn normalize(s: &str) -> String {
    let s = s.trim().trim_matches(|c| c == '"' || c == '\'');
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
    let p = player(p);
    command(p.h, &["stop"]);
    p.adapter = None;
    p.pending.clear();
    p.status.clear();
    let urls: Vec<_> = input(raw)
        .lines()
        .map(normalize)
        .filter(|s| !s.is_empty())
        .collect();
    if urls.is_empty() {
        return;
    }
    if !forward
        && !urls
            .iter()
            .any(|s| archive(s) || s.starts_with("http://") || s.starts_with("https://"))
    {
        for (i, s) in urls.iter().enumerate() {
            command(
                p.h,
                &["loadfile", s, if i == 0 { "replace" } else { "append" }],
            );
        }
        return;
    }
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("stream.ts");
    let temp = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(".tmp")
        .join(format!(
            "stream-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
    if let Err(e) = std::fs::create_dir_all(&temp) {
        p.status = e.to_string();
        return;
    }
    let bun = std::env::var_os("MYVID_BUN")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                .join(".bun/bin/bun")
        });
    let mut cmd = Command::new(if bun.is_file() { bun } else { "bun".into() });
    cmd.env("TMPDIR", &temp)
        .arg(script)
        .arg(if forward { "forward" } else { "normal" })
        .args(&urls)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    match cmd.spawn() {
        Ok(mut child) => {
            let out = child.stdout.take().unwrap();
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || {
                for line in BufReader::new(out).lines().map_while(Result::ok) {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            });
            p.adapter = Some(Adapter { child, rx, temp });
            p.status = "Opening stream...".into();
        }
        Err(e) => {
            let _ = std::fs::remove_dir_all(temp);
            p.status = e.to_string()
        }
    }
}
#[no_mangle]
pub extern "C" fn my_poll(p: *mut c_void) -> *mut c_char {
    let p = player(p);
    if let Some(a) = &p.adapter {
        for line in a.rx.try_iter() {
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                if let Some(url) = v["url"].as_str() {
                    let mode = if p.pending.is_empty() {
                        "replace"
                    } else {
                        "append"
                    };
                    command(p.h, &["loadfile", url, mode]);
                    p.pending.push(url.into());
                    p.status.clear();
                } else if let Some(e) = v["error"].as_str() {
                    p.status = e.into();
                }
            }
        }
    }
    cs(&p.status).into_raw()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn urls() {
        assert_eq!(
            normalize(" www.example.org/a b "),
            "https://www.example.org/a%20b"
        );
        assert_eq!(normalize("https://a/b c"), "https://a/b%20c");
        assert!(archive("https://a/B.ZIP?x=1"));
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
fn api(args: &[&str]) -> Result<Value, String> {
    let key = std::env::var("OPENSUBTITLES_API_KEY").map_err(|_| {
        "Set OPENSUBTITLES_API_KEY to your OpenSubtitles application key.".to_string()
    })?;
    use std::io::Write;
    let mut headers = vec![
        format!("Api-Key: {key}"),
        "User-Agent: myvid v0.1.0".into(),
        "Accept: application/json".into(),
    ];
    if let Ok(token) = std::env::var("OPENSUBTITLES_TOKEN") {
        headers.push(format!("Authorization: Bearer {token}"));
    }
    if headers.iter().any(|h| h.contains(['\r', '\n', '"', '\\'])) {
        return Err("Invalid OpenSubtitles credential".into());
    }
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
        for header in headers {
            writeln!(stdin, "header = \"{header}\"").map_err(|e| e.to_string())?;
        }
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
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(".tmp/subtitles");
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
