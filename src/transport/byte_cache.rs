use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Condvar, Mutex, OnceLock,
    },
};

const PAGE: usize = 64 * 1024;
const DEFAULT_MIB: usize = 128;
const RESERVE_PAGES: usize = 8 * 1024 * 1024 / PAGE;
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
    cursors: HashMap<u64, Cursor>,
    limit: usize,
    tick: u64,
    active_playback: Option<u64>,
    coverage_revision: u64,
    sample: Option<StatsMemo>,
    #[cfg(test)]
    sample_scans: usize,
}

#[derive(Default)]
struct Cursor {
    generation: u64,
    delivered: u64,
    sequential: u64,
    recoverable: bool,
    // A once-verified route can subsequently refuse every exact Range.
    // Its admission policy is sticky for this representation's lifetime.
    range_disabled: bool,
    archive_stream: bool,
    range_pin: Option<(u64, u64)>,
    sequential_waiting: Option<u64>,
    // A previously selected playlist stream can keep its bytes while
    // there is spare RAM, but must not pin the next selected source out.
    parked: bool,
    // Reselection alone proves no missing bytes were re-fetched. Retain
    // responsibility for prior parked loss until the route is destroyed.
    parked_loss: bool,
    reclaimed: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SampleKey {
    revision: u64,
    source: u64,
    cursor: u64,
    probe: Option<u64>,
    recoverable: bool,
}

struct StatsMemo {
    key: SampleKey,
    value: (CacheStats, Option<(u64, u64)>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CacheStats {
    pub(crate) allocated_bytes: u64,
    pub(crate) limit_bytes: u64,
    pub(crate) reserve_bytes: u64,
    pub(crate) reserve_limit_bytes: u64,
    pub(crate) source_allocated_bytes: u64,
    pub(crate) source_valid_bytes: u64,
    pub(crate) cursor: u64,
    pub(crate) interval: Option<(u64, u64)>,
    pub(crate) source_length: Option<u64>,
    pub(crate) range_verified: bool,
    pub(crate) strong_validator: bool,
}

fn pool() -> &'static (Mutex<Pool>, Condvar) {
    static POOL: OnceLock<(Mutex<Pool>, Condvar)> = OnceLock::new();
    POOL.get_or_init(|| {
        let mib = std::env::var("MYVID_COMPRESSED_CACHE_MIB")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(DEFAULT_MIB)
            .clamp(16, 128);
        (
            Mutex::new(Pool {
                pages: Vec::new(),
                index: HashMap::new(),
                cursors: HashMap::new(),
                limit: mib * 1024 * 1024 / PAGE,
                tick: 0,
                active_playback: None,
                coverage_revision: 0,
                sample: None,
                #[cfg(test)]
                sample_scans: 0,
            }),
            Condvar::new(),
        )
    })
}

impl Pool {
    // A read/touch or rewriting the same valid byte interval cannot alter
    // coverage telemetry. Invalidate only at actual ownership/extent
    // changes while the existing pool guard owns the mutation.
    fn coverage_changed(&mut self) {
        self.coverage_revision = self.coverage_revision.wrapping_add(1);
        self.sample = None;
    }

    fn install_page(&mut self, i:usize, page:Page) {
        let key=page.key;
        self.pages[i]=Some(page);
        self.index.insert(key,i);
        self.coverage_changed();
    }

    fn remove_source(&mut self, id:u64) {
        self.cursors.remove(&id);
        if self.active_playback==Some(id){self.active_playback=None;}
        let before=self.index.len();
        self.index.retain(|(source,_),i|{
            if *source==id { self.pages[*i]=None; false } else {true}
        });
        if self.index.len()!=before {self.coverage_changed();}
    }

    fn fill_page(&mut self, i: usize, start: usize, bytes: &[u8], tick: u64) {
        let end = start + bytes.len();
        let page = self.pages[i].as_mut().unwrap();
        let old = (page.start, page.end);
        // Never claim a disjoint hole is valid.
        if start <= page.end && end >= page.start {
            page.start = start.min(page.start);
            page.end = end.max(page.end);
        } else {
            page.start = start;
            page.end = end;
        }
        page.data[start..end].copy_from_slice(bytes);
        page.touched = tick;
        if old != (page.start, page.end) {
            self.coverage_changed();
        }
    }

