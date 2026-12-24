//! OpenSubtitles REST v1 integration. Independent implementation of the same
//! documented service VLC Android uses; no VLC credentials or code reused.
use crate::{
    cache_root,
    subtitle_config::Profile,
    transport::{bounded_http, HttpResponse},
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Read, Seek, SeekFrom, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex, OnceLock,
    },
    time::Duration,
};

const MAIN: &str = "api.opensubtitles.com";
const VIP: &str = "vip-api.opensubtitles.com";
const JSON_LIMIT: usize = 2 * 1024 * 1024;
const FILE_LIMIT: usize = 10 * 1024 * 1024;

#[derive(Clone)]
struct Auth {
    key: String,
    token: String,
    host: &'static str,
}
impl Default for Auth {
    fn default() -> Self {
        Self {
            key: String::new(),
            token: String::new(),
            host: MAIN,
        }
    }
}
static AUTH: OnceLock<Mutex<Auth>> = OnceLock::new();
static AUTH_GENERATION: AtomicU64 = AtomicU64::new(0);
static DOWNLOAD: Mutex<()> = Mutex::new(());
fn profile() -> &'static Profile {
    static PROFILE: OnceLock<Profile> = OnceLock::new();
    PROFILE.get_or_init(|| {
        #[cfg(test)]
        { Profile::default() }
        #[cfg(not(test))]
        { crate::subtitle_config::load() }
    })
}
fn auth() -> &'static Mutex<Auth> {
    AUTH.get_or_init(|| {
        Mutex::new(Auth {
            key: std::env::var("OPENSUBTITLES_API_KEY")
                .ok()
                .filter(|k| !k.is_empty())
                .unwrap_or_else(|| {
                    profile().key.clone()
                }),
            token: std::env::var("OPENSUBTITLES_TOKEN").unwrap_or_default(),
            host: MAIN,
        })
    })
}
fn headers(a: &Auth, post: bool) -> Result<Vec<String>, String> {
    headers_with(a, post, profile())
}
fn headers_with(a: &Auth, post: bool, p: &Profile) -> Result<Vec<String>, String> {
    if a.key.is_empty() {
        return Err("MyVid needs a registered OpenSubtitles application key. Import your private subtitle configuration, set OPENSUBTITLES_API_KEY or configure an application key. A user account is not required.".into());
    }
    for token in [&a.key, &a.token] {
        if token.len() > 8192 || token.bytes().any(|b| b <= 32 || b == 127) {
            return Err("Invalid OpenSubtitles credential".into());
        }
    }
    let mut h = vec![
        format!("Api-Key: {}", a.key),
        format!("User-Agent: {}", p.user_agent),
        format!("Accept: {}", p.accept),
    ];
    if !a.token.is_empty() {
        h.push(format!("Authorization: {} {}", p.authorization_prefix.trim(), a.token));
    }
    if post {
        h.push(format!("Content-Type: {}", p.content_type));
    }
    Ok(h)
}
fn encode(s: &str) -> String {
    const HEX: &[u8] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b',') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 15) as usize] as char);
        }
    }
    out
}
fn query_url(host: &str, endpoint: &str, params: &BTreeMap<&str, String>) -> String {
    let mut url = format!("https://{host}/api/v1/{endpoint}");
    for (i, (k, v)) in params.iter().enumerate() {
        url.push(if i == 0 { '?' } else { '&' });
        url.push_str(k);
        url.push('=');
        url.push_str(&encode(v));
    }
    url
}
fn safe_url(url: &str) -> Option<(&str, &str)> {
    if url.len() > 16384 || url.bytes().any(|c| c <= 32 || c == 127 || c == b'\\') {
        return None;
    }
    let rest = url.strip_prefix("https://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let host = &rest[..end];
    let path = &rest[end..];
    if host.is_empty()
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        || !path.starts_with('/')
        || path.contains('#')
    {
        return None;
    }
    Some((host, path))
}
fn api_redirect(host: &str, location: &str) -> Option<String> {
    if location.starts_with("/api/v1/")
        && !location.bytes().any(|b| b <= 32 || b == 127 || b == b'\\')
    {
        return Some(format!("https://{host}{location}"));
    }
    safe_url(location)
        .filter(|(h, p)| *h == host && p.starts_with("/api/v1/"))
        .map(|_| location.to_owned())
}
fn provider_download(url: &str) -> bool {
    safe_url(url).is_some_and(|(host, path)| {
        (host == "opensubtitles.com"
            || host.ends_with(".opensubtitles.com")
            || host == "opensubtitles.org"
            || host.ends_with(".opensubtitles.org"))
            && path.len() > 1
    })
}
fn native(
    url: &str,
    h: &[String],
    post: Option<&[u8]>,
    limit: usize,
) -> Result<HttpResponse, String> {
    bounded_http(url, h, post, limit, false)
}
fn api(
    a: &Auth,
    endpoint: &str,
    params: &BTreeMap<&str, String>,
    body: Option<&Value>,
    request: &mut impl FnMut(&str, &[String], Option<&[u8]>, usize) -> Result<HttpResponse, String>,
) -> Result<Value, String> {
    let h = headers(a, body.is_some())?;
    let bytes = body.map(|b| serde_json::to_vec(b).unwrap_or_default());
    let mut url = query_url(a.host, endpoint, params);
    let mut redirected = false;
    let mut retried = false;
    loop {
        let response = request(&url, &h, bytes.as_deref(), JSON_LIMIT)?;
        if body.is_none() && !redirected && matches!(response.status, 301 | 302 | 307 | 308) {
            url = response
                .header("location")
                .and_then(|s| api_redirect(a.host, s))
                .ok_or("OpenSubtitles returned an unsafe redirect")?;
            redirected = true;
            continue;
        }
        if body.is_none() && !retried && response.status == 429 {
            if let Some(delay) = response
                .header("retry-after")
                .and_then(|s| s.parse::<u64>().ok())
                .filter(|n| *n <= 3)
            {
                retried = true;
                std::thread::sleep(Duration::from_secs(delay));
                continue;
            }
        }
        let v = serde_json::from_slice::<Value>(&response.body);
        if !(200..300).contains(&response.status) {
            let message = v
                .ok()
                .and_then(|v| v["message"].as_str().map(str::to_owned))
                .unwrap_or_else(|| match response.status {
                    401 => "OpenSubtitles authentication expired or invalid".into(),
                    403 => "OpenSubtitles application key or account was rejected".into(),
                    429 => "OpenSubtitles request limit reached; try again later".into(),
                    n => format!("OpenSubtitles HTTP {n}"),
                });
            // Do not surface credentials if a server quotes a rejected header.
            let mut message = message;
            for secret in [&a.key, &a.token] {
                if !secret.is_empty() { message = message.replace(secret, "[redacted]"); }
            }
            return Err(message.chars().take(300).collect());
        }
        return v.map_err(|_| "Invalid OpenSubtitles JSON response".into());
    }
}
fn login(
    a: &Auth,
    user: &str,
    password: &str,
    request: &mut impl FnMut(&str, &[String], Option<&[u8]>, usize) -> Result<HttpResponse, String>,
) -> Result<(Auth, Value), String> {
    let base = Auth {
        key: a.key.clone(),
        token: String::new(),
        host: MAIN,
    };
    let v = api(
        &base,
        "login",
        &BTreeMap::new(),
        Some(&json!({"username":user,"password":password})),
        request,
    )?;
    let token = v["token"]
        .as_str()
        .filter(|t| !t.is_empty())
        .ok_or("Login did not return a token")?;
    let host = match v["base_url"].as_str().unwrap_or(MAIN) {
        MAIN => MAIN,
        VIP => VIP,
        _ => return Err("Invalid OpenSubtitles login domain".into()),
    };
    let next = Auth {
        key: a.key.clone(),
        token: token.to_owned(),
        host,
    };
    headers(&next, false)?;
    Ok((
        next,
        json!({"message":format!("Signed in. Daily download limit: {}",v["user"]["allowed_downloads"].as_i64().unwrap_or(0))}),
    ))
}
pub fn configure(key: &str, user: &str, password: &str) -> Result<Value, String> {
    let generation = AUTH_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    let mut a = auth()
        .lock()
        .map_err(|_| "Subtitle settings unavailable")?
        .clone();
    if !key.trim().is_empty() {
        a.key = key.trim().to_owned();
        a.token.clear();
        a.host = MAIN;
    }
    headers(&a, false)?;
    let message = if !user.trim().is_empty() {
        let (next, v) = login(&a, user.trim(), password, &mut native)?;
        a = next;
        v
    } else {
        json!({"message":"MyVid application key configured for this session."})
    };
    let mut current = auth().lock().map_err(|_| "Subtitle settings unavailable")?;
    if AUTH_GENERATION.load(Ordering::Acquire) != generation {
        return Err("Subtitle account configuration superseded".into());
    }
    *current = a;
    Ok(message)
}

// Linux open flags; match the private configuration's secure-open policy
// without adding a new dependency. Media may legitimately be a symlink to a
// regular file, but a path replaced by a FIFO must not block a hash worker.
const OPEN_NONBLOCK: i32 = 0x800;
const OPEN_NOFOLLOW: i32 = 0x20000;
fn unchanged_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    a.is_file() && b.is_file() && a.dev() == b.dev() && a.ino() == b.ino()
        && a.len() == b.len() && a.mtime() == b.mtime()
        && a.mtime_nsec() == b.mtime_nsec() && a.ctime() == b.ctime()
        && a.ctime_nsec() == b.ctime_nsec()
}

