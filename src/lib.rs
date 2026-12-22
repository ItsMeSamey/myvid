#[cfg(feature = "native-decoder")]
mod cuda_gl;
#[cfg(feature = "native-decoder")]
mod native;
#[cfg(feature = "native-decoder")]
mod native_bridge;
mod transport;
use serde_json::Value;
use std::{
    ffi::{c_char, c_int, c_void, CStr, CString},
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    ptr,
    sync::{
        mpsc::{self, Receiver, Sender},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};
type Handle = *mut c_void;
#[link(name = "mpv")]
extern "C" {
    fn mpv_create() -> Handle;
    fn mpv_initialize(h: Handle) -> c_int;
    fn mpv_set_option_string(h: Handle, k: *const c_char, v: *const c_char) -> c_int;
    fn mpv_command_async(h: Handle, id: u64, args: *const *const c_char) -> c_int;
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
    child: Option<Child>,
    rx: Receiver<String>,
    temp: std::path::PathBuf,
}
impl Drop for Adapter {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_dir_all(&self.temp);
    }
}
struct Player {
    h: Handle,
    adapter: Option<Adapter>,
    status: String,
    pending: Vec<String>,
    names: std::collections::HashMap<String, String>,
    subtitles: std::collections::HashMap<String, Vec<String>>,
    loaded_subs: std::collections::HashSet<String>,
    loaded_path: String,
}
enum Work {
    Open(String, bool),
    Loaded,
    Stop,
}
struct Frontend {
    h: Handle,
    tx: Sender<Work>,
    snapshot: Arc<Mutex<(String, String)>>,
    worker: Option<thread::JoinHandle<()>>,
}
fn frontend<'a>(p: *mut c_void) -> &'a Frontend {
    unsafe { &*p.cast::<Frontend>() }
}
// The worker owns all mutable stream state. libmpv handles are thread-safe.
unsafe impl Send for Player {}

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
        ("volume-max", "200"),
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
    if std::env::var_os("MYVID_QUIET_TEST").is_some() {
        opt(h, "volume", "5");
        opt(h, "ao", "null");
    }
    if std::env::var_os("MYVID_HEADLESS_TEST").is_some() {
        opt(h, "vo", "null");
        opt(h, "ao", "null");
        opt(h, "hwdec", "no");
    }
    if let Ok(hwdec) = std::env::var("MYVID_HWDEC") {
        opt(h, "hwdec", &hwdec);
    }
    if unsafe { mpv_initialize(h) } < 0 {
        unsafe { mpv_terminate_destroy(h) };
        return ptr::null_mut();
    }
    let mut state = Player {
        h,
        adapter: None,
        status: String::new(),
        pending: vec![],
        names: Default::default(),
        subtitles: Default::default(),
        loaded_subs: Default::default(),
        loaded_path: String::new(),
    };
    let (tx, rx) = mpsc::channel();
    let snapshot = Arc::new(Mutex::new((String::new(), String::new())));
    let output = snapshot.clone();
    let worker = thread::spawn(move || {
        loop {
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(Work::Open(raw, forward)) => open_player(&mut state, &raw, forward),
                Ok(Work::Loaded) => loaded_player(&mut state),
                Ok(Work::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            poll_player(&mut state);
            let source = state
                .names
                .get(&state.loaded_path)
                .unwrap_or(&state.loaded_path)
                .clone();
            if let Ok(mut out) = output.lock() {
                *out = (state.status.clone(), source);
            }
        }
        drop(state);
    });
    Box::into_raw(Box::new(Frontend {
        h,
        tx,
        snapshot,
        worker: Some(worker),
    }))
    .cast()
}
#[no_mangle]
pub extern "C" fn my_handle(p: *mut c_void) -> Handle {
    frontend(p).h
}
#[no_mangle]
pub extern "C" fn my_drop(p: *mut c_void) {
    if !p.is_null() {
        let mut p = unsafe { Box::from_raw(p.cast::<Frontend>()) };
        let _ = p.tx.send(Work::Stop);
        if let Some(worker) = p.worker.take() {
            let _ = worker.join();
        }
        unsafe {
            mpv_terminate_destroy(p.h);
        }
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
    let a: Vec<_> = args.iter().map(|s| cs(s)).collect();
    let ptrs: Vec<_> = a
        .iter()
        .map(|s| s.as_ptr())
        .chain(std::iter::once(ptr::null()))
        .collect();
    unsafe { mpv_command_async(frontend(p).h, 0, ptrs.as_ptr()) }
}
#[no_mangle]
pub extern "C" fn my_prop(p: *mut c_void, k: *const c_char) -> *mut c_char {
    let p = frontend(p);
    let k = input(k);
    if k == "subtitle-source" {
        return cs(&p.snapshot.lock().unwrap().1).into_raw();
    }
    cs(&prop(p.h, &k)).into_raw()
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
    let _ = frontend(p).tx.send(Work::Open(input(raw), forward));
}
fn runtime_script() -> std::path::PathBuf {
    if let Some(path) = std::env::var_os("MYVID_STREAM_SCRIPT") {
        return path.into();
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(prefix) = exe.parent().and_then(|p| p.parent()) {
            let path = prefix.join("share/myvid/stream.ts");
            if path.is_file() {
                return path;
            }
        }
    }
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("stream.ts")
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
fn open_player(p: &mut Player, raw: &str, forward: bool) {
    command(p.h, &["stop"]);
    p.adapter = None;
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
    if !forward
        && !urls.iter().any(|s| {
            archive(s)
                || ((s.starts_with("http://") || s.starts_with("https://"))
                    && !matches!(
                        s.split(['?', '#']).next().unwrap_or("").rsplit('.').next(),
                        Some("m3u8" | "mpd")
                    ))
        })
    {
        for (i, s) in urls.iter().enumerate() {
            command(
                p.h,
                &["loadfile", s, if i == 0 { "replace" } else { "append" }],
            );
        }
        return;
    }
    let script = runtime_script();
    let temp = cache_root().join(format!(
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
    if urls
        .iter()
        .all(|s| !s.starts_with("http://") && !s.starts_with("https://"))
    {
        let (tx, rx) = mpsc::channel();
        let root = temp.clone();
        thread::spawn(move || {
            for (i, url) in urls.iter().enumerate() {
                if !archive(url) {
                    let _ = tx
                        .send(serde_json::json!({"url":url,"name":url,"direct":true}).to_string());
                    continue;
                }
                match transport::extract(std::path::Path::new(url), &root.join(i.to_string()), 0) {
                    Ok(entries) => {
                        let is_sub = |n: &str| {
                            matches!(
                                n.rsplit('.')
                                    .next()
                                    .unwrap_or("")
                                    .to_ascii_lowercase()
                                    .as_str(),
                                "srt" | "ass" | "ssa" | "vtt"
                            )
                        };
                        for (name, path) in &entries {
                            if is_sub(name) {
                                continue;
                            }
                            let _ =
                                tx.send(serde_json::json!({"url":path,"name":name}).to_string());
                            let stem = name
                                .rsplit_once('.')
                                .map(|x| x.0)
                                .unwrap_or(name)
                                .to_lowercase();
                            for (sub, subpath) in &entries {
                                if is_sub(sub)
                                    && sub.to_lowercase().starts_with(&(stem.clone() + "."))
                                {
                                    let _ = tx.send(
                                        serde_json::json!({"media":path,"sub":subpath}).to_string(),
                                    );
                                }
                            }
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(serde_json::json!({"error":e}).to_string());
                    }
                }
            }
        });
        p.adapter = Some(Adapter {
            child: None,
            rx,
            temp,
        });
        p.status = "Opening archive...".into();
        return;
    }
    let bun = std::env::var_os("MYVID_BUN")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                .join(".bun/bin/bun")
        });
    let mut cmd = Command::new(
        if std::env::var_os("MYVID_BUN").is_some()
            || !std::path::Path::new("/usr/bin/bun").is_file() && bun.is_file()
        {
            bun
        } else {
            "bun".into()
        },
    );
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
            p.adapter = Some(Adapter {
                child: Some(child),
                rx,
                temp,
            });
            p.status = "Opening stream...".into();
        }
        Err(e) => {
            let _ = std::fs::remove_dir_all(temp);
            p.status = e.to_string()
        }
    }
}
fn load(p: &mut Player, url: &str, mode: &str, direct: bool) {
    if direct && (url.starts_with("http://") || url.starts_with("https://")) {
        let reconnect="reconnect=1,reconnect_on_network_error=1,reconnect_on_http_error=5xx,reconnect_delay_max=5,reconnect_max_retries=3";
        let options = format!("stream-lavf-o=%{}%{}", reconnect.len(), reconnect);
        if command(p.h, &["loadfile", url, mode, "-1", &options]) < 0 {
            command(p.h, &["loadfile", url, mode]);
        }
    } else {
        command(p.h, &["loadfile", url, mode]);
    }
}
fn attach_subs(p: &mut Player) {
    let path = prop(p.h, "path");
    if path.is_empty() || path != p.loaded_path {
        return;
    }
    if let Some(subs) = p.subtitles.get(&path) {
        for sub in subs {
            if !p.loaded_subs.contains(sub) {
                let sid = prop(p.h, "sid");
                let mode = if sid.is_empty() || sid == "no" {
                    "select"
                } else {
                    "auto"
                };
                let rc = command(p.h, &["sub-add", sub, mode]);
                if rc >= 0 {
                    p.loaded_subs.insert(sub.clone());
                } else {
                    eprintln!("Archive subtitle load failed: {rc}");
                }
            }
        }
    }
}
#[no_mangle]
pub extern "C" fn my_loaded(p: *mut c_void) {
    let _ = frontend(p).tx.send(Work::Loaded);
}
fn loaded_player(p: &mut Player) {
    p.loaded_subs.clear();
    p.loaded_path = prop(p.h, "path");
    attach_subs(p);
}
#[no_mangle]
pub extern "C" fn my_poll(p: *mut c_void) -> *mut c_char {
    cs(&frontend(p).snapshot.lock().unwrap().0).into_raw()
}
fn poll_player(p: &mut Player) {
    let mut done = false;
    let messages: Vec<_> = p
        .adapter
        .as_ref()
        .map(|a| a.rx.try_iter().collect())
        .unwrap_or_default();
    for line in messages {
        if let Ok(v) = serde_json::from_str::<Value>(&line) {
            if let Some(url) = v["url"].as_str() {
                let mode = if p.pending.is_empty() {
                    "replace"
                } else {
                    "append"
                };
                if let Some(name) = v["name"].as_str() {
                    p.names.insert(url.into(), name.into());
                }
                load(p, url, mode, v["direct"].as_bool().unwrap_or(false));
                if let Some(name) = v["name"].as_str() {
                    let index = prop(p.h, "playlist-count").parse::<usize>().unwrap_or(0);
                    if index > 0 {
                        command(
                            p.h,
                            &["set", &format!("playlist/{}/title", index - 1), name],
                        );
                    }
                }
                p.pending.push(url.into());
                p.status.clear();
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
        p.adapter = None;
    } else if let Some(a) = p.adapter.as_mut() {
        if let Some(child) = a.child.as_mut() {
            if let Ok(Some(status)) = child.try_wait() {
                if !status.success() {
                    p.status = format!("Stream adapter exited: {status}");
                    p.adapter = None;
                }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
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