    fn sample_stats(&mut self, id: u64, cursor: u64, probe: Option<u64>) -> (CacheStats, Option<(u64,u64)>) {
        // Exact current cursor and media probe have different interval
        // semantics at an exclusive end. Never conflate or round them.
        let recoverable = self.cursors.get(&id).is_some_and(|c| c.recoverable);
        let key = SampleKey { revision: self.coverage_revision, source: id, cursor, probe, recoverable };
        if let Some(sample) = self.sample.as_ref().filter(|s| s.key == key) {
            return sample.value;
        }
        // Counts depend on coverage and source, not on the moving cursor,
        // probe, or range-verification flag. The pool lock already covers
        // the revision and all pages observed here.
        let previous = self.sample.as_ref().filter(|s| {
            s.key.revision == key.revision && s.key.source == id
        });
        let (global, local, valid) = if let Some(sample) = previous {
            let stats = sample.value.0;
            (stats.allocated_bytes, stats.source_allocated_bytes, stats.source_valid_bytes)
        } else {
            #[cfg(test)]
            { self.sample_scans += 1; }
            let mut global = 0;
            let mut local = 0;
            let mut valid = 0;
            for page in self.pages.iter().flatten() {
                global += PAGE as u64;
                if page.key.0 == id {
                    local += PAGE as u64;
                    valid += (page.end - page.start) as u64;
                }
            }
            (global, local, valid)
        };
        let lookup = |at| {
            let base = at / PAGE as u64 * PAGE as u64;
            let page = self.pages[*self.index.get(&(id, base))?].as_ref()?;
            let (lo, hi) = (base + page.start as u64, base + page.end as u64);
            (lo..hi).contains(&at).then_some((lo, hi))
        };
        let expand=|(mut lo, mut hi):(u64,u64)| {
            while let Some((previous, _)) = lo.checked_sub(1).and_then(lookup) {lo = previous;}
            while let Some((_, next)) = lookup(hi) {hi = next;}
            (lo, hi)
        };
        // A previously expanded maximal extent remains exact throughout
        // this coverage revision. Cursor semantics include its exclusive
        // end (the one-byte fallback); positive media probes do not.
        let previous_windows = previous.map(|s| [s.value.0.interval, s.value.1])
            .unwrap_or([None, None]);
        let cached_window = |at, inclusive_end| {
            previous_windows.iter().flatten().copied().find(|&(lo, hi)| {
                lo <= at && (at < hi || (inclusive_end && at == hi))
            })
        };
        let interval = cached_window(cursor, true)
            .or_else(|| lookup(cursor).or_else(||cursor.checked_sub(1).and_then(lookup)).map(expand));
        let media=probe.and_then(|at|{
            interval.filter(|&(lo,hi)|lo<=at&&at<hi)
                .or_else(||cached_window(at, false))
                .or_else(||lookup(at).map(expand))
        });
        let value = (CacheStats {
            allocated_bytes: global,
            limit_bytes: (self.limit * PAGE) as u64,
            reserve_bytes: global.saturating_sub((self.limit * PAGE) as u64),
            reserve_limit_bytes: (RESERVE_PAGES * PAGE) as u64,
            source_allocated_bytes: local,
            source_valid_bytes: valid,
            cursor,
            interval,
            source_length: None,
            range_verified: recoverable,
            strong_validator: false,
        },media);
        self.sample = Some(StatsMemo { key, value });
        value
    }

    fn future(&self) -> u64 {
        ((self.limit * 3 / 4) * PAGE) as u64
    }

    fn eviction_rank(&self, page: &Page) -> u8 {
        let Some(cursor) = self.cursors.get(&page.key.0) else {
            return 0;
        };
        let (lo, hi) = (page.key.1, page.key.1.saturating_add(PAGE as u64));
        if cursor.parked || cursor.reclaimed {
            return 0;
        }
        if cursor.archive_stream {
            return if hi > cursor.sequential { 3 } else { 0 };
        }
        if cursor
            .range_pin
            .is_some_and(|(_, at)| hi > at && lo < at.saturating_add(self.future()))
        {
            return 3;
        }
        if !cursor.recoverable && hi > cursor.sequential {
            // Unread forward-only data cannot be recovered by range requests.
            // Backpressure the writer rather than evict it under global pressure.
            return 3;
        }
        let history = (self.limit * PAGE) as u64 - self.future();
        if hi > cursor.delivered.saturating_sub(history)
            && lo < cursor.delivered.saturating_add(self.future())
        {
            return 1;
        }
        0
    }

    fn victim(&self) -> Option<usize> {
        self.pages
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| {
                let page = slot.as_ref()?;
                let rank = self.eviction_rank(page);
                (rank < 3).then_some((i, rank, page.touched))
            })
            .min_by_key(|(_, rank, touched)| (*rank, *touched))
            .map(|(i, _, _)| i)
    }

    fn select_playback(&mut self,id:Option<u64>)->bool {
        if self.active_playback != id {
            if let Some(previous)=self.active_playback {
                if let Some(cursor)=self.cursors.get_mut(&previous){
                    cursor.parked=true;
                    // A refusal while selected must not invalidate that
                    // active reader. Apply the same missing-byte policy
                    // at the next park before permitting a future reopen.
                    if cursor.range_disabled && cursor.parked_loss && !cursor.archive_stream {
                        cursor.reclaimed=true;
                    }
                }
            }
            self.active_playback=id;
        }
        if let Some(id)=id {
            let cursor=self.cursors.entry(id).or_default();
            cursor.parked=false;
            cursor.reclaimed
        }else{false}
    }

    fn evict(&mut self,i:usize)->(Page,bool) {
        let page=self.pages[i].take().unwrap();
        self.index.remove(&page.key);
        self.coverage_changed();
        let mut lost=false;
        if let Some(cursor)=self.cursors.get_mut(&page.key.0) {
            // An unverified previous stream cannot recreate a missing
            // header or unread byte. Do not silently pretend it can resume.
            if cursor.parked && !cursor.archive_stream && !cursor.reclaimed {
                cursor.parked_loss=true;
                if !cursor.recoverable {
                    cursor.reclaimed=true;lost=true;
                }
            }
        }
        (page,lost)
    }

    fn free_slot(&mut self) -> usize {
        if self.index.len() < self.pages.len() {
            return self.pages.iter().position(Option::is_none).unwrap();
        }
        let i = self.pages.len();
        self.pages.push(None);
        i
    }

    fn trim_reserve(&mut self) {
        while self.index.len() > self.limit {
            let Some(i) = self.victim() else { break };
            self.evict(i);
        }
    }

    fn needs_reserve(&self, id: u64, base: u64) -> bool {
        // Emergency capacity is for a reader waiting on a byte, never
        // speculative prefetch. Allow the following page for a callback
        // that spans a page boundary before its frontier can be published.
        self.cursors.get(&id).is_some_and(|cursor| {
            cursor
                .range_pin
                .map(|(_, at)| at)
                .or(cursor.sequential_waiting)
                .is_some_and(|at| base <= at.saturating_add(PAGE as u64))
        })
    }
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

    // Called by the playlist before opening a chosen row, not by a
    // background archive or old socket. One selected playback authority.
    pub(super) fn active_playback()->Option<u64> {
        pool().0.lock().unwrap().active_playback
    }