pub fn movie_hash(path: &str) -> Option<String> {
    if path.starts_with("http://") || path.starts_with("https://") {
        return None;
    }
    let expected = std::fs::metadata(path).ok()?;
    if !expected.is_file() || expected.len() < 131072 {
        return None;
    }
    let mut file = std::fs::OpenOptions::new().read(true)
        .custom_flags(OPEN_NONBLOCK).open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !unchanged_file(&expected, &metadata) {
        return None;
    }
    let size = metadata.len();
    let mut sum = size;
    let mut buf = [0u8; 65536];
    for pos in [0, size - 65536] {
        file.seek(SeekFrom::Start(pos)).ok()?;
        file.read_exact(&mut buf).ok()?;
        for bytes in buf.chunks_exact(8) {
            sum = sum.wrapping_add(u64::from_le_bytes(bytes.try_into().ok()?));
        }
    }
    if !unchanged_file(&metadata, &file.metadata().ok()?)
        || !unchanged_file(&metadata, &std::fs::metadata(path).ok()?)
    {
        return None;
    }
    Some(format!("{sum:016x}"))
}
fn decode_percent(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(a), Some(b)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            ) {
                out.push((a * 16 + b) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
fn episode_token(word: &str) -> Option<(u32, u32)> {
    let word = word.to_ascii_lowercase();
    let (s, e) = word.strip_prefix('s')?.split_once('e')?;
    let (s, e) = (s.parse::<u32>().ok()?, e.parse::<u32>().ok()?);
    (s <= 999 && e <= 9999).then_some((s, e))
}
// Only an actual title tag or a named media file is a subtitle query.
// Never prefill an endpoint identifier, signed URL, query string or path.
pub(crate) fn title_from(path:&str,display:&str,metadata_title:bool)->(String,Option<(u32,u32)>){
    let remote=path.starts_with("http://")||path.starts_with("https://");
    let raw=if remote{
        let route=path.split(['?','#']).next().unwrap_or("");
        decode_percent(route.rsplit('/').next().unwrap_or(""))
    }else{
        Path::new(path).file_name().and_then(|p|p.to_str()).unwrap_or("").to_owned()
    };
    let safe=|text:&str|!text.is_empty()&&text.len()<=512&&!text.chars().any(char::is_control)
        &&!text.contains("://")&&!text.contains('\\')&&!text.starts_with('/')&&!text.contains('=');
    let extension=Path::new(&raw).extension().and_then(|e|e.to_str()).unwrap_or("").to_ascii_lowercase();
    let named=!remote||matches!(extension.as_str(),"mkv"|"mp4"|"webm"|"mov"|"avi"|"m4v"|"ts"|"mpg"|"mpeg"|"wmv"|"vob"|"m2ts"|"mp3"|"m4a"|"aac"|"flac"|"ogg"|"wav");
    let stem=Path::new(&raw).file_stem().and_then(|p|p.to_str()).unwrap_or("");
    let mut title=Vec::new();
    let mut episode=None;
    if named&&safe(&raw)&&!raw.contains(['?','#','/']){
        for word in stem.split(|c:char|c=='.'||c=='_'||c.is_whitespace()).filter(|w|!w.is_empty()){
            if let Some(e)=episode_token(word){episode=Some(e);break;}
            let lower=word.to_ascii_lowercase();
            if !title.is_empty()&&matches!(lower.as_str(),
                "720p"|"1080p"|"2160p"|"480p"|"x264"|"x265"|"h264"|"h265"|"hevc"|"bluray"|"webrip"|"web-dl"|"hdr"|"remux"){break;}
            title.push(word);
        }
    }
    let tag=display.trim();
    if metadata_title&&safe(tag)&&(tag!=path){
        return (tag.to_owned(),episode);
    }
    let title=title.join(" ");
    let lower=title.to_ascii_lowercase();
    let generic=matches!(lower.as_str(),"movie"|"video"|"media"|"stream"|"index"|"master"|"manifest"|"download"|"file"|"playlist");
    let opaque=remote&&(!title.chars().any(char::is_alphabetic)||
        (title.len()>=16&&title.bytes().all(|b|b.is_ascii_hexdigit()))||
        (stem.len()>24&&stem.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'-'|b'_'))&&stem.bytes().any(|b|b.is_ascii_digit())));
    (if generic||opaque{String::new()}else{title},episode)
}
fn language_codes(input: &str) -> Result<String, String> {
    let mut codes = BTreeSet::new();
    for raw in input.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let code = raw.to_ascii_lowercase();
        if code.len() > 12
            || !code.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
            || code.starts_with('-')
            || code.ends_with('-')
        {
            return Err("Use language codes such as en, fr or pt-br separated by commas".into());
        }
        codes.insert(code);
    }
    Ok(codes.into_iter().collect::<Vec<_>>().join(","))
}
fn add_number(
    params: &mut BTreeMap<&'static str, String>,
    name: &'static str,
    manual: &str,
    max: u32,
) -> Result<(), String> {
    if manual.trim().is_empty(){return Ok(());}
    let n=manual.trim().parse::<u32>().map_err(|_|format!("Invalid {name}"))?;
    if n>max{return Err(format!("Invalid {name}"));}
    params.insert(name,n.to_string());Ok(())
}
fn search_with(
    a: &Auth,
    query: &str,
    hash: &str,
    lang: &str,
    season: &str,
    episode: &str,
    hi: bool,
    page: u32,
    request: &mut impl FnMut(&str, &[String], Option<&[u8]>, usize) -> Result<HttpResponse, String>,
) -> Result<Value, String> {
    if !(1..=100).contains(&page) {
        return Err("Invalid subtitle result page".into());
    }
    let mut params = BTreeMap::new();
    let lang = language_codes(lang)?;
    if !lang.is_empty() {
        params.insert("languages", lang);
    }
    // Match VLC Android: ordinary search includes SDH; switch requests SDH only.
    if hi {
        params.insert("hearing_impaired", "only".into());
    }
    let title=query.trim();
    if title.len()>512{return Err("Subtitle title is too long".into());}
    if !title.is_empty(){params.insert("query",title.to_owned());}
    let hash=hash.trim();
    if !hash.is_empty(){
        if hash.len()!=16||!hash.bytes().all(|b|b.is_ascii_hexdigit()){
            return Err("Invalid movie hash".into());
        }
        params.insert("moviehash",hash.to_ascii_lowercase());
    }
    if !params.contains_key("query")&&!params.contains_key("moviehash"){
        return Err("Enter a movie or episode title, or include its movie hash".into());
    }
    add_number(&mut params,"season_number",season,999)?;
    add_number(&mut params,"episode_number",episode,9999)?;
    if page > 1 {
        params.insert("page", page.to_string());
    }
    let mut v = api(a, "subtitles", &params, None, request)?;
    if let Some(results) = v["data"].as_array_mut() {
        results.sort_by(|a, b| {
            let rank = |v: &Value| {
                (
                    v["attributes"]["moviehash_match"]
                        .as_bool()
                        .unwrap_or(false),
                    v["attributes"]["download_count"].as_u64().unwrap_or(0),
                )
            };
            rank(b).cmp(&rank(a))
        });
    } else {
        return Err("Invalid subtitle results".into());
    }
    Ok(v)
}
pub fn search(
    query: &str,
    hash: &str,
    lang: &str,
    season: &str,
    episode: &str,
    hi: bool,
    page: u32,
) -> Result<Value, String> {
    let a = auth()
        .lock()
        .map_err(|_| "Subtitle settings unavailable")?
        .clone();
    search_with(
        &a,
        query,
        hash,
        lang,
        season,
        episode,
        hi,
        page,
        &mut native,
    )
}
fn subtitle_ext(name: &str) -> Option<String> {
    let ext = Path::new(name).extension()?.to_str()?.to_ascii_lowercase();
    matches!(ext.as_str(), "srt" | "ass" | "ssa" | "vtt" | "sub").then_some(ext)
}
fn valid_subtitle(ext: &str, data: &[u8]) -> bool {
    if data.is_empty() || data.len() > FILE_LIMIT {
        return false;
    }
    let Ok(text) = std::str::from_utf8(data) else {
        return false;
    };
    let text = text.trim_start_matches('\u{feff}').trim_start();
    if text.starts_with('<') || text.starts_with("[{") {
        return false;
    }
    match ext {
        "srt" => text.lines().any(|l| l.contains("-->") && l.contains(':')),
        "vtt" => text.starts_with("WEBVTT"),
        "ass" | "ssa" => {
            text.lines()
                .any(|l| l.trim().eq_ignore_ascii_case("[events]"))
                && text
                    .lines()
                    .any(|l| l.trim_start().starts_with("Dialogue:"))
        }
        "sub" => text.lines().any(|l| l.starts_with('{') && l.contains("}{")),
        _ => false,
    }
}
fn valid_cached_subtitle(path: &Path, ext: &str) -> Option<()> {
    // Open before trusting descriptor metadata. A same-user cache path can
    // be replaced while we inspect it; never follow a symlink or block on a
    // FIFO, and cap the actual read even if the file grows after fstat().
    let expected = std::fs::symlink_metadata(path).ok()?;
    if !expected.is_file() || expected.len() > FILE_LIMIT as u64 {
        return None;
    }
    let file = std::fs::OpenOptions::new().read(true)
        .custom_flags(OPEN_NOFOLLOW | OPEN_NONBLOCK).open(path).ok()?;
    let before = file.metadata().ok()?;
    if !unchanged_file(&expected, &before) {
        return None;
    }
    if !read_cached_subtitle(&file, &before, ext)
        || !unchanged_file(&before, &std::fs::symlink_metadata(path).ok()?)
    {
        return None;
    }
    Some(())
}

