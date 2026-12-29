//! Stable media identities and compact crash-safe resume checkpoints.
//! No raw URL (including signed query/auth data) is written to disk.
use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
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
const TOMBSTONES: usize = 256;
// Same legacy record format: old readers ignore these zero-position keys.
// Never generate a media identity in the reserved metadata namespace.
const FLOOR_KEY: Key = [0; 32];
const BOOT_PREFIX: &[u8; 16] = b"MYVID-BOOT-V3\0\0\0";
const ORDERED: u64 = 1 << 63;
const TICK_BITS: u32 = 48;
const TICK_MAX: u64 = (1 << TICK_BITS) - 1;
const GENERATION_MAX: u16 = 0x7fff;
type BootId = [u8; 16];

fn reserved(key: &Key) -> bool {
    *key == FLOOR_KEY || key.starts_with(BOOT_PREFIX)
}
fn boot_key(id: BootId) -> Key {
    let mut key = [0; 32];
    key[..16].copy_from_slice(BOOT_PREFIX);
    key[16..].copy_from_slice(&id);
    key
}
fn boot_id() -> Option<BootId> {
    let text = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let text = text.trim().replace('-', "");
    if text.len() != 32 {
        return None;
    }
    let mut id = [0; 16];
    for (i, b) in id.iter_mut().enumerate() {
        *b = u8::from_str_radix(text.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(id)
}
fn boot_tick() -> Option<u64> {
    // Linux CLOCK_BOOTTIME is shared across processes and unaffected by
    // wall-clock changes, including time synchronization and suspend.
    use std::ffi::{c_int, c_long};
    #[repr(C)]
    struct Timespec {
        sec: c_long,
        nsec: c_long,
    }
    extern "C" {
        fn clock_gettime(clock: c_int, time: *mut Timespec) -> c_int;
    }
    let mut t = Timespec { sec: 0, nsec: 0 };
    if unsafe { clock_gettime(7, &mut t) } != 0
        || t.sec < 0
        || !(0..1_000_000_000).contains(&t.nsec)
    {
        return None;
    }
    let tick = (t.sec as u64)
        .checked_mul(1_000_000)?
        .checked_add(t.nsec as u64 / 1000)?;
    (tick <= TICK_MAX).then_some(tick)
}
fn generation(stamp: u64) -> u16 {
    if stamp & ORDERED != 0 {
        ((stamp >> TICK_BITS) & u64::from(GENERATION_MAX)) as u16
    } else {
        0
    }
}
fn ordered(generation: u16, tick: u64) -> Option<u64> {
    (generation > 0 && generation <= GENERATION_MAX && tick <= TICK_MAX)
        .then_some(ORDERED | (u64::from(generation) << TICK_BITS) | tick)
}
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
        (!reserved(&out)).then_some(out)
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
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Boot {
    id: BootId,
    generation: u16,
    repaired: bool,
}
impl Boot {
    fn marker(self) -> Position {
        Position {
            micros: 0,
            stamp: ordered(self.generation, u64::from(self.repaired)).unwrap(),
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Receipt {
    dev: u64,
    ino: u64,
    good: usize,
    hash: u64,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Admission {
    Legacy,
    Domain(Boot),
    Uncertain {
        generation: u16,
        receipt: Option<Receipt>,
    },
}
#[derive(Default)]
struct Journal {
    positions: HashMap<Key, Position>,
    deleted: HashMap<Key, u64>,
    floor: u64,
    boot: Option<Boot>,
    max_generation: u16,
    tainted: bool,
    receipt: Option<Receipt>,
}
impl Journal {
    fn admission(&self) -> Admission {
        if self.tainted || (self.boot.is_none() && self.max_generation != 0) {
            Admission::Uncertain {
                generation: self.max_generation,
                receipt: self.receipt,
            }
        } else if let Some(boot) = self.boot {
            Admission::Domain(boot)
        } else {
            Admission::Legacy
        }
    }
    fn latest(&self, key: &Key) -> Option<Position> {
        self.positions.get(key).copied().or_else(|| {
            self.deleted
                .get(key)
                .map(|&stamp| Position { micros: 0, stamp })
        })
    }
    fn physical(&mut self, key: Key, value: Position) {
        // Preserve the legacy reader's physical last record. Modern writes
        // are admitted below; old-version concurrent writes cannot be
        // ordered against a boot clock and taint that domain instead.
        if value.micros == 0 {
            self.positions.remove(&key);
            self.deleted.insert(key, value.stamp);
        } else {
            self.deleted.remove(&key);
            self.positions.insert(key, value);
        }
    }
    fn apply(&mut self, key: Key, value: Position) -> bool {
        if reserved(&key) {
            return false;
        }
        if let Some(old) = self.latest(&key) {
            if value.stamp < old.stamp
                || (value.stamp == old.stamp && (value.micros == old.micros || old.micros == 0))
            {
                return false;
            }
        } else if self.floor != 0 && value.stamp <= self.floor {
            return false;
        }
        self.physical(key, value);
        true
    }
    fn trim(&mut self) {
        while self.positions.len() > MAX {
            let Some(key) = self
                .positions
                .iter()
                .min_by_key(|(k, v)| (v.stamp, **k))
                .map(|(k, _)| *k)
            else {
                break;
            };
            if let Some(value) = self.positions.remove(&key) {
                self.deleted.insert(key, value.stamp);
            }
        }
        while self.deleted.len() > TOMBSTONES {
            let Some(key) = self
                .deleted
                .iter()
                .min_by_key(|(k, v)| (**v, **k))
                .map(|(k, _)| *k)
            else {
                break;
            };
            if let Some(stamp) = self.deleted.remove(&key) {
                self.floor = self.floor.max(stamp);
            }
        }
    }
    fn domain(&self, id: BootId, admission: Admission) -> std::io::Result<(Boot, bool)> {
        let uncertain = || {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "Resume journal ordering changed; reopen the player",
            )
        };
        match self.admission() {
            Admission::Domain(current) if current.id == id => {
                // Independent first writers may have observed the previous
                // boot/legacy state. Ambiguous cross-version observations
                // cannot join a repaired domain without a fresh receipt.
                let allowed = match admission {
                    Admission::Domain(old) if old.id == id => old == current,
                    // A repaired domain is not an ordinary new boot. Even
                    // a previous clean-domain observer may predate legacy
                    // interference, so it must obtain a fresh receipt.
                    _ if current.repaired => false,
                    Admission::Domain(old) => {
                        old.generation.checked_add(1) == Some(current.generation)
                    }
                    Admission::Legacy => current.generation == 1,
                    Admission::Uncertain { .. } => false,
                };
                if allowed {
                    Ok((current, false))
                } else {
                    Err(uncertain())
                }
            }
            observed => {
                // A running old receipt may not re-anchor after another
                // writer erased/tainted it. A freshly opened player which
                // saw the exact ambiguous file can establish a new domain
                // without changing any unrelated live position.
                if observed != admission
                    || matches!(observed, Admission::Uncertain { receipt: None, .. })
                {
                    return Err(uncertain());
                }
                if matches!(observed,Admission::Domain(old) if old.id==id) {
                    return Err(uncertain());
                }
                let generation = self
                    .max_generation
                    .checked_add(1)
                    .filter(|g| *g <= GENERATION_MAX)
                    .ok_or_else(|| {
                        std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            "Resume journal generation exhausted",
                        )
                    })?;
                Ok((
                    Boot {
                        id,
                        generation,
                        repaired: matches!(observed, Admission::Uncertain { .. }),
                    },
                    true,
                ))
            }
        }
    }
}
fn read_state(path: &Path) -> (Journal, usize) {
    let mut buf = Vec::new();
    let Ok(file) = fs::File::open(path) else {
        return (Journal::default(), 0);
    };
    if (&file)
        .take((MAGIC.len() + (COMPACT + MAX) * RECORD + 1) as u64)
        .read_to_end(&mut buf)
        .is_err()
        || buf.len() < 8
        || &buf[..8] != MAGIC
        || buf.len() > 8 + (COMPACT + MAX) * RECORD
    {
        return (Journal::default(), 0);
    }
    let mut journal = Journal::default();
    let mut good = 8;
    for row in buf[8..].chunks_exact(RECORD) {
        if checksum(&row[..48]) != u64::from_le_bytes(row[48..56].try_into().unwrap()) {
            break;
        }
        let key: Key = row[..32].try_into().unwrap();
        let micros = u64::from_le_bytes(row[32..40].try_into().unwrap());
        let stamp = u64::from_le_bytes(row[40..48].try_into().unwrap());
        if micros > 365 * 24 * 3600 * 1_000_000 {
            break;
        }
        let tag = generation(stamp);
        if stamp & ORDERED != 0 && tag == 0 {
            break;
        }
        journal.max_generation = journal.max_generation.max(tag);
        if key == FLOOR_KEY && micros == 0 {
            journal.floor = journal.floor.max(stamp);
        } else if key.starts_with(BOOT_PREFIX) && micros == 0 && tag != 0 && (stamp & TICK_MAX) <= 1
        {
            let id = key[16..].try_into().unwrap();
            let boot = Boot {
                id,
                generation: tag,
                repaired: stamp & TICK_MAX == 1,
            };
            if journal.boot.is_none_or(|old| tag > old.generation) {
                journal.boot = Some(boot);
                journal.tainted = false;
            } else if journal.boot != Some(boot) {
                journal.tainted = true;
            }
        } else if reserved(&key) {
            break;
        } else {
            if tag == 0 && journal.boot.is_some() {
                journal.tainted = true;
            }
            journal.physical(key, Position { micros, stamp });
        }
        good += RECORD;
    }
    if journal
        .boot
        .is_some_and(|boot| boot.generation != journal.max_generation)
    {
        journal.tainted = true;
    }
    journal.trim();
    journal.receipt = file.metadata().ok().map(|m| Receipt {
        dev: m.dev(),
        ino: m.ino(),
        good,
        hash: checksum(&buf[..good]),
    });
    (journal, good)
}
#[cfg(test)]
fn read(path: &Path) -> HashMap<Key, Position> {
    read_state(path).0.positions
}
fn path() -> Option<PathBuf> {
    #[cfg(any(test, feature = "qa"))]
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
#[derive(Clone, Copy)]
struct Change {
    micros: u64,
    tick: u64,
}
type Changes = HashMap<Key, Change>;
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
fn write_changes(
    path: &Path,
    dirty: &Changes,
    id: BootId,
    admission: &mut Admission,
    retry: bool,
) -> std::io::Result<()> {
    if dirty.is_empty() {
        return Ok(());
    }
    if dirty.iter().any(|(key, v)| {
        reserved(key) || v.tick > TICK_MAX || v.micros > 365 * 24 * 3600 * 1_000_000
    }) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Invalid resume event",
        ));
    }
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
    let (mut journal, good) = read_state(path);
    let (boot, new_domain) = journal.domain(id, *admission)?;
    let mut appended = Vec::with_capacity(dirty.len() * RECORD);
    let mut durable_match = false;
    for (&key, &change) in dirty {
        let stamp = ordered(boot.generation, change.tick).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "Resume journal clock exhausted",
            )
        })?;
        let value = Position {
            micros: change.micros,
            stamp,
        };
        if journal.latest(&key) == Some(value) {
            durable_match = true;
        }
        if journal.apply(key, value) {
            encode(&mut appended, &key, value);
        }
    }
    if appended.is_empty() {
        // A previous write may have reached the journal before sync failed.
        // Only explicit failed-write recovery of that exact event needs
        // another durability receipt; stale/unchanged ordinary work does not.
        if retry && durable_match {
            OpenOptions::new().write(true).open(path)?.sync_data()?;
            fs::File::open(parent)?.sync_all()?;
        }
        if !new_domain {
            *admission = Admission::Domain(boot);
        }
        return Ok(());
    }
    if new_domain {
        journal.boot = Some(boot);
        let value = boot.marker();
        let mut with_boot = Vec::with_capacity(RECORD + appended.len());
        encode(&mut with_boot, &boot_key(boot.id), value);
        with_boot.extend_from_slice(&appended);
        appended = with_boot;
    }
    journal.trim();
    if good >= 8 && good + appended.len() <= 8 + COMPACT * RECORD {
        let result = (|| -> std::io::Result<()> {
            let mut file = OpenOptions::new().write(true).open(path)?;
            if file.metadata()?.len() != good as u64 {
                file.set_len(good as u64)?;
            }
            file.seek(SeekFrom::Start(good as u64))?;
            file.write_all(&appended)?;
            file.sync_data()?;
            Ok(())
        })();
        // A short write can leave our leading boot marker complete while
        // the following event is torn. The lock still excludes all other
        // writers, so adopt only our exact visible domain for explicit retry.
        if result.is_ok() || read_state(path).0.admission() == Admission::Domain(boot) {
            *admission = Admission::Domain(boot);
        }
        return result;
    }
    // Initial create, torn header recovery or bounded compaction only.
    // Keep live values, recent delete receipts and the discarded-history
    // floor; metadata records are ignored by old v2 readers.
    let tmp = parent.join(format!(".positions-{}-{}.tmp", std::process::id(), now()));
    let result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        let mut buf =
            Vec::with_capacity(8 + (journal.positions.len() + journal.deleted.len() + 2) * RECORD);
        buf.extend_from_slice(MAGIC);
        for (key, v) in &journal.positions {
            encode(&mut buf, key, *v);
        }
        for (key, &stamp) in &journal.deleted {
            encode(&mut buf, key, Position { micros: 0, stamp });
        }
        if journal.floor != 0 {
            encode(
                &mut buf,
                &FLOOR_KEY,
                Position {
                    micros: 0,
                    stamp: journal.floor,
                },
            );
        }
        // The boot receipt follows the compacted legacy/current snapshots.
        // Every live value above remains readable by the original v2 parser.
        encode(&mut buf, &boot_key(boot.id), boot.marker());
        file.write_all(&buf)?;
        file.sync_data()?;
        fs::rename(&tmp, path)?;
        fs::File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    if result.is_ok() || read_state(path).0.admission() == Admission::Domain(boot) {
        *admission = Admission::Domain(boot);
    }
    result
}
impl Writer {
    fn new(path: PathBuf, id: BootId, mut admission: Admission) -> Option<Self> {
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
                        match write_changes(
                            &path,
                            &changes,
                            id,
                            &mut admission,
                            write_failed.load(Ordering::Acquire),
                        ) {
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
    id: Option<BootId>,
    admission: Admission,
    clock_failed: bool,
    last_tick: u64,
}
impl Bookmarks {
    pub fn new() -> Self {
        Self::at(path())
    }
    fn at(path: Option<PathBuf>) -> Self {
        let journal = path.as_deref().map(|p| read_state(p).0).unwrap_or_default();
        let admission = journal.admission();
        let id = path.as_ref().and_then(|_| boot_id());
        Self {
            path,
            positions: journal.positions,
            dirty: HashMap::new(),
            writer: None,
            id,
            admission,
            clock_failed: false,
            last_tick: 0,
        }
    }
    pub fn get(&self, key: Option<Key>) -> f64 {
        key.and_then(|k| self.positions.get(&k))
            .map_or(0.0, |v| v.micros as f64 / 1e6)
    }
    pub fn record(&mut self, key: Option<Key>, seconds: f64) {
        let Some(key) = key.filter(|key| !reserved(key)) else {
            return;
        };
        if !seconds.is_finite() || seconds < 0. || seconds > 365. * 24. * 3600. {
            return;
        }
        let micros = (seconds * 1e6).round() as u64;
        let micros = if micros <= 50_000 { 0 } else { micros };
        if self.positions.get(&key).map_or(0, |v| v.micros) == micros {
            return;
        }
        // Capture event time now, never when an asynchronous flush finally
        // runs. Within one instance equal clock ticks retain its own order;
        // cross-process equal ticks are inherently ties.
        let tick = boot_tick()
            .map(|tick| tick.max(self.last_tick.saturating_add(1)))
            .filter(|tick| *tick <= TICK_MAX);
        let local_generation = match self.admission {
            Admission::Domain(boot) if self.id == Some(boot.id) => boot.generation,
            Admission::Domain(boot) => boot.generation.saturating_add(1).min(GENERATION_MAX),
            Admission::Uncertain { generation, .. } => {
                generation.saturating_add(1).min(GENERATION_MAX)
            }
            Admission::Legacy => 1,
        };
        let stamp = tick
            .and_then(|tick| ordered(local_generation, tick))
            .unwrap_or_else(|| {
                self.positions
                    .values()
                    .map(|v| v.stamp)
                    .max()
                    .unwrap_or(0)
                    .saturating_add(1)
            });
        if let Some(tick) = tick {
            self.last_tick = tick;
        }
        if micros == 0 {
            self.positions.remove(&key);
        } else {
            self.positions.insert(key, Position { micros, stamp });
        }
        while self.positions.len() > MAX {
            let Some(key) = self
                .positions
                .iter()
                .min_by_key(|(k, v)| (v.stamp, **k))
                .map(|(k, _)| *k)
            else {
                break;
            };
            self.positions.remove(&key);
        }
        if self.path.is_some() {
            if let (Some(tick), Some(_)) = (tick, self.id) {
                self.dirty.insert(key, Change { micros, tick });
            } else {
                self.clock_failed = true;
            }
        }
    }
    pub fn failed(&self) -> bool {
        self.clock_failed
            || self
                .writer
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
            self.writer = self
                .id
                .and_then(|id| Writer::new(path.clone(), id, self.admission));
            self.clock_failed = self.writer.is_none();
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
        let root =
            std::env::temp_dir().join(format!("myvid-positions-retry-unit-{}", std::process::id()));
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
            assert_eq!(pending.changes.get(&key).unwrap().micros, 12_345_678);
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
        assert_eq!(original.len(), 8 + 2 * RECORD);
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
        let root =
            std::env::temp_dir().join(format!("myvid-positions-unit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let path = root.join("positions.bin");
        let key = source_key("https://example.test/video?token=private-secret").unwrap();
        let mut a = Bookmarks::at(Some(path.clone()));
        a.record(Some(key), 12.345678);
        a.flush();
        drop(a);
        let initial = fs::read(&path).unwrap();
        assert_eq!(initial.len(), 8 + 2 * RECORD);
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
        let root = std::env::temp_dir().join(format!("positions-journal-{}", std::process::id()));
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
        let root = std::env::temp_dir().join(format!("myvid-stale-live-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let path = root.join("positions.bin");
        let key = [21; 32];
        let id = [1; 16];
        let mut old = Changes::new();
        old.insert(
            key,
            Change {
                micros: 4_000_000,
                tick: 100,
            },
        );
        let mut new = Changes::new();
        new.insert(
            key,
            Change {
                micros: 22_000_000,
                tick: 200,
            },
        );
        let mut newer = Admission::Legacy;
        let mut older = Admission::Legacy;
        write_changes(&path, &new, id, &mut newer, false).unwrap();
        let bytes = fs::read(&path).unwrap();
        write_changes(&path, &old, id, &mut older, false).unwrap();
        let persisted = read(&path)[&key].micros;
        println!(
            "STALE_LIVE persisted={persisted} old-bytes={} current-bytes={}",
            bytes.len(),
            fs::metadata(&path).unwrap().len()
        );
        assert_eq!(persisted, 22_000_000);
        assert_eq!(fs::read(&path).unwrap(), bytes);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn delayed_old_clear_never_removes_newer_position() {
        let root = std::env::temp_dir().join(format!("myvid-stale-clear-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let path = root.join("positions.bin");
        let key = [22; 32];
        let mut initial = Bookmarks::at(Some(path.clone()));
        initial.record(Some(key), 3.);
        drop(initial);
        let mut old = Bookmarks::at(Some(path.clone()));
        let mut newer = Bookmarks::at(Some(path.clone()));
        old.record(Some(key), 0.);
        thread::sleep(std::time::Duration::from_millis(5));
        newer.record(Some(key), 31.);
        drop(newer);
        let bytes = fs::read(&path).unwrap();
        drop(old);
        let persisted = read(&path).get(&key).map(|v| v.micros);
        println!(
            "STALE_CLEAR persisted={persisted:?} old-bytes={} current-bytes={}",
            bytes.len(),
            fs::metadata(&path).unwrap().len()
        );
        assert_eq!(persisted, Some(31_000_000));
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
}

#[cfg(test)]
mod ordered_journal_tests {
    use super::*;
    fn fixture(name: &str) -> (PathBuf, PathBuf) {
        let root =
            std::env::temp_dir().join(format!("myvid-ordered-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let path = root.join("positions.bin");
        (root, path)
    }
    fn change(
        path: &Path,
        id: BootId,
        admission: &mut Admission,
        key: Key,
        micros: u64,
        tick: u64,
    ) -> std::io::Result<()> {
        let mut dirty = Changes::new();
        dirty.insert(key, Change { micros, tick });
        write_changes(path, &dirty, id, admission, false)
    }
    fn append_raw(path: &Path, key: Key, value: Position) {
        let mut bytes = Vec::new();
        encode(&mut bytes, &key, value);
        let mut f = OpenOptions::new().append(true).open(path).unwrap();
        f.write_all(&bytes).unwrap();
    }

    // The old v2 reader's record handling (including its physical last
    // value and trim semantics), run on the actual new journal bytes.
    fn legacy_read(bytes: &[u8]) -> HashMap<Key, Position> {
        assert_eq!(&bytes[..8], MAGIC);
        let mut map = HashMap::new();
        for row in bytes[8..].chunks_exact(RECORD) {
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
        }
        while map.len() > MAX {
            let key = *map.iter().min_by_key(|(k, v)| (v.stamp, **k)).unwrap().0;
            map.remove(&key);
        }
        map
    }
    fn legacy_compact(path: &Path) {
        let mut bytes = Vec::from(MAGIC);
        for (key, value) in legacy_read(&fs::read(path).unwrap()) {
            encode(&mut bytes, &key, value);
        }
        // Old compaction atomically rewrites only live records, dropping
        // any zero-position metadata. Keep that precise compatibility seam.
        let tmp = path.with_extension("legacy");
        fs::write(&tmp, bytes).unwrap();
        fs::rename(tmp, path).unwrap();
    }

    #[test]
    fn absent_zero_is_still_no_checkpoint_or_background_write() {
        let (root, path) = fixture("absent-zero");
        let key = [30; 32];
        let mut empty = Bookmarks::at(Some(path.clone()));
        let mut other = Bookmarks::at(Some(path.clone()));
        // A separate instance has local progress but not yet published it.
        // Existing absent-zero semantics must not invent a clear record.
        other.record(Some(key), 9.);
        empty.record(Some(key), 0.);
        empty.flush();
        assert!(empty.dirty.is_empty() && empty.writer.is_none());
        assert!(!path.exists() && !path.with_extension("lock").exists());
        drop(empty);
        assert!(!path.exists());
        drop(other);
        assert_eq!(read(&path)[&key].micros, 9_000_000);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn legacy_future_wall_stamp_does_not_reject_fresh_boot_event() {
        let (root, path) = fixture("legacy-clock");
        let key = [32; 32];
        let id = [8; 16];
        let mut bytes = Vec::from(MAGIC);
        // A legacy wall time far ahead of the current wall clock.
        encode(
            &mut bytes,
            &key,
            Position {
                micros: 4_000_000,
                stamp: 4_000_000_000_000,
            },
        );
        fs::write(&path, &bytes).unwrap();
        let mut admission = read_state(&path).0.admission();
        change(&path, id, &mut admission, key, 7_000_000, 1).unwrap();
        assert_eq!(read(&path)[&key].micros, 7_000_000);
        assert_eq!(
            legacy_read(&fs::read(&path).unwrap())[&key].micros,
            7_000_000
        );
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn unavailable_boot_receipt_keeps_memory_position_without_unsafe_write() {
        let (root, path) = fixture("no-clock");
        let key = [33; 32];
        let mut bookmarks = Bookmarks::at(Some(path.clone()));
        bookmarks.id = None;
        bookmarks.record(Some(key), 8.);
        bookmarks.flush();
        assert_eq!(bookmarks.get(Some(key)), 8.);
        assert!(bookmarks.failed());
        assert!(
            bookmarks.writer.is_none() && !path.exists() && !path.with_extension("lock").exists()
        );
        drop(bookmarks);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn same_boot_monotonic_order_new_boot_and_ties_do_not_need_wall_clock() {
        let (root, path) = fixture("clock");
        let key = [31; 32];
        let first = [1; 16];
        let second = [2; 16];
        let mut a = Admission::Legacy;
        let mut b = Admission::Legacy;
        change(&path, first, &mut a, key, 1_000_000, 100).unwrap();
        change(&path, first, &mut b, key, 2_000_000, 200).unwrap();
        let bytes = fs::read(&path).unwrap();
        change(&path, first, &mut a, key, 3_000_000, 150).unwrap();
        assert_eq!(fs::read(&path).unwrap(), bytes);
        // Equal microsecond live events commit last; a clear wins the tie.
        change(&path, first, &mut a, key, 4_000_000, 200).unwrap();
        change(&path, first, &mut b, key, 0, 200).unwrap();
        let cleared = fs::read(&path).unwrap();
        change(&path, first, &mut a, key, 5_000_000, 200).unwrap();
        assert_eq!(fs::read(&path).unwrap(), cleared);
        assert!(!read(&path).contains_key(&key));
        // A new boot starts at a much smaller monotonic tick; its event
        // supersedes the old boot without using a wall timestamp.
        let mut new = read_state(&path).0.admission();
        change(&path, second, &mut new, key, 6_000_000, 1).unwrap();
        let journal = read_state(&path).0;
        assert_eq!(journal.positions[&key].micros, 6_000_000);
        assert_eq!(
            journal.boot,
            Some(Boot {
                id: second,
                generation: 2,
                repaired: false,
            })
        );
        let bytes = fs::read(&path).unwrap();
        assert!(change(&path, first, &mut a, key, 7_000_000, 300).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(legacy_read(&bytes).len(), 1);
        assert_eq!(legacy_read(&bytes)[&key].micros, 6_000_000);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bounded_compaction_preserves_tombstone_floor_and_recent_live_receipts() {
        let (root, path) = fixture("floor");
        let id = [3; 16];
        let victim = [41; 32];
        let live = [42; 32];
        let mut bytes = Vec::from(MAGIC);
        encode(
            &mut bytes,
            &boot_key(id),
            Position {
                micros: 0,
                stamp: ordered(1, 0).unwrap(),
            },
        );
        encode(
            &mut bytes,
            &victim,
            Position {
                micros: 9_000_000,
                stamp: ordered(1, 1).unwrap(),
            },
        );
        encode(
            &mut bytes,
            &victim,
            Position {
                micros: 0,
                stamp: ordered(1, 2).unwrap(),
            },
        );
        // More recent distinct deletes make the oldest receipt fall below
        // the retained tombstone budget. Fill the existing append threshold
        // with valid live updates so one actual write triggers compaction.
        for i in 0..=TOMBSTONES {
            let mut key = [0x55; 32];
            key[..8].copy_from_slice(&(i as u64).to_le_bytes());
            encode(
                &mut bytes,
                &key,
                Position {
                    micros: 0,
                    stamp: ordered(1, 10 + i as u64).unwrap(),
                },
            );
        }
        let mut tick = 1000;
        while bytes.len() < 8 + COMPACT * RECORD {
            encode(
                &mut bytes,
                &live,
                Position {
                    micros: tick * 1000,
                    stamp: ordered(1, tick).unwrap(),
                },
            );
            tick += 1;
        }
        fs::write(&path, &bytes).unwrap();
        let prior = read_state(&path).0;
        assert_eq!(prior.deleted.len(), TOMBSTONES);
        assert!(prior.floor >= ordered(1, 2).unwrap());
        assert!(!prior.deleted.contains_key(&victim));
        let mut admission = prior.admission();
        change(&path, id, &mut admission, live, 9_000_000, tick).unwrap();
        let compact = fs::read(&path).unwrap();
        assert!(compact.len() <= 8 + (MAX + TOMBSTONES + 2) * RECORD);
        let after = read_state(&path).0;
        assert_eq!(after.deleted.len(), TOMBSTONES);
        assert!(after.floor >= ordered(1, 2).unwrap());
        assert_eq!(after.positions[&live].micros, 9_000_000);
        assert!(legacy_read(&compact).keys().all(|key| !reserved(key)));
        assert!(!legacy_read(&compact).contains_key(&victim));
        change(&path, id, &mut admission, victim, 6_000_000, 1).unwrap();
        assert_eq!(
            fs::read(&path).unwrap(),
            compact,
            "discarded old event must write no record"
        );
        // A genuinely later event for the discarded key is not rejected.
        change(&path, id, &mut admission, victim, 8_000_000, tick + 1).unwrap();
        assert_eq!(read(&path)[&victim].micros, 8_000_000);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_compaction_and_append_preserve_live_values_and_require_new_receipt() {
        let (root, path) = fixture("legacy");
        let id = [4; 16];
        let a = [51; 32];
        let b = [52; 32];
        let mut old = Admission::Legacy;
        change(&path, id, &mut old, a, 11_000_000, 100).unwrap();
        change(&path, id, &mut old, b, 12_000_000, 110).unwrap();
        assert_eq!(legacy_read(&fs::read(&path).unwrap()).len(), 2);
        // Actual old-v2 append semantics may update the same modern key;
        // keep its physical live value and mark the domain unprovable.
        append_raw(
            &path,
            a,
            Position {
                micros: 13_000_000,
                stamp: 999,
            },
        );
        let state = read_state(&path).0;
        assert_eq!(state.positions[&a].micros, 13_000_000);
        assert!(matches!(state.admission(), Admission::Uncertain { .. }));
        let bytes = fs::read(&path).unwrap();
        assert!(change(&path, id, &mut old, a, 14_000_000, 120).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        // Legacy compaction ignores zero-position metadata and preserves
        // both user values. Marked live receipts without boot are uncertain.
        legacy_compact(&path);
        let state = read_state(&path).0;
        assert!(state.boot.is_none());
        assert!(matches!(state.admission(), Admission::Uncertain { .. }));
        assert_eq!(state.positions[&a].micros, 13_000_000);
        assert_eq!(state.positions[&b].micros, 12_000_000);
        let bytes = fs::read(&path).unwrap();
        assert!(change(&path, id, &mut old, b, 15_000_000, 140).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        // Only a fresh process that observed this exact ambiguous file
        // may establish a new domain; unrelated live values survive.
        let mut fresh = state.admission();
        let mut concurrent_uncertain = fresh;
        change(&path, id, &mut fresh, b, 16_000_000, 150).unwrap();
        let repaired = read_state(&path).0;
        assert_eq!(repaired.positions[&a].micros, 13_000_000);
        assert_eq!(repaired.positions[&b].micros, 16_000_000);
        assert_eq!(
            repaired.boot,
            Some(Boot {
                id,
                generation: 2,
                repaired: true
            })
        );
        let bytes = fs::read(&path).unwrap();
        assert!(change(&path, id, &mut old, b, 17_000_000, 160).is_err());
        assert!(change(&path, id, &mut concurrent_uncertain, b, 18_000_000, 170).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn old_boot_observer_cannot_join_repaired_new_boot_domain() {
        let (root, path) = fixture("repaired-new-boot");
        let previous = [9; 16];
        let current = [10; 16];
        let a = [81; 32];
        let b = [82; 32];
        let c = [83; 32];
        let mut writer = Admission::Legacy;
        change(&path, previous, &mut writer, a, 11_000_000, 100).unwrap();
        change(&path, previous, &mut writer, b, 12_000_000, 110).unwrap();
        // A current-boot instance observed the previous clean domain
        // before any current-boot writer established it.
        let mut stale = read_state(&path).0.admission();
        // A legacy writer interferes before the fresh re-anchor.
        append_raw(
            &path,
            b,
            Position {
                micros: 13_000_000,
                stamp: 999,
            },
        );
        let mut repair = read_state(&path).0.admission();
        change(&path, current, &mut repair, c, 14_000_000, 200).unwrap();
        let journal = read_state(&path).0;
        assert_eq!(
            journal.boot,
            Some(Boot {
                id: current,
                generation: 2,
                repaired: true
            })
        );
        let bytes = fs::read(&path).unwrap();
        assert!(change(&path, current, &mut stale, b, 15_000_000, 100).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(read(&path)[&b].micros, 13_000_000);
        // A genuinely fresh receipt in the repaired domain remains usable.
        let mut fresh = journal.admission();
        change(&path, current, &mut fresh, b, 16_000_000, 300).unwrap();
        assert_eq!(read(&path)[&b].micros, 16_000_000);
        assert_eq!(legacy_read(&fs::read(&path).unwrap()).len(), 3);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn generation_and_tick_overflow_fail_without_mutation() {
        let (root, path) = fixture("overflow");
        let key = [61; 32];
        let id = [5; 16];
        let mut bytes = Vec::from(MAGIC);
        encode(
            &mut bytes,
            &key,
            Position {
                micros: 3_000_000,
                stamp: ordered(GENERATION_MAX, 100).unwrap(),
            },
        );
        encode(
            &mut bytes,
            &boot_key(id),
            Position {
                micros: 0,
                stamp: ordered(GENERATION_MAX, 0).unwrap(),
            },
        );
        fs::write(&path, &bytes).unwrap();
        let mut same = read_state(&path).0.admission();
        assert!(change(&path, id, &mut same, key, 4_000_000, TICK_MAX + 1).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        let mut next = read_state(&path).0.admission();
        assert!(change(&path, [6; 16], &mut next, key, 5_000_000, 1).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn torn_new_domain_marker_and_explicit_retry_do_not_drop_live_receipts() {
        let (root, path) = fixture("torn-domain");
        let key = [71; 32];
        let id = [7; 16];
        let mut bytes = Vec::from(MAGIC);
        encode(
            &mut bytes,
            &key,
            Position {
                micros: 5_000_000,
                stamp: 10,
            },
        ); // actual legacy state
        encode(
            &mut bytes,
            &boot_key(id),
            Position {
                micros: 0,
                stamp: ordered(1, 0).unwrap(),
            },
        );
        bytes.extend_from_slice(b"partial event");
        fs::write(&path, &bytes).unwrap();
        let mut first = Admission::Legacy;
        let other = [72; 32];
        change(&path, id, &mut first, other, 6_000_000, 100).unwrap();
        let repaired = fs::read(&path).unwrap();
        assert_eq!(repaired.len(), 8 + 3 * RECORD);
        assert_eq!(read(&path)[&key].micros, 5_000_000);
        assert_eq!(read(&path)[&other].micros, 6_000_000);
        // Exact explicit failed-write retry can obtain durability without
        // appending bytes; ordinary repeat likewise writes nothing.
        let mut dirty = Changes::new();
        dirty.insert(
            other,
            Change {
                micros: 6_000_000,
                tick: 100,
            },
        );
        write_changes(&path, &dirty, id, &mut first, true).unwrap();
        assert_eq!(fs::read(&path).unwrap(), repaired);
        fs::remove_dir_all(root).unwrap();
    }
}