    pub(super) fn select_playback(cache:Option<&Self>)->(bool,Option<u64>) {
        let mut p=pool().0.lock().unwrap();
        let next=cache.map(|cache|cache.id);
        let previous=p.active_playback.filter(|id|Some(*id)!=next);
        let lost=p.select_playback(next);
        pool().1.notify_all();
        (lost,previous)
    }

    pub(super) fn parked_or_reclaimed(&self)->bool {
        pool().0.lock().unwrap().cursors.get(&self.id).is_some_and(|c|c.parked||c.reclaimed)
    }

    // A producer already waiting for reader demand can sleep on the pool
    // instead after its selection changes. No transfer-state lock is held.
    pub(super) fn wait_until_selected(&self, stop:&AtomicBool)->bool {
        let mut p=pool().0.lock().unwrap();
        loop {
            if stop.load(Ordering::Acquire){return false;}
            match p.cursors.get(&self.id) {
                Some(c) if c.reclaimed=>return false,
                Some(c) if c.parked=>p=pool().1.wait(p).unwrap(),
                _=>return true,
            }
        }
    }

    pub(super) fn reclaimed(&self)->bool {
        pool().0.lock().unwrap().cursors.get(&self.id).is_some_and(|c|c.reclaimed)
    }

    // A parked endpoint remains available for later selection, but an old
    // demuxer cannot admit another reader while playback belongs elsewhere.
    pub(super) fn unavailable_reader_status(&self)->Option<&'static str> {
        let p=pool().0.lock().unwrap();
        let cursor=p.cursors.get(&self.id)?;
        if cursor.reclaimed{Some("410 Gone")}
        else if cursor.parked{Some("409 Conflict")}
        else{None}
    }

    // Called under the endpoint's transfer-state lock after advancing its
    // atomic reader generation. Preserve bytes and delivered/demand cursors;
    // only discard the superseded reader's pins and pending demand.
    pub(super) fn retire_reader(&self,generation:u64) {
        let mut p=pool().0.lock().unwrap();
        if let Some(cursor)=p.cursors.get_mut(&self.id) {
            if generation>=cursor.generation {
                cursor.generation=generation;
                cursor.range_pin=None;
                cursor.sequential_waiting=None;
            }
        }
        // A range producer may be asleep on this CV with a stale generation.
        // Wake it under the same mutex as its predicate.
        pool().1.notify_all();
    }

    pub(super) fn try_reclaimed(&self)->Option<bool> {
        Some(pool().0.try_lock().ok()?.cursors.get(&self.id).is_some_and(|c|c.reclaimed))
    }

    pub(super) fn wake_waiters(&self) {
        // Cancellation uses the same pool lock as a parked writer's
        // predicate check, so there is no lost notification.
        let _pool=pool().0.lock().unwrap();
        pool().1.notify_all();
    }

    pub(super) fn begin_read(&self, generation: u64, offset: u64) {
        let mut p = pool().0.lock().unwrap();
        let cursor = p.cursors.entry(self.id).or_default();
        if generation >= cursor.generation {
            cursor.generation = generation;
            cursor.delivered = offset;
            cursor.range_pin = None;
            cursor.sequential_waiting = None;
            self.cursor.store(offset, Ordering::Relaxed);
            p.trim_reserve();
            pool().1.notify_all();
        }
    }

    // A classified archive has exactly one monotonically advancing reader.
    // It cannot need old bytes, even if it has a strong HTTP validator.
    pub(super) fn begin_archive(&self, generation: u64) {
        self.begin_read(generation, 0);
        pool().0.lock().unwrap().cursors.entry(self.id).or_default().archive_stream = true;
    }

    // One consumer publication per socket block. Advance the delivered
    // cursor and sequential demand atomically under the shared pool lock.
    // Sparse reads do not move the original sequential producer forward.
    pub(super) fn deliver_and_demand(&self, generation: u64, offset: u64, sequential: bool) -> bool {
        let mut p = pool().0.lock().unwrap();
        let cursor = p.cursors.entry(self.id).or_default();
        if cursor.generation != generation {
            return false;
        }
        cursor.delivered = offset;
        self.cursor.store(offset, Ordering::Relaxed);
        if sequential {
            cursor.sequential = cursor.sequential.max(offset);
            if cursor.sequential_waiting.is_some_and(|at| offset > at) {
                cursor.sequential_waiting = None;
            }
            p.trim_reserve();
            pool().1.notify_all();
        }
        true
    }

    pub(super) fn sequential_demand(&self, generation: u64, offset: u64) -> bool {
        let mut p = pool().0.lock().unwrap();
        let cursor = p.cursors.entry(self.id).or_default();
        if cursor.generation != generation {
            return false;
        }
        cursor.sequential = cursor.sequential.max(offset);
        if cursor.sequential_waiting.is_some_and(|at| offset > at) {
            cursor.sequential_waiting = None;
        }
        p.trim_reserve();
        pool().1.notify_all();
        true
    }

    pub(super) fn sequential_waiting(&self, generation: u64, offset: u64) {
        let mut p = pool().0.lock().unwrap();
        let cursor = p.cursors.entry(self.id).or_default();
        if cursor.generation == generation {
            cursor.sequential_waiting = Some(offset);
            pool().1.notify_all();
        }
    }

    pub(super) fn range_verified(&self, generation: u64, offset: u64) -> bool {
        let mut p = pool().0.lock().unwrap();
        let cursor = p.cursors.entry(self.id).or_default();
        if cursor.generation != generation {
            return false;
        }
        self.cursor.store(offset, Ordering::Relaxed);
        cursor.recoverable = !cursor.range_disabled;
        cursor.delivered = offset;
        cursor.range_pin = Some((generation, offset));
        p.trim_reserve();
        pool().1.notify_all();
        true
    }

    pub(super) fn range_recovered(&self) {
        let mut p = pool().0.lock().unwrap();
        let cursor = p.cursors.entry(self.id).or_default();
        cursor.recoverable = !cursor.range_disabled;
        p.trim_reserve();
        pool().1.notify_all();
    }

