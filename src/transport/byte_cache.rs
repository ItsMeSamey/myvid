use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex, OnceLock,
    },
};

const PAGE: usize = 64 * 1024;
const DEFAULT_MIB: usize = 64;
const CURSOR_GUARD: u64 = 1024 * 1024;
type Key = (u64, u64); // source identity, aligned absolute offset

struct Page {
    key: Key,
    data: Box<[u8; PAGE]>,
    start: usize,
    end: usize,
    touched: u64,
}

struct Pool {
    pages: Vec<Option<Page>>,
    index: HashMap<Key, usize>,
    cursors: HashMap<u64, u64>,
    limit: usize,
    tick: u64,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct CacheStats {
    pub(crate) allocated_bytes: u64,
    pub(crate) limit_bytes: u64,
    pub(crate) source_allocated_bytes: u64,
    pub(crate) source_valid_bytes: u64,
    pub(crate) cursor: u64,
    pub(crate) interval: Option<(u64, u64)>,
}

fn pool() -> &'static Mutex<Pool> {
    static POOL: OnceLock<Mutex<Pool>> = OnceLock::new();
    POOL.get_or_init(|| {
        let mib = std::env::var("MYVID_COMPRESSED_CACHE_MIB")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(DEFAULT_MIB)
            .clamp(16, 128);
        Mutex::new(Pool {
            pages: Vec::new(),
            index: HashMap::new(),
            cursors: HashMap::new(),
            limit: mib * 1024 * 1024 / PAGE,
            tick: 0,
        })
    })
}

pub(super) struct ByteCache {
    id: u64,
    cursor: AtomicU64,
}
impl ByteCache {
    pub(super) fn new() -> Self {
        static SERIAL: AtomicU64 = AtomicU64::new(1);
        let id = SERIAL
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_add(1))
            .expect("compressed byte-cache identity exhausted");
        Self {
            id,
            cursor: AtomicU64::new(0),
        }
    }

    pub(super) fn id(&self) -> u64 {
        self.id
    }

    pub(super) fn delivered(&self, cursor: u64) {
        let previous = self.cursor.swap(cursor, Ordering::Relaxed);
        if previous == 0 || previous / PAGE as u64 != cursor / PAGE as u64 {
            pool().lock().unwrap().cursors.insert(self.id, cursor);
        }
    }

    pub(super) fn write(&self, mut offset: u64, mut bytes: &[u8]) {
        let mut p = pool().lock().unwrap();
        while !bytes.is_empty() {
            let base = offset / PAGE as u64 * PAGE as u64;
            let start = (offset - base) as usize;
            let count = bytes.len().min(PAGE - start);
            let end = start + count;
            let key = (self.id, base);
            p.tick += 1;
            let tick = p.tick;
            let i = if let Some(&i) = p.index.get(&key) {
                i
            } else {
                let i = if let Some(i) = p.pages.iter().position(Option::is_none) {
                    i
                } else if p.pages.len() < p.limit {
                    let i = p.pages.len();
                    p.pages.push(None);
                    i
                } else {
                    p.pages
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, slot)| {
                            let page = slot.as_ref().unwrap();
                            // Prefer keeping recently served near-cursor bytes
                            // over another endpoint's speculative read-ahead.
                            // If all are protected, the same LRU limit applies.
                            let protected = p
                                .cursors
                                .get(&page.key.0)
                                .is_some_and(|cursor| page.key.1.abs_diff(*cursor) <= CURSOR_GUARD);
                            (protected, page.touched)
                        })
                        .unwrap()
                        .0
                };
                // Re-use the evicted memory. Even temporary replacement cannot
                // allocate above the hard process-wide payload ceiling.
                let data = if let Some(old) = p.pages[i].take() {
                    p.index.remove(&old.key);
                    old.data
                } else {
                    Box::new([0; PAGE])
                };
                p.pages[i] = Some(Page {
                    key,
                    data,
                    start,
                    end,
                    touched: tick,
                });
                p.index.insert(key, i);
                i
            };
            let page = p.pages[i].as_mut().unwrap();
            // One contiguous interval per page: never imply bytes in a disjoint
            // hole are present. Adjacent/overlapping valid fills are merged.
            if start <= page.end && end >= page.start {
                page.start = start.min(page.start);
                page.end = end.max(page.end);
            } else {
                page.start = start;
                page.end = end;
            }
            page.data[start..end].copy_from_slice(&bytes[..count]);
            page.touched = tick;
            bytes = &bytes[count..];
            offset += count as u64;
        }
    }

    pub(super) fn read(&self, offset: u64, target: &mut [u8]) -> usize {
        let base = offset / PAGE as u64 * PAGE as u64;
        let start = (offset - base) as usize;
        let mut p = pool().lock().unwrap();
        let Some(&i) = p.index.get(&(self.id, base)) else {
            return 0;
        };
        p.tick += 1;
        let tick = p.tick;
        let page = p.pages[i].as_mut().unwrap();
        if !(page.start..page.end).contains(&start) {
            return 0;
        }
        let count = target.len().min(page.end - start);
        target[..count].copy_from_slice(&page.data[start..start + count]);
        page.touched = tick;
        count
    }

    pub(super) fn stats(&self) -> Option<CacheStats> {
        let p = pool().try_lock().ok()?;
        let mut global = 0;
        let mut local = 0;
        let mut valid = 0;
        for page in p.pages.iter().flatten() {
            global += PAGE as u64;
            if page.key.0 == self.id {
                local += PAGE as u64;
                valid += (page.end - page.start) as u64;
            }
        }
        let cursor = self.cursor.load(Ordering::Relaxed);
        let lookup = |at| {
            let base = at / PAGE as u64 * PAGE as u64;
            let page = p.pages[*p.index.get(&(self.id, base))?].as_ref()?;
            let (lo, hi) = (base + page.start as u64, base + page.end as u64);
            (lo..hi).contains(&at).then_some((lo, hi))
        };
        let interval = lookup(cursor)
            .or_else(|| cursor.checked_sub(1).and_then(lookup))
            .map(|(mut lo, mut hi)| {
                while let Some((previous, _)) = lo.checked_sub(1).and_then(lookup) {
                    lo = previous;
                }
                while let Some((_, next)) = lookup(hi) {
                    hi = next;
                }
                (lo, hi)
            });
        Some(CacheStats {
            allocated_bytes: global,
            limit_bytes: (p.limit * PAGE) as u64,
            source_allocated_bytes: local,
            source_valid_bytes: valid,
            cursor,
            interval,
        })
    }
}

impl Drop for ByteCache {
    fn drop(&mut self) {
        let mut p = pool().lock().unwrap();
        let p = &mut *p;
        p.cursors.remove(&self.id);
        p.index.retain(|(source, _), i| {
            if *source == self.id {
                p.pages[*i] = None;
                false
            } else {
                true
            }
        });
    }
}
