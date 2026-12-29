//! Stable media identities and compact crash-safe resume checkpoints.
//! No raw URL (including signed query/auth data) is written to disk.
use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex,
    },
    thread::{self, JoinHandle},
    time::{SystemTime, UNIX_EPOCH},
};
pub type Key = [u8; 32];
const MAGIC: &[u8; 8] = b"MYVPOS2\0";
const MAX: usize = 1024;
const RECORD: usize = 56;
const COMPACT: usize = MAX * 2;
pub fn canonical_source(s: &str) -> String {
    if s.starts_with("http://") || s.starts_with("https://") {
        s.to_owned()
    } else {
        fs::canonicalize(s)
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| s.to_owned())
    }
}
fn digest(parts: &[&[u8]]) -> Option<Key> {
    unsafe {
        use ffmpeg_next::ffi::*;
        let ctx = av_sha_alloc();
        if ctx.is_null() {
            return None;
        }
        if av_sha_init(ctx, 256) != 0 {
            av_free(ctx.cast());
            return None;
        }
        for part in parts {
            let n = (part.len() as u64).to_le_bytes();
            av_sha_update(ctx, n.as_ptr(), n.len());
            av_sha_update(ctx, part.as_ptr(), part.len());
        }
        let mut out = [0; 32];
        av_sha_final(ctx, out.as_mut_ptr());
        av_free(ctx.cast());
        Some(out)
    }
}
pub fn source_key(s: &str) -> Option<Key> {
    let canonical = canonical_source(s);
    digest(&[b"source", canonical.as_bytes()])
}
pub fn archive_key(root: Key, name: &str, ordinal: u64) -> Option<Key> {
    digest(&[b"member", &root, name.as_bytes(), &ordinal.to_le_bytes()])
}
pub fn hex(key: Key) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for b in key {
        out.push(H[(b >> 4) as usize] as char);
        out.push(H[(b & 15) as usize] as char);
    }
    out
}
pub fn unhex(s: &str) -> Option<Key> {
    if s.len() != 64 {
        return None;
    }
    let mut key = [0; 32];
    for (i, b) in key.iter_mut().enumerate() {
        *b = u8::from_str_radix(s.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(key)
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct Position {
    micros: u64,
    stamp: u64,
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64
}
fn checksum(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325u64, |a, b| {
        (a ^ u64::from(*b)).wrapping_mul(0x100000001b3)
    })
}
fn encode(buf: &mut Vec<u8>, key: &Key, value: Position) {
    let start = buf.len();
    buf.extend_from_slice(key);
    buf.extend_from_slice(&value.micros.to_le_bytes());
    buf.extend_from_slice(&value.stamp.to_le_bytes());
    let sum = checksum(&buf[start..]);
    buf.extend_from_slice(&sum.to_le_bytes());
}
fn read_state(path: &Path) -> (HashMap<Key, Position>, usize) {
    let mut buf = Vec::new();
    let Ok(file) = fs::File::open(path) else {
        return (HashMap::new(), 0);
    };
    if file
        .take((MAGIC.len() + (COMPACT + MAX) * RECORD + 1) as u64)
        .read_to_end(&mut buf)
        .is_err()
        || buf.len() < 8
        || &buf[..8] != MAGIC
        || buf.len() > 8 + (COMPACT + MAX) * RECORD
    {
        return (HashMap::new(), 0);
    }
    let mut map = HashMap::new();
    let mut good = 8;
    for row in buf[8..].chunks_exact(RECORD) {
        if checksum(&row[..48]) != u64::from_le_bytes(row[48..56].try_into().unwrap()) {
            break;
        }
        let key = row[..32].try_into().unwrap();
        let micros = u64::from_le_bytes(row[32..40].try_into().unwrap());
        let stamp = u64::from_le_bytes(row[40..48].try_into().unwrap());
        if micros > 365 * 24 * 3600 * 1_000_000 {
            break;
        }
        if micros == 0 {
            map.remove(&key);
        } else {
            map.insert(key, Position { micros, stamp });
        }
        good += RECORD;
    }
    trim(&mut map);
    (map, good)
}
fn read(path: &Path) -> HashMap<Key, Position> {
    read_state(path).0
}
fn path() -> Option<PathBuf> {
    if std::env::var_os("MYVID_ISOLATED_TEST").is_some()
        || std::env::var_os("MYVID_TEST_NO_PREFS").is_some()
    {
        return std::env::var_os("MYVID_RESUME_FILE").map(Into::into);
    }
    let root = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/state")))?;
    Some(root.join("myvid/positions.bin"))
}
fn trim(map: &mut HashMap<Key, Position>) {
    while map.len() > MAX {
        if let Some(key) = map
            .iter()
            .min_by_key(|(k, v)| (v.stamp, **k))
            .map(|(k, _)| *k)
        {
            map.remove(&key);
        } else {
            break;
        }
    }
}
type Changes = HashMap<Key, Option<Position>>;
#[derive(Default)]
struct Pending {
    changes: Changes,
    stop: bool,
    requested: bool,
}
struct Writer {
    state: Arc<(Mutex<Pending>, Condvar)>,
    worker: Option<JoinHandle<()>>,
    failed: Arc<AtomicBool>,
}
fn write_changes(path: &Path, dirty: &Changes) -> std::io::Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder.create(parent)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    let (mut merged, good) = read_state(path);
    let mut appended = Vec::with_capacity(dirty.len() * RECORD);
    for (&key, &value) in dirty {
        match value {
            Some(v) => {
                if merged.get(&key).is_none_or(|old| old.micros != v.micros) {
                    merged.insert(key, v);
                    encode(&mut appended, &key, v);
                }
            }
            None => {
                if merged.remove(&key).is_some() {
                    encode(
                        &mut appended,
                        &key,
                        Position {
                            micros: 0,
                            stamp: now(),
                        },
                    );
                }
            }
        }
    }
    if appended.is_empty() {
        return Ok(());
    }
    trim(&mut merged);
    if good >= 8 && good + appended.len() <= 8 + COMPACT * RECORD {
        let mut file = OpenOptions::new().write(true).open(path)?;
        file.set_len(good as u64)?;
        file.seek(SeekFrom::Start(good as u64))?;
        file.write_all(&appended)?;
        file.sync_data()?;
        return Ok(());
    }
    // Initial create, recovery from bad header, or occasional compaction only.
    let tmp = parent.join(format!(".positions-{}-{}.tmp", std::process::id(), now()));
    let result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        let mut buf = Vec::with_capacity(8 + merged.len() * RECORD);
        buf.extend_from_slice(MAGIC);
        for (key, v) in &merged {
            encode(&mut buf, key, *v);
        }
        file.write_all(&buf)?;
        file.sync_data()?;
        fs::rename(&tmp, path)?;
        fs::File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}
impl Writer {
    fn new(path: PathBuf) -> Option<Self> {
        let state = Arc::new((Mutex::new(Pending::default()), Condvar::new()));
        let other = state.clone();
        let failed = Arc::new(AtomicBool::new(false));
        let write_failed = failed.clone();
        let worker = thread::Builder::new()
            .name("myvid-positions".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                let (lock, wake) = &*other;
                loop {
                    let mut s = lock.lock().unwrap();
                    while !s.stop && !s.requested {
                        s = wake.wait(s).unwrap();
                    }
                    let stop = s.stop;
                    let changes = std::mem::take(&mut s.changes);
                    s.requested = false;
                    drop(s);
                    if !changes.is_empty() {
                        match write_changes(&path, &changes) {
                            Ok(()) => write_failed.store(false, Ordering::Release),
                            Err(_) if !stop => {
                                let mut s = lock.lock().unwrap();
                                for (key, value) in changes {
                                    s.changes.entry(key).or_insert(value);
                                }
                                // Publish failure only after the retained changes are
                                // available under the same lock as an explicit retry.
                                write_failed.store(true, Ordering::Release);
                            }
                            Err(_) => write_failed.store(true, Ordering::Release),
                        }
                    }
                    if stop {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self {
            state,
            worker: Some(worker),
            failed,
        })
    }
    fn enqueue(&self, dirty: &mut Changes) {
        let (lock, wake) = &*self.state;
        let mut s = lock.lock().unwrap();
        for (key, value) in dirty.drain() {
            s.changes.insert(key, value);
        }
        s.requested = true;
        wake.notify_one();
    }
    fn retry_pending(&self) {
        let (lock, wake) = &*self.state;
        let mut s = lock.lock().unwrap();
        // An explicit checkpoint may have no new local dirty value even
        // when the failed writer owns pending work. Never wake an idle
        // writer without retained changes or duplicate a scheduled retry.
        if self.failed.load(Ordering::Acquire) && !s.changes.is_empty() && !s.requested {
            s.requested = true;
            wake.notify_one();
        }
    }
}
impl Drop for Writer {
    fn drop(&mut self) {
        let (lock, wake) = &*self.state;
        {
            let mut s = lock.lock().unwrap();
            s.stop = true;
            wake.notify_one();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
pub struct Bookmarks {
    path: Option<PathBuf>,
    positions: HashMap<Key, Position>,
    dirty: Changes,
    writer: Option<Writer>,
}
impl Bookmarks {
    pub fn new() -> Self {
        Self::at(path())
    }
    fn at(path: Option<PathBuf>) -> Self {
        let positions = path.as_deref().map(read).unwrap_or_default();
        Self {
            path,
            positions,
            dirty: HashMap::new(),
            writer: None,
        }
    }
    pub fn get(&self, key: Option<Key>) -> f64 {
        key.and_then(|k| self.positions.get(&k))
            .map_or(0.0, |v| v.micros as f64 / 1e6)
    }
    pub fn record(&mut self, key: Option<Key>, seconds: f64) {
        let Some(key) = key else {
            return;
        };
        if !seconds.is_finite() || seconds < 0.0 || seconds > 365.0 * 24.0 * 3600.0 {
            return;
        }
        let micros = (seconds * 1e6).round() as u64;
        if micros <= 50_000 {
            if self.positions.remove(&key).is_some() && self.path.is_some() {
                self.dirty.insert(key, None);
            }
            return;
        }
        if self.positions.get(&key).is_some_and(|v| v.micros == micros) {
            return;
        }
        let value = Position {
            micros,
            stamp: now(),
        };
        self.positions.insert(key, value);
        if self.path.is_some() {
            self.dirty.insert(key, Some(value));
        }
        trim(&mut self.positions);
    }
    pub fn failed(&self) -> bool {
        self.writer
            .as_ref()
            .is_some_and(|w| w.failed.load(Ordering::Acquire))
    }
    pub fn flush(&mut self) {
        if self.dirty.is_empty() {
            if let Some(writer) = &self.writer {
                writer.retry_pending();
            }
            return;
        }
        let Some(path) = self.path.as_ref() else {
            self.dirty.clear();
            return;
        };
        if self.writer.is_none() {
            self.writer = Writer::new(path.clone());
        }
        if let Some(writer) = &self.writer {
            writer.enqueue(&mut self.dirty);
        }
    }
}
impl Drop for Bookmarks {
    fn drop(&mut self) {
        self.flush();
        self.writer.take();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_same_position_flush_retries_retained_failed_write() {
        use std::time::{Duration, Instant};
        fn wait_until(mut ready: impl FnMut() -> bool) {
            let deadline = Instant::now() + Duration::from_secs(3);
            while !ready() {
                assert!(Instant::now() < deadline, "bookmark worker did not settle");
                thread::sleep(Duration::from_millis(2));
            }
        }
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".tmp")
            .join(format!("myvid-positions-retry-unit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let blocked = root.join("blocked");
        fs::write(&blocked, b"not a directory").unwrap();
        let path = blocked.join("positions.bin");
        let key = [7; 32];
        let mut bookmarks = Bookmarks::at(Some(path.clone()));
        bookmarks.flush();
        assert!(bookmarks.writer.is_none());
        bookmarks.record(Some(key), 12.345678);
        bookmarks.flush();
        wait_until(|| bookmarks.failed());
        assert!(bookmarks.dirty.is_empty());
        {
            let writer = bookmarks.writer.as_ref().unwrap();
            let pending = writer.state.0.lock().unwrap();
            assert!(!pending.requested);
            assert_eq!(pending.changes.get(&key).unwrap().unwrap().micros, 12_345_678);
        }
        fs::remove_file(&blocked).unwrap();
        fs::create_dir(&blocked).unwrap();
        // The worker must remain idle until the caller explicitly flushes.
        {
            let writer = bookmarks.writer.as_ref().unwrap();
            let pending = writer.state.0.lock().unwrap();
            assert!(!pending.requested);
            assert!(!path.exists());
        }
        bookmarks.record(Some(key), 12.345678);
        assert!(bookmarks.dirty.is_empty());
        bookmarks.flush();
        wait_until(|| !bookmarks.failed());
        assert_eq!(read(&path).get(&key).unwrap().micros, 12_345_678);
        let original = fs::read(&path).unwrap();
        assert_eq!(original.len(), 8 + RECORD);
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        bookmarks.flush();
        {
            let writer = bookmarks.writer.as_ref().unwrap();
            let pending = writer.state.0.lock().unwrap();
            assert!(pending.changes.is_empty());
            assert!(!pending.requested);
        }
        drop(bookmarks);
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
        let _ = fs::remove_dir_all(root);
    }
    #[test]
    fn stable_private_atomic_and_no_idle_rewrite() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".tmp")
            .join(format!("myvid-positions-unit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let path = root.join("positions.bin");
        let key = source_key("https://example.test/video?token=private-secret").unwrap();
        let mut a = Bookmarks::at(Some(path.clone()));
        a.record(Some(key), 12.345678);
        a.flush();
        drop(a);
        let initial = fs::read(&path).unwrap();
        assert_eq!(initial.len(), 8 + RECORD);
        assert!(!initial.windows(14).any(|w| w == b"private-secret"));
        let mut b = Bookmarks::at(Some(path.clone()));
        assert!((b.get(Some(key)) - 12.345678).abs() < 1e-8);
        let m = fs::metadata(&path).unwrap().modified().unwrap();
        b.record(Some(key), 12.345678);
        b.flush();
        drop(b);
        assert_eq!(m, fs::metadata(&path).unwrap().modified().unwrap());
        let mut b = Bookmarks::at(Some(path.clone()));
        b.record(Some(key), 0.);
        b.flush();
        drop(b);
        assert_eq!(Bookmarks::at(Some(path.clone())).get(Some(key)), 0.);
        fs::write(&path, b"corrupt").unwrap();
        assert_eq!(Bookmarks::at(Some(path)).get(Some(key)), 0.);
        let _ = fs::remove_dir_all(root);
    }
}

#[cfg(test)]
mod journal_tests {
    use super::*;
    #[test]
    fn torn_append_and_independent_instances_merge_without_rewrite() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".tmp")
            .join(format!("positions-journal-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let path = root.join("positions.bin");
        let a = source_key("https://example.test/a?x=1").unwrap();
        let b = source_key("https://example.test/a?x=2").unwrap();
        assert_ne!(a, b);
        let mut one = Bookmarks::at(Some(path.clone()));
        let mut two = Bookmarks::at(Some(path.clone()));
        one.record(Some(a), 1.25);
        drop(one);
        let original = fs::read(&path).unwrap();
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(b"partial torn record").unwrap();
        drop(file);
        assert_eq!(read(&path).get(&a).unwrap().micros, 1_250_000);
        two.record(Some(b), 2.5);
        drop(two);
        let after = fs::read(&path).unwrap();
        assert_eq!(&after[..original.len()], &original);
        assert_eq!(after.len(), original.len() + RECORD);
        let map = read(&path);
        assert_eq!(map.get(&a).unwrap().micros, 1_250_000);
        assert_eq!(map.get(&b).unwrap().micros, 2_500_000);
        let _ = fs::remove_dir_all(root);
    }
}
#[cfg(test)]
mod conflict_probe {
    use super::*;
    #[test]
    fn delayed_older_same_key_never_overwrites_latest_position() {
        let root=std::env::temp_dir().join(format!("myvid-stale-live-{}",std::process::id()));
        fs::create_dir_all(&root).unwrap();let path=root.join("positions.bin");let key=[21;32];
        let mut old=Changes::new();old.insert(key,Some(Position{micros:4_000_000,stamp:100}));
        let mut new=Changes::new();new.insert(key,Some(Position{micros:22_000_000,stamp:200}));
        write_changes(&path,&new).unwrap();let bytes=fs::read(&path).unwrap();
        write_changes(&path,&old).unwrap();let persisted=read(&path)[&key].micros;
        println!("STALE_LIVE persisted={persisted} old-bytes={} current-bytes={}",bytes.len(),fs::metadata(&path).unwrap().len());
        assert_eq!(persisted,22_000_000);assert_eq!(fs::read(&path).unwrap(),bytes);
    }
    #[test]
    fn delayed_old_clear_never_removes_newer_position() {
        let root=std::env::temp_dir().join(format!("myvid-stale-clear-{}",std::process::id()));
        fs::create_dir_all(&root).unwrap();let path=root.join("positions.bin");let key=[22;32];
        let mut initial=Bookmarks::at(Some(path.clone()));initial.record(Some(key),3.);drop(initial);
        let mut old=Bookmarks::at(Some(path.clone()));let mut newer=Bookmarks::at(Some(path.clone()));
        old.record(Some(key),0.);thread::sleep(std::time::Duration::from_millis(5));
        newer.record(Some(key),31.);drop(newer);let bytes=fs::read(&path).unwrap();
        drop(old);let persisted=read(&path).get(&key).map(|v|v.micros);
        println!("STALE_CLEAR persisted={persisted:?} old-bytes={} current-bytes={}",bytes.len(),fs::metadata(&path).unwrap().len());
        assert_eq!(persisted,Some(31_000_000));assert_eq!(fs::read(&path).unwrap(),bytes);
    }
}