    // Match the transport's permanent refusal policy. Do not invalidate
    // retained bytes or an already-admitted reader; only stop banking on
    // absent bytes being recoverable on a later selection.
    pub(super) fn range_unavailable(&self) {
        let mut p = pool().0.lock().unwrap();
        let cursor = p.cursors.entry(self.id).or_default();
        cursor.range_disabled = true;
        cursor.recoverable = false;
        if cursor.parked && cursor.parked_loss && !cursor.archive_stream {
            cursor.reclaimed = true;
        }
        pool().1.notify_all();
    }

    // Whether the original sequential producer's grant can have changed.
    // A far sparse range does not wake the unrelated prefix writer per block.
    pub(super) fn range_delivered(&self, generation: u64, offset: u64) -> bool {
        let mut p = pool().0.lock().unwrap();
        let cursor = p.cursors.entry(self.id).or_default();
        if cursor.generation != generation {
            return false;
        }
        let boundary=cursor.sequential.saturating_add(CURSOR_GUARD);
        let grant_changed=(cursor.delivered>boundary)!=(offset>boundary)
            || cursor.delivered.min(cursor.sequential)!=offset.min(cursor.sequential);
        self.cursor.store(offset, Ordering::Relaxed);
        cursor.delivered = offset;
        cursor.range_pin = Some((generation, offset));
        p.trim_reserve();
        pool().1.notify_all();
        grant_changed
    }

    pub(super) fn range_finished(&self, generation: u64) {
        let mut p = pool().0.lock().unwrap();
        if let Some(cursor) = p.cursors.get_mut(&self.id) {
            if cursor
                .range_pin
                .is_some_and(|(owner, _)| owner == generation)
            {
                cursor.range_pin = None;
            }
        }
        p.trim_reserve();
        pool().1.notify_all();
    }

    pub(super) fn read_ahead(&self) -> u64 {
        pool().0.lock().unwrap().future()
    }

    pub(super) fn sequential_limit(&self, demand: u64, normal: u64) -> u64 {
        let cursor = self.cursor.load(Ordering::Relaxed);
        if cursor > demand.saturating_add(CURSOR_GUARD) {
            // A sparse reader is active elsewhere. Do not let the old
            // sequential origin compete for the current range's history.
            demand.saturating_add(CURSOR_GUARD)
        } else {
            // Sequential demand is a high-water mark, not the current
            // reader position after a warm rewind. Never download new
            // bytes beyond that reader's future budget; keep all already
            // retained (including nonrecoverable unread) data untouched.
            cursor.min(demand).saturating_add(normal)
        }
    }

    pub(super) fn write_sequential(
        &self,
        offset: u64,
        bytes: &[u8],
        stop: &AtomicBool,
    ) -> bool {
        self.write_while(offset,bytes,||!stop.load(Ordering::Acquire))
    }

    pub(super) fn write_while(&self,mut offset:u64,mut bytes:&[u8],current:impl Fn()->bool)->bool {
        let mut p = pool().0.lock().unwrap();
        p.cursors.entry(self.id).or_default();
        while !bytes.is_empty() {
            if !current() || p.cursors.get(&self.id).is_some_and(|c|c.reclaimed) {
                return false;
            }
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
                // Archive read-ahead is smaller than one page. Recycle
                // consumed pages from this stream first, before creating a
                // new allocation, even if the process pool isn't full.
                let archive_reuse = p.cursors.get(&self.id)
                    .filter(|cursor| cursor.archive_stream)
                    .and_then(|cursor| {
                        [PAGE as u64, 2 * PAGE as u64].into_iter().find_map(|distance| {
                            let older = base.checked_sub(distance)?;
                            (older.saturating_add(PAGE as u64) <= cursor.sequential)
                                .then(|| p.index.get(&(self.id, older)).copied()).flatten()
                        })
                    });
                let i = if let Some(i) = archive_reuse {
                    i
                } else if p.index.len() < p.limit {
                    p.free_slot()
                } else {
                    // A parked producer has no active playback demand; it
                    // may retain free space, but must never evict another
                    // route while its last reader is no longer selected.
                    if p.cursors.get(&self.id).is_some_and(|c|c.parked) {
                        p=pool().1.wait(p).unwrap();
                        continue;
                    }
                    let old = base
                        .checked_sub((p.limit * PAGE) as u64)
                        .and_then(|base| p.index.get(&(self.id, base)).copied())
                        .filter(|i| p.eviction_rank(p.pages[*i].as_ref().unwrap()) == 0);
                    if let Some(i) = old.or_else(|| p.victim()) {
                        i
                    } else if p.index.len() < p.limit + RESERVE_PAGES
                        && p.needs_reserve(self.id, base)
                    {
                        // Only allocate the emergency reserve if every normal
                        // page is pinned by an incomplete, unread transfer.
                        p.free_slot()
                    } else {
                        p = pool()
                            .1
                            .wait_timeout(p, std::time::Duration::from_millis(100))
                            .unwrap()
                            .0;
                        continue;
                    }
                };
                // Re-use the evicted memory. Even temporary replacement cannot
                // allocate above the hard process-wide payload ceiling.
                let data = if p.pages[i].is_some() {
                    let (old,lost)=p.evict(i);
                    if lost{pool().1.notify_all();}
                    old.data
                } else {
                    Box::new([0; PAGE])
                };
                p.install_page(i,Page {
                    key,
                    data,
                    start,
                    end,
                    touched: tick,
                });
                i
            };
            p.fill_page(i, start, &bytes[..count], tick);
            bytes = &bytes[count..];
            offset += count as u64;
        }
        true
    }

    pub(super) fn read(&self, offset: u64, target: &mut [u8]) -> usize {
        let base = offset / PAGE as u64 * PAGE as u64;
        let start = (offset - base) as usize;
        let mut p = pool().0.lock().unwrap();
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

    /// Admission needs only the first byte, not a walk over the full window.
    pub(super) fn has_byte(&self,at:u64)->bool {
        let base=at/PAGE as u64*PAGE as u64;
        let offset=(at-base) as usize;
        let p=pool().0.lock().unwrap();
        p.index.get(&(self.id,base)).and_then(|&i|p.pages[i].as_ref())
            .is_some_and(|page|(page.start..page.end).contains(&offset))
    }

    /// Exclusive end of the contiguous interval starting at this cursor.
    /// Used once when admitting a new sparse HTTP reader, not per packet.
    pub(super) fn contiguous_end(&self,mut at:u64)->u64 {
        let p=pool().0.lock().unwrap();
        loop {
            let base=at/PAGE as u64*PAGE as u64;
            let Some(page)=p.index.get(&(self.id,base)).and_then(|&i|p.pages[i].as_ref()) else {break};
            let lo=base+page.start as u64;let hi=base+page.end as u64;
            if !(lo..hi).contains(&at){break;}
            at=hi;
        }
        at
    }
    pub(super) fn stats(&self) -> Option<CacheStats> {
        self.stats_with_probe(None).map(|(stats,_)|stats)
    }
    // A media-packet byte position is not the AVIO transport cursor. Sample
    // both under the same pool guard; only a positive byte hit can anchor
    // the packet interval (unlike the cursor's exclusive-end fallback).
    pub(super) fn stats_with_probe(&self,probe:Option<u64>)->Option<(CacheStats,Option<(u64,u64)>)>{
        let mut p = pool().0.try_lock().ok()?;
        let cursor = self.cursor.load(Ordering::Relaxed);
        Some(p.sample_stats(self.id,cursor,probe))
    }
}