fn read_cached_subtitle(file: &std::fs::File, before: &std::fs::Metadata, ext: &str) -> bool {
    let mut data = Vec::new();
    file.take(FILE_LIMIT as u64 + 1).read_to_end(&mut data).is_ok()
        && valid_subtitle(ext, &data)
        && file.metadata().is_ok_and(|after| unchanged_file(before, &after))
}

fn cached_subtitle(base: &Path, id: u64) -> Option<PathBuf> {
    for ext in ["srt", "ass", "ssa", "vtt", "sub"] {
        let p = base.join(format!("{id}.{ext}"));
        if valid_cached_subtitle(&p, ext).is_some() {
            return Some(p);
        }
    }
    None
}
fn download_with(
    a: &Auth,
    id: u64,
    base: &Path,
    request: &mut impl FnMut(&str, &[String], Option<&[u8]>, usize) -> Result<HttpResponse, String>,
) -> Result<PathBuf, String> {
    if let Some(p) = cached_subtitle(base, id) {
        return Ok(p);
    }
    let value = api(
        a,
        "download",
        &BTreeMap::new(),
        Some(&json!({"file_id":id})),
        request,
    )?;
    let mut url = value["link"]
        .as_str()
        .ok_or("No subtitle download link")?
        .to_owned();
    let ext = subtitle_ext(value["file_name"].as_str().unwrap_or("subtitle.srt"))
        .ok_or("Unsupported subtitle format")?;
    let h = vec![format!("User-Agent: {}", profile().user_agent)];
    let mut data = None;
    for _ in 0..4 {
        if !provider_download(&url) {
            return Err("Invalid OpenSubtitles download link".into());
        }
        // Signed static file URL: never send API key, login or bearer token.
        let response = request(&url, &h, None, FILE_LIMIT)?;
        if matches!(response.status, 301 | 302 | 303 | 307 | 308) {
            let loc = response
                .header("location")
                .ok_or("Missing download redirect")?;
            url = if loc.starts_with('/') && !loc.starts_with("//") {
                format!("https://{}{}", safe_url(&url).unwrap().0, loc)
            } else {
                loc.to_owned()
            };
            continue;
        }
        if !(200..300).contains(&response.status) {
            return Err(format!("Subtitle download HTTP {}", response.status));
        }
        data = Some(response.body);
        break;
    }
    let data = data.ok_or("Too many subtitle download redirects")?;
    if !valid_subtitle(&ext, &data) {
        return Err("Downloaded file is not a supported UTF-8 subtitle".into());
    }
    std::fs::create_dir_all(base).map_err(|e| e.to_string())?;
    let path = base.join(format!("{id}.{ext}"));
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let temp = base.join(format!(
        ".{id}.part-{}-{}",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| -> std::io::Result<()> {
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        out.write_all(&data)?;
        drop(out);
        std::fs::rename(&temp, &path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result.map_err(|e| e.to_string())?;
    Ok(path)
}
pub fn download(raw: &str) -> Result<String, String> {
    let id = raw
        .parse::<u64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or("Invalid subtitle file ID")?;
    let _guard = DOWNLOAD
        .lock()
        .map_err(|_| "Subtitle download unavailable")?;
    let a = auth()
        .lock()
        .map_err(|_| "Subtitle settings unavailable")?
        .clone();
    let path = download_with(&a, id, &cache_root().join("subtitles"), &mut native)?;
    Ok(path.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn test_root() -> PathBuf {
        static ID: AtomicU64 = AtomicU64::new(0);
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(".tmp")
            .join(format!(
                "sub-fixture-{}-{}",
                std::process::id(),
                ID.fetch_add(1, Ordering::Relaxed)
            ))
    }
    fn reply(status: u16, value: Value) -> HttpResponse {
        HttpResponse {
            status,
            headers: vec![],
            body: serde_json::to_vec(&value).unwrap(),
        }
    }
    fn auth_test() -> Auth {
        Auth {
            key: "example-key".into(),
            token: "example-token".into(),
            host: MAIN,
        }
    }
    #[test]
    fn actual_libcurl_bounded_exchange_and_no_implicit_redirect() {
        use std::{
            io::{BufRead, BufReader},
            net::TcpListener,
            thread,
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let root = format!("http://{}", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            for request in 0..3 {
                let (mut peer, _) = listener.accept().unwrap();
                peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                let mut reader = BufReader::new(&mut peer);
                let mut first = String::new();
                reader.read_line(&mut first).unwrap();
                let mut length = 0usize;
                let mut has_key = false;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.trim().split_once(':') {
                        if k.eq_ignore_ascii_case("Content-Length") {
                            length = v.trim().parse().unwrap();
                        }
                        if k.eq_ignore_ascii_case("Api-Key") && v.trim() == "fixture" {
                            has_key = true;
                        }
                    }
                }
                let mut data = vec![0; length];
                reader.read_exact(&mut data).unwrap();
                drop(reader);
                match request {
                    0 => {
                        assert!(first.starts_with("POST /login "));
                        assert!(has_key);
                        assert_eq!(
                            serde_json::from_slice::<Value>(&data).unwrap()["test"],
                            "quote\nline"
                        );
                        peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}").unwrap();
                    }
                    1 => {
                        assert!(first.starts_with("GET /redirect "));
                        peer.write_all(b"HTTP/1.1 302 Found\r\nLocation: https://evil.invalid/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                    }
                    _ => {
                        assert!(first.starts_with("GET /large "));
                        let _=peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 32\r\nConnection: close\r\n\r\n12345678901234567890123456789012");
                    }
                }
            }
        });
        let body = serde_json::to_vec(&json!({"test":"quote\nline"})).unwrap();
        let sent = bounded_http(
            &format!("{root}/login"),
            &[
                "Api-Key: fixture".into(),
                "Content-Type: application/json".into(),
            ],
            Some(&body),
            100,
            true,
        )
        .unwrap();
        assert_eq!(sent.status, 200);
        assert_eq!(
            serde_json::from_slice::<Value>(&sent.body).unwrap()["ok"],
            true
        );
        let redirect = bounded_http(&format!("{root}/redirect"), &[], None, 100, true).unwrap();
        assert_eq!(redirect.status, 302);
        assert_eq!(redirect.header("location"), Some("https://evil.invalid/"));
        assert!(bounded_http(&format!("{root}/large"), &[], None, 8, true).is_err());
        server.join().unwrap();
    }
    #[test]
    fn registered_application_search_and_download_need_no_account() {
        let profile = Profile { key: "fixture-key".into(), user_agent: "Fixture v2".into(), accept: "application/json".into(), content_type: "application/json".into(), authorization_prefix: "Bearer ".into() };
        let a = Auth { key: profile.key.clone(), ..Default::default() };
        let h = headers_with(&a, false, &profile).unwrap();
        assert_eq!(h, ["Api-Key: fixture-key", "User-Agent: Fixture v2", "Accept: application/json"]);
        let h = headers_with(&a, true, &profile).unwrap();
        assert_eq!(h.last().unwrap(), "Content-Type: application/json");
        assert!(!h.iter().any(|h| h.starts_with("Authorization:")));
        let mut a = a;
        a.token = "fixture-token".into();
        let h = headers_with(&a, true, &profile).unwrap();
        assert!(h.iter().any(|h| h == "Authorization: Bearer fixture-token"));
    }
    #[test]
    fn hash_and_canonical_search() {
        let root = test_root(); // local owned test path
        std::fs::create_dir_all(&root).unwrap();
        let p = root.join("Show.Name.S02E03.1080p.WEB-DL.mkv");
        std::fs::write(&p, vec![0u8; 131072]).unwrap();
        assert_eq!(
            movie_hash(p.to_str().unwrap()).as_deref(),
            Some("0000000000020000")
        );
        let mut seen = Vec::new();
        let mut mock = |url: &str, h: &[String], _: Option<&[u8]>, _: usize| {
            seen.push(url.to_string());
            assert!(h.iter().any(|h| h == "Api-Key: example-key"));
            assert!(!h.iter().any(|h| h.starts_with("Authorization:")));
            Ok(reply(
                200,
                json!({"data":[{"attributes":{"moviehash_match":false,"download_count":100}},{"attributes":{"moviehash_match":true,"download_count":1}}]}),
            ))
        };
        let (title,episode)=title_from(p.to_str().unwrap(),"",false);
        assert_eq!(title,"Show Name");assert_eq!(episode,Some((2,3)));
        let hash=movie_hash(p.to_str().unwrap()).unwrap();
        let v = search_with(
            &Auth { key: "example-key".into(), ..Default::default() },
            &title,
            &hash,
            "FR,en,fr",
            "2",
            "3",
            false,
            1,
            &mut mock,
        )
        .unwrap();
        assert_eq!(seen,[format!("https://{MAIN}/api/v1/subtitles?episode_number=3&languages=en,fr&moviehash=0000000000020000&query=Show%20Name&season_number=2")]);
        assert_eq!(v["data"][0]["attributes"]["moviehash_match"], true);
        let _ = std::fs::remove_dir_all(root);
    }
    #[test]
    fn explicit_query_and_hash_are_independent_and_never_auto_retry(){
        let a=auth_test();
        let mut urls=Vec::new();
        let mut mock=|url:&str,_:&[String],_:Option<&[u8]>,_:usize|{
            urls.push(url.to_owned());Ok(reply(200,json!({"data":[]})))
        };
        let hash="0000000000020000";
        assert!(search_with(&a,"","", "en","","",false,1,&mut mock).is_err());
        assert!(search_with(&a,"Title","not-a-hash","en","","",false,1,&mut mock).is_err());
        search_with(&a,"A named title","","en","","",false,1,&mut mock).unwrap();
        search_with(&a,"",hash,"en","","",false,1,&mut mock).unwrap();
        search_with(&a,"A named title",hash,"en","","",false,1,&mut mock).unwrap();
        assert_eq!(urls,[
            format!("https://{MAIN}/api/v1/subtitles?languages=en&query=A%20named%20title"),
            format!("https://{MAIN}/api/v1/subtitles?languages=en&moviehash={hash}"),
            format!("https://{MAIN}/api/v1/subtitles?languages=en&moviehash={hash}&query=A%20named%20title")
        ]);
        assert_eq!(title_from("https://site/manifest.mpd?sig=private","opaque",false).0,"");
        assert_eq!(title_from("https://site/123456789.mkv?sig=private","123456789.mkv",false).0,"");
        assert_eq!(title_from("https://site/abcd0011abcd0011abcd0011abcd0011.mkv","",false).0,"");
        assert_eq!(title_from("https://site/Named.Movie.1080p.mkv?secret=1","https://evil?key=1",true).0,"Named Movie");
        assert_eq!(title_from("/some/Named.Movie.1080p.mkv","Actual Film Title",true).0,"Actual Film Title");
        assert_eq!(title_from("/some/Named.Movie.1080p.mkv","Who Am I?",true).0,"Who Am I?");
        assert!(movie_hash("https://site/movie.mkv?secret=1").is_none());
    }
    #[test]
    fn remote_search_login_and_redirect_validation() {
        assert_eq!(
            title_from("https://site/Foo%20Bar.2160p.mkv?secret=1", "",false).0,
            "Foo Bar"
        );
        assert_eq!(
            title_from("https://site/master.m3u8", "Film Title",true).0,
            "Film Title"
        );
        assert!(language_codes("en,fr&evil").is_err());
        assert!(api_redirect(MAIN, "https://evil.test/api/v1/subtitles").is_none());
        assert!(!provider_download(
            "https://www.opensubtitles.com.evil.test/download/x"
        ));
        assert!(!provider_download(
            "https://www.opensubtitles.com@evil.test/download/x"
        ));
        let invalid = Auth {
            key: "test\nInjected: x".into(),
            ..Default::default()
        };
        assert!(headers(&invalid, false).is_err());
        let mut good = |_: &str, _: &[String], data: Option<&[u8]>, _: usize| {
            assert_eq!(
                serde_json::from_slice::<Value>(data.unwrap()).unwrap()["password"],
                "quote\"\\line\n"
            );
            Ok(reply(
                200,
                json!({"base_url":VIP,"token":"valid-token","user":{"allowed_downloads":5}}),
            ))
        };
        let (a, _) = login(&auth_test(), "user", "quote\"\\line\n", &mut good).unwrap();
        assert_eq!(a.host, VIP);
        let mut bad = |_: &str, _: &[String], _: Option<&[u8]>, _: usize| {
            Ok(reply(
                200,
                json!({"base_url":"evil.test","token":"valid-token"}),
            ))
        };
        assert!(login(&auth_test(), "user", "pw", &mut bad).is_err());
    }
    #[test]
    fn cached_subtitle_and_hash_require_stable_regular_files() {
        use std::os::unix::fs::symlink;
        use std::process::Command;
        let root = test_root();
        std::fs::create_dir_all(&root).unwrap();
        let valid = root.join("42.srt");
        let data = b"1\n00:00:00,000 --> 00:00:01,000\nCaption\n";
        std::fs::write(&valid, data).unwrap();
        assert_eq!(cached_subtitle(&root, 42), Some(valid.clone()));
        symlink(&valid, root.join("43.srt")).unwrap();
        assert!(cached_subtitle(&root, 43).is_none());
        let fifo = root.join("44.srt");
        assert!(Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        assert!(cached_subtitle(&root, 44).is_none());
        assert!(movie_hash(fifo.to_str().unwrap()).is_none());
        // Simulate a file growing after the initial descriptor stat. The
        // actual read remains capped even though the expected size was small.
        let file = std::fs::OpenOptions::new().read(true).write(true).open(&valid).unwrap();
        let before = file.metadata().unwrap();
        file.set_len(FILE_LIMIT as u64 + 2).unwrap();
        assert!(!read_cached_subtitle(&file, &before, "srt"));
        assert!(cached_subtitle(&root, 42).is_none());
        // A legitimate symlink to a regular local media file is hashable.
        let media = root.join("media.mkv");
        std::fs::write(&media, vec![0u8; 131072]).unwrap();
        let link = root.join("link.mkv");
        symlink(&media, &link).unwrap();
        assert_eq!(movie_hash(media.to_str().unwrap()).as_deref(), Some("0000000000020000"));
        assert_eq!(movie_hash(link.to_str().unwrap()), movie_hash(media.to_str().unwrap()));
        let replacement = root.join("new.mkv");
        std::fs::write(&replacement, vec![0u8; 131072]).unwrap();
        assert!(!unchanged_file(&std::fs::metadata(&media).unwrap(), &std::fs::metadata(&replacement).unwrap()));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn download_bound_and_cache_protect_credentials() {
        let root = test_root();
        let mut calls = 0;
        let mut mock = |url: &str, h: &[String], post: Option<&[u8]>, limit: usize| {
            calls += 1;
            if url.contains("/api/v1/download") {
                assert!(h.iter().any(|h| h == "Api-Key: example-key"));
                assert!(!h.iter().any(|h| h.starts_with("Authorization:")));
                assert_eq!(
                    serde_json::from_slice::<Value>(post.unwrap()).unwrap()["file_id"],
                    42
                );
                Ok(reply(
                    200,
                    json!({"link":"https://www.opensubtitles.com/download/opaque","file_name":"video.srt"}),
                ))
            } else {
                assert!(
                    post.is_none()
                        && !h
                            .iter()
                            .any(|h| h.starts_with("Api-Key") || h.starts_with("Authorization"))
                );
                assert_eq!(limit, FILE_LIMIT);
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: b"1\n00:00:00,000 --> 00:00:01,000\nCaption\n".to_vec(),
                })
            }
        };
        let p = download_with(&Auth {key:"example-key".into(), ..Default::default()}, 42, &root, &mut mock).unwrap();
        assert_eq!(
            download_with(&Auth {key:"example-key".into(), ..Default::default()}, 42, &root, &mut mock).unwrap(),
            p
        );
        assert_eq!(calls, 2);
        assert!(!valid_subtitle("srt", b"<html>error</html>"));
        let _ = std::fs::remove_dir_all(root);
    }
}