impl Drop for ByteCache {
    fn drop(&mut self) {
        let mut p = pool().0.lock().unwrap();
        p.remove_source(self.id);
        pool().1.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Frozen 1b5c930e reference: compare acceptance/interval/count semantics
    // against the previous full-scan implementation, not another optimized path.
    fn previous_sample_stats(p: &mut Pool, id: u64, cursor: u64, probe: Option<u64>) -> (CacheStats, Option<(u64,u64)>) {
        // Exact current cursor and media probe have different interval
        // semantics at an exclusive end. Never conflate or round them.
        let recoverable = p.cursors.get(&id).is_some_and(|c| c.recoverable);
        let key = SampleKey { revision: p.coverage_revision, source: id, cursor, probe, recoverable };
        if let Some(sample) = p.sample.as_ref().filter(|s| s.key == key) {
            return sample.value;
        }
        #[cfg(test)]
        { p.sample_scans += 1; }
        let mut global = 0;
        let mut local = 0;
        let mut valid = 0;
        for page in p.pages.iter().flatten() {
            global += PAGE as u64;
            if page.key.0 == id {
                local += PAGE as u64;
                valid += (page.end - page.start) as u64;
            }
        }
        let lookup = |at| {
            let base = at / PAGE as u64 * PAGE as u64;
            let page = p.pages[*p.index.get(&(id, base))?].as_ref()?;
            let (lo, hi) = (base + page.start as u64, base + page.end as u64);
            (lo..hi).contains(&at).then_some((lo, hi))
        };
        let expand=|(mut lo, mut hi):(u64,u64)| {
            while let Some((previous, _)) = lo.checked_sub(1).and_then(lookup) {lo = previous;}
            while let Some((_, next)) = lookup(hi) {hi = next;}
            (lo, hi)
        };
        let interval = lookup(cursor).or_else(||cursor.checked_sub(1).and_then(lookup)).map(expand);
        let media=probe.and_then(|at|{
            if let Some(window)=interval.filter(|&(lo,hi)|lo<=at&&at<hi){Some(window)}
            else{lookup(at).map(expand)}
        });
        let value = (CacheStats {
            allocated_bytes: global,
            limit_bytes: (p.limit * PAGE) as u64,
            reserve_bytes: global.saturating_sub((p.limit * PAGE) as u64),
            reserve_limit_bytes: (RESERVE_PAGES * PAGE) as u64,
            source_allocated_bytes: local,
            source_valid_bytes: valid,
            cursor,
            interval,
            source_length: None,
            range_verified: recoverable,
            strong_validator: false,
        },media);
        p.sample = Some(StatsMemo { key, value });
        value
    }


    fn moving_fixture() -> Pool {
        let mut p=Pool{pages:Vec::new(),index:HashMap::new(),cursors:HashMap::new(),limit:8,
            tick:0,active_playback:None,coverage_revision:0,sample:None,sample_scans:0};
        for (id,base,start,end) in [
            (1,0,0,PAGE),(1,PAGE as u64,0,20),(1,3*PAGE as u64,10,20),
            (2,0,0,100),
        ] {
            let i=p.free_slot();
            p.install_page(i, Page{key:(id,base),data:Box::new([0;PAGE]),start,end,touched:0});
        }
        p
    }

    #[test]
    fn moving_cursor_reuses_counts_and_only_exact_maximal_extents() {
        let mut p=moving_fixture();
        let mut previous=moving_fixture();
        let page=PAGE as u64;
        let island=3*page+10;
        fn check(p:&mut Pool, old:&mut Pool, id:u64, cursor:u64, probe:Option<u64>) {
            assert_eq!(p.sample_stats(id,cursor,probe),previous_sample_stats(old,id,cursor,probe));
        }

        // One hundred advancing observations in stable coverage (including
        // media probes moving independently in another extent).
        for cursor in 0..100 {
            check(&mut p,&mut previous,1,cursor,Some(island+cursor%10));
        }
        assert_eq!((previous.sample_scans,p.sample_scans),(100,1));
        println!("stable moving samples: previous full scans={}, current full scans={}", previous.sample_scans,p.sample_scans);
        for (cursor,probe) in [
            (page+20,Some(page+20)), // cursor includes exclusive end; probe excludes
            (page+21,Some(0)),       // gap, seek backward
            (island,Some(island+10)),
            (island+10,Some(island+9)),
            (island+11,Some(island-1)),
            (0,None),
            (u64::MAX,Some(u64::MAX)),
            (page-1,Some(page)),
        ] {
            check(&mut p,&mut previous,1,cursor,probe);
        }
        assert_eq!(p.sample_scans,1);
        for pool in [&mut p,&mut previous] {
            pool.cursors.entry(1).or_default().recoverable=true;
        }
        check(&mut p,&mut previous,1,0,Some(island));
        assert_eq!(p.sample_scans,1);
        check(&mut p,&mut previous,2,99,Some(100));
        check(&mut p,&mut previous,1,0,Some(island));
        assert_eq!(p.sample_scans,3);
        for pool in [&mut p,&mut previous] {
            let b=pool.index[&(1,page)];
            pool.fill_page(b,20,&[1;4],1);
        }
        check(&mut p,&mut previous,1,page+23,Some(page+24));
        for pool in [&mut p,&mut previous] {
            let b=pool.index[&(1,3*page)];
            pool.fill_page(b,30,&[2;4],2);
        }
        check(&mut p,&mut previous,1,island,Some(island+20));
        for pool in [&mut p,&mut previous] {
            let foreign=pool.index[&(2,0)];
            pool.evict(foreign);
        }
        check(&mut p,&mut previous,1,page,Some(island+20));
        assert_eq!(p.sample_scans,6);
        // Revision wrap never resurrects a prior memo.
        for pool in [&mut p,&mut previous] {
            pool.coverage_revision=u64::MAX;
            pool.coverage_changed();
            assert!(pool.sample.is_none());
            assert_eq!(pool.coverage_revision,0);
        }
        check(&mut p,&mut previous,1,page,Some(island+20));
        assert_eq!(p.sample_scans,7);
        for pool in [&mut p,&mut previous] {
            pool.remove_source(1);
        }
        check(&mut p,&mut previous,1,0,Some(island));
        assert_eq!(p.sample_scans,8);
    }

    #[test]
    fn stable_sample_avoids_all_page_and_interval_walks_until_exact_change() {
        let mut p=Pool{pages:Vec::new(),index:HashMap::new(),cursors:HashMap::new(),limit:8,
            tick:0,active_playback:None,coverage_revision:0,sample:None,sample_scans:0};
        let add=|p:&mut Pool,id:u64,base:u64,start:usize,end:usize|{
            let i=p.free_slot();let key=(id,base);
            p.install_page(i,Page{key,data:Box::new([0;PAGE]),start,end,touched:0});i
        };
        let a=add(&mut p,1,0,0,PAGE);
        let b=add(&mut p,1,PAGE as u64,0,20);
        let island=add(&mut p,1,3*PAGE as u64,10,20);
        let foreign=add(&mut p,2,0,0,1);
        let cursor=PAGE as u64+20;
        let probe=Some(3*PAGE as u64+12);
        let first=p.sample_stats(1,cursor,probe);
        assert_eq!(first.0.interval,Some((0,cursor)));
        assert_eq!(first.1,Some((3*PAGE as u64+10,3*PAGE as u64+20)));
        assert_eq!(first.0.source_valid_bytes,PAGE as u64+30);
        assert_eq!(first.0.allocated_bytes,4*PAGE as u64);
        for tick in 1..101 {
            p.fill_page(a,0,&[5;4],tick);
            assert_eq!(p.sample_stats(1,cursor,probe),first);
        }
        assert_eq!(p.sample_scans,1);
        p.fill_page(b,20,&[6;2],101);
        let grown=p.sample_stats(1,cursor,probe);
        assert_eq!(grown.0.interval,Some((0,cursor+2)));
        assert_eq!(grown.0.source_valid_bytes,first.0.source_valid_bytes+2);
        assert_eq!(p.sample_scans,2);
        assert_eq!(p.sample_stats(1,cursor,Some(cursor+2)).1,None); // positive probe excludes endpoint
        assert_eq!(p.sample_scans,2);
        assert_eq!(p.sample_stats(1,cursor+2,Some(cursor+2)).0.interval,Some((0,cursor+2))); // cursor fallback includes endpoint
        assert_eq!(p.sample_scans,2);
        p.fill_page(island,30,&[9;4],102); // disjoint replacement, not merged hole
        assert_eq!(p.sample_stats(1,cursor,probe).1,None);
        assert_eq!(p.sample_scans,3);
        p.evict(foreign);
        assert_eq!(p.sample_stats(1,cursor,probe).0.allocated_bytes,3*PAGE as u64);
        assert_eq!(p.sample_scans,4);
        p.cursors.entry(1).or_default().recoverable=true;
        assert!(p.sample_stats(1,cursor,probe).0.range_verified);
        assert_eq!(p.sample_scans,4);
        assert_eq!(p.sample_stats(2,cursor,probe).0.source_valid_bytes,0);
        assert_eq!(p.sample_scans,5);
        // The actual drop path changes global counts even for another route.
        add(&mut p,2,0,0,1);
        let before_drop=p.sample_stats(1,cursor,probe);
        assert_eq!(before_drop.0.allocated_bytes,4*PAGE as u64);
        p.remove_source(2);
        assert_eq!(p.sample_stats(1,cursor,probe).0.allocated_bytes,3*PAGE as u64);
        assert_eq!(p.sample_scans,7);
        p.remove_source(1);
        assert_eq!(p.sample_stats(1,cursor,probe).0.source_allocated_bytes,0);
        assert_eq!(p.sample_scans,8);
    }

    #[test]
    fn superseded_reader_cannot_move_cursor_or_clear_new_pin() {
        let cache = ByteCache::new();
        cache.begin_read(1, 0);
        assert!(cache.range_verified(1, 100));
        cache.begin_read(2, 1000);
        assert!(cache.range_verified(2, 1000));
        cache.range_delivered(1, 150);
        assert!(!cache.deliver_and_demand(1, 200, true));
        cache.range_finished(1);
        cache.begin_read(1, 0);
        assert!(!cache.sequential_demand(1, 500));
        assert!(!cache.range_verified(1, 0));
        let p = pool().0.lock().unwrap();
        let cursor = p.cursors.get(&cache.id).unwrap();
        assert_eq!(cursor.delivered, 1000);
        assert_eq!(cursor.range_pin, Some((2, 1000)));
        assert_eq!(cache.cursor.load(Ordering::Relaxed), 1000);
    }

    #[test]
    fn media_probe_samples_distinct_retained_island_not_socket_cursor(){
        let cache=ByteCache::new();let stop=AtomicBool::new(false);
        let remote=3*PAGE as u64+20;
        assert!(cache.write_sequential(10,&[1;40],&stop));
        assert!(cache.write_sequential(remote,&[2;60],&stop));
        cache.begin_read(1,remote+10);
        let sample=|at|{
            let deadline=std::time::Instant::now()+std::time::Duration::from_secs(1);
            loop{if let Some(value)=cache.stats_with_probe(Some(at)){break value}
                assert!(std::time::Instant::now()<deadline);std::thread::yield_now();}
        };
        let (stats,packet)=sample(10);
        assert_eq!(stats.interval,Some((remote,remote+60)));
        assert_eq!(packet,Some((10,50)));
        // Media offsets require a positive byte hit, not the transport
        // cursor's useful exclusive-end fallback.
        assert_eq!(sample(50).1,None);assert_eq!(sample(remote+60).1,None);
        assert_eq!(sample(remote+59).1,stats.interval);
    }

    #[test]
    fn delivered_cursor_and_sequential_demand_are_independent() {
        let cache = ByteCache::new();
        cache.begin_read(1, 0);
        cache.sequential_waiting(1, 10);
        assert!(cache.deliver_and_demand(1, 20, true));
        assert!(cache.deliver_and_demand(1, 1000, false));
        {
            let p = pool().0.lock().unwrap();
            let c = p.cursors.get(&cache.id).unwrap();
            assert_eq!(c.delivered, 1000);
            assert_eq!(c.sequential, 20);
            assert_eq!(c.sequential_waiting, None);
        }
        cache.begin_read(2, 0);
        cache.sequential_waiting(2, 30);
        assert!(!cache.deliver_and_demand(1, 2000, true));
        let p = pool().0.lock().unwrap();
        let c = p.cursors.get(&cache.id).unwrap();
        assert_eq!(c.delivered, 0);
        assert_eq!(c.sequential, 20);
        assert_eq!(c.sequential_waiting, Some(30));
    }

    #[test]
    fn sequential_grant_follows_rewound_reader_and_bounds_sparse_origin() {
        let cache = ByteCache::new();
        let mib = 1024 * 1024;
        let future = 96 * mib;
        cache.begin_read(1, 0);
        assert!(cache.deliver_and_demand(1, 40 * mib, true));
        assert_eq!(cache.sequential_limit(40 * mib, future), 136 * mib);
        cache.begin_read(2, 16 * mib);
        assert_eq!(cache.sequential_limit(40 * mib, future), 112 * mib);
        assert!(cache.deliver_and_demand(2, 20 * mib, false));
        assert_eq!(cache.sequential_limit(40 * mib, future), 116 * mib);
        cache.begin_read(3, 100 * mib);
        assert_eq!(cache.sequential_limit(40 * mib, future), 41 * mib);
        // Forward-only consumption explicitly increases the grant when
        // requesting an uncached byte, never for a distant sparse range.
        assert!(cache.sequential_demand(3, 100 * mib));
        assert_eq!(cache.sequential_limit(100 * mib, future), 196 * mib);
    }

    #[test]
    fn selected_queue_can_reclaim_parked_nonresumable_bytes_without_silent_resume() {
        let mut p=Pool{pages:Vec::new(),index:HashMap::new(),cursors:HashMap::new(),limit:2,tick:0,active_playback:None,coverage_revision:0,sample:None,sample_scans:0};
        let page_for=|p:&mut Pool,id:u64| {
            let slot=p.free_slot();let key=(id,0);
            p.pages[slot]=Some(Page{key,data:Box::new([0;PAGE]),start:0,end:PAGE,touched:id});
            p.index.insert(key,slot);slot
        };
        assert!(!p.select_playback(Some(1)));
        let old=page_for(&mut p,1);
        assert!(!p.select_playback(Some(2)));
        let current=page_for(&mut p,2);
        assert!(p.cursors[&1].parked&&!p.cursors[&1].reclaimed);
        assert_eq!(p.eviction_rank(p.pages[old].as_ref().unwrap()),0);
        assert_eq!(p.eviction_rank(p.pages[current].as_ref().unwrap()),3);
        assert_eq!(p.victim(),Some(old));
        p.evict(old);
        assert!(p.cursors[&1].reclaimed);
        assert!(!p.cursors[&2].reclaimed);
        assert!(p.select_playback(Some(1))); // explicit restart, not fake resume
        assert!(!p.select_playback(Some(3)));
        let slot=page_for(&mut p,3);
        p.cursors.get_mut(&3).unwrap().recoverable=true;
        p.select_playback(Some(2));
        p.evict(slot);
        assert!(!p.cursors[&3].reclaimed); // verified range can refill
    }

    #[test]
    fn range_refusal_is_sticky_without_discarding_current_bytes() {
        let cache=ByteCache::new();
        let stop=AtomicBool::new(false);
        cache.begin_read(1,0);
        assert!(cache.range_verified(1,0));
        assert!(cache.write_sequential(0,b"old",&stop));
        cache.range_unavailable();
        assert!(!cache.reclaimed());
        // A later primary continuation or an already accepted range can
        // still deliver identified bytes, but cannot reopen cold seeks
        // forbidden by the endpoint's permanent refusal flag.
        cache.range_recovered();
        assert!(cache.range_verified(1,0));
        let mut bytes=[0;3];
        assert_eq!(cache.read(0,&mut bytes),3);
        assert_eq!(&bytes,b"old");
        let pool=pool().0.lock().unwrap();
        let cursor=&pool.cursors[&cache.id()];
        assert!(cursor.range_disabled&&!cursor.recoverable&&!cursor.reclaimed);
        assert_eq!(cursor.range_pin,Some((1,0)));
    }

    #[test]
    #[ignore = "run with MYVID_COMPRESSED_CACHE_MIB=16 and one test thread"]
    fn parked_verified_writer_wakes_on_generation_change_and_stop_then_refills() {
        use std::{
            sync::{mpsc, Arc},
            time::Duration,
        };
        let old = Arc::new(ByteCache::new());
        let selected = ByteCache::new();
        let stop = Arc::new(AtomicBool::new(false));
        let generation = Arc::new(AtomicU64::new(1));
        let limit = {
            let p = pool().0.lock().unwrap();
            assert_eq!(p.limit * PAGE, 16 * 1024 * 1024);
            assert!(p.index.is_empty(), "run this focused case in its own process");
            p.limit
        };
        assert!(!ByteCache::select_playback(Some(&old)).0);
        old.begin_read(1, 0);
        assert!(old.range_verified(1, 0));
        assert!(old.write_sequential(0, &[7; PAGE], &stop));

        assert!(!ByteCache::select_playback(Some(&selected)).0);
        let page = [3; PAGE];
        for i in 0..limit {
            assert!(selected.write_sequential((i * PAGE) as u64, &page, &stop));
        }
        assert!(!old.has_byte(0), "selected route must reclaim parked bytes");
        assert!(!old.reclaimed(), "verified old route may refill a reclaimed byte");

        // Like a validated sparse curl callback, a parked writer must
        // not evict the active route. Its full-pool wait must wake upon
        // either seek-generation supersession or endpoint cancellation.
        for cancel_generation in [true, false] {
            let expected = generation.load(Ordering::Acquire);
            let (entered_tx, entered_rx) = mpsc::channel();
            let (done_tx, done_rx) = mpsc::channel();
            let writer = {
                let old = old.clone();
                let stop = stop.clone();
                let generation = generation.clone();
                std::thread::spawn(move || {
                    let first = AtomicBool::new(true);
                    let result = old.write_while(17 * PAGE as u64, &[5; PAGE], || {
                        if first.swap(false, Ordering::AcqRel) {
                            entered_tx.send(()).unwrap();
                        }
                        !stop.load(Ordering::Acquire)
                            && generation.load(Ordering::Acquire) == expected
                    });
                    done_tx.send(result).unwrap();
                })
            };
            entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            // The predicate ran under the pool lock. Acquiring it now
            // fences admission and confirms the write entered its wait.
            {
                let p = pool().0.lock().unwrap();
                assert_eq!(p.index.len(), limit);
                assert!(!p.index.contains_key(&(old.id(), 17 * PAGE as u64)));
            }
            assert!(done_rx.recv_timeout(Duration::from_millis(30)).is_err());
            if cancel_generation {
                generation.fetch_add(1, Ordering::AcqRel);
                old.begin_read(expected + 1, 0);
            } else {
                stop.store(true, Ordering::Release);
                old.wake_waiters();
            }
            assert!(!done_rx.recv_timeout(Duration::from_secs(2)).unwrap());
            writer.join().unwrap();
        }
        stop.store(false, Ordering::Release);
        assert!(!ByteCache::select_playback(Some(&old)).0);
        assert!(old.write_sequential(0, &[9; PAGE], &stop));
        let mut readback = [0; PAGE];
        assert_eq!(old.read(0, &mut readback), PAGE);
        assert_eq!(readback, [9; PAGE]);
        assert!(!old.reclaimed());
        ByteCache::select_playback(None);
    }

    #[test]
    fn reserve_only_admits_waiting_readers_and_releases_consumed_pages() {
        let mut p = Pool {
            pages: Vec::new(),
            index: HashMap::new(),
            cursors: HashMap::new(),
            limit: 2,
            tick: 0,
            active_playback: None,coverage_revision:0,sample:None,sample_scans:0,
        };
        for id in 1..=3 {
            p.cursors.insert(id, Cursor::default());
        }
        for id in 1..=2 {
            let i = p.free_slot();
            let key = (id, 0);
            p.pages[i] = Some(Page {
                key,
                data: Box::new([0; PAGE]),
                start: 0,
                end: PAGE,
                touched: id,
            });
            p.index.insert(key, i);
        }
        assert!(p.victim().is_none());
        assert!(!p.needs_reserve(3, 0));
        p.cursors.get_mut(&3).unwrap().sequential_waiting = Some(0);
        assert!(p.needs_reserve(3, 0));
        assert!(!p.needs_reserve(3, 4 * PAGE as u64));
        let i = p.free_slot();
        let key = (3, 0);
        p.pages[i] = Some(Page {
            key,
            data: Box::new([0; PAGE]),
            start: 0,
            end: PAGE,
            touched: 3,
        });
        p.index.insert(key, i);
        p.trim_reserve();
        assert_eq!(p.index.len(), 3);
        p.cursors.get_mut(&3).unwrap().sequential = PAGE as u64;
        p.trim_reserve();
        assert_eq!(p.index.len(), 2);
        assert!(p.index.contains_key(&(1, 0)) && p.index.contains_key(&(2, 0)));
    }
}
