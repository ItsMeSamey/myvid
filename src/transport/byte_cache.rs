use std::{
    collections::{BinaryHeap, HashMap},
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
    vacancy_floor: usize,
    index: HashMap<Key, usize>,
    cursors: HashMap<u64, Cursor>,
    limit: usize,
    tick: u64,
    active_playback: Option<u64>,
    coverage_revision: u64,
    sample: Option<StatsMemo>,
    #[cfg(test)]
    sample_scans: usize,
    #[cfg(test)]
    eviction_checks: std::cell::Cell<usize>,
    #[cfg(test)]
    eviction_trace: Option<Vec<usize>>,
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
                pages: Vec::new(), vacancy_floor: 0,
                index: HashMap::new(),
                cursors: HashMap::new(),
                limit: mib * 1024 * 1024 / PAGE,
                tick: 0,
                active_playback: None,
                coverage_revision: 0,
                sample: None,
                #[cfg(test)]
                sample_scans: 0,
                #[cfg(test)]
                eviction_checks: std::cell::Cell::new(0),
                #[cfg(test)]
                eviction_trace: None,
            }),
            Condvar::new(),
        )
    })
}

impl Pool {
    // A read/touch or rewriting the same valid byte interval cannot alter
    // coverage telemetry. Invalidate only at actual ownership/extent
    // changes while the existing pool guard owns the mutation.
    fn coverage_changed(&mut self, source: u64) {
        self.coverage_revision = self.coverage_revision.wrapping_add(1);
        // A mutation on another source cannot change this source's extents
        // or byte counts. Only the pool-wide allocation depends on it.
        if let Some(sample) = self.sample.as_mut().filter(|sample| {
            self.coverage_revision != 0 && sample.key.source != source
        }) {
            sample.key.revision = self.coverage_revision;
            let stats = &mut sample.value.0;
            stats.allocated_bytes = self.index.len() as u64 * PAGE as u64;
            stats.reserve_bytes = stats.allocated_bytes.saturating_sub(stats.limit_bytes);
        } else {
            self.sample = None;
        }
    }

    fn install_page(&mut self, i:usize, page:Page) {
        let key=page.key;
        self.pages[i]=Some(page);
        self.index.insert(key,i);
        self.coverage_changed(key.0);
    }

    fn remove_source(&mut self, id:u64) {
        self.cursors.remove(&id);
        if self.active_playback==Some(id){self.active_playback=None;}
        let before=self.index.len();
        self.index.retain(|(source,_),i|{
            if *source==id { self.pages[*i]=None; false } else {true}
        });
        if self.index.len() != before {
            // Keep live slot indices stable. Dropping the empty tail lets the
            // next stream append pages without rescanning its growing prefix.
            while self.pages.last().is_some_and(Option::is_none) {
                self.pages.pop();
            }
            // Removing a source can create a hole before the previous lower bound.
            self.vacancy_floor=0;
            self.coverage_changed(id);
        }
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
            let source = page.key.0;
            self.coverage_changed(source);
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
        self.rank_with_cursor(page, self.cursors.get(&page.key.0))
    }

    fn rank_with_cursor(&self, page: &Page, cursor: Option<&Cursor>) -> u8 {
        #[cfg(test)]
        self.eviction_checks.set(self.eviction_checks.get()+1);
        let Some(cursor) = cursor else {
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

    fn candidates(&self) -> impl Iterator<Item = (u8, u64, usize)> + '_ {
        // Adjacent pages usually share a source. Its cursor is stable under the pool lock.
        let mut last = None;
        let mut cursor = None;
        self.pages.iter().enumerate().filter_map(move |(i, slot)| {
            let page = slot.as_ref()?;
            if last != Some(page.key.0) {
                last = Some(page.key.0);
                cursor = self.cursors.get(&page.key.0);
            }
            let rank = self.rank_with_cursor(page, cursor);
            (rank < 3).then_some((rank, page.touched, i))
        })
    }

    fn victim(&self) -> Option<usize> {
        self.candidates().min().map(|(_, _, i)| i)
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
        #[cfg(test)]
        if let Some(trace)=&mut self.eviction_trace {trace.push(i);}
        let page=self.pages[i].take().unwrap();
        self.vacancy_floor=self.vacancy_floor.min(i);
        self.index.remove(&page.key);
        self.coverage_changed(page.key.0);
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
            // All lower slots were occupied at the last search, unless a
            // preceding removal lowered the bound. Leave the found slot in
            // range until it is actually filled.
            let i=self.vacancy_floor+self.pages[self.vacancy_floor..].iter().position(Option::is_none).unwrap();
            self.vacancy_floor=i;
            return i;
        }
        let i = self.pages.len();
        self.pages.push(None);
        i
    }

    fn trim_reserve(&mut self) {
        let excess=self.index.len().saturating_sub(self.limit);
        if excess<=1 {
            // Ordinary single-page retirement stays allocation-free.
            if excess==1 {
                if let Some(i)=self.victim(){self.evict(i);}
            }
            return;
        }
        // A pin release can make many reserve pages eligible at once.
        // Rank/touch are stable throughout this locked operation: evict
        // only marks loss/reclamation on an already-parked rank-zero
        // source. Choose exactly the old repeated minima in one scan.
        // The heap is bounded by the existing reserve excess (normally
        // at most RESERVE_PAGES), and is never allocated if all are pinned.
        let mut chosen:Option<BinaryHeap<(u8,u64,usize)>>=None;
        for key in self.candidates() {
            let heap=chosen.get_or_insert_with(||BinaryHeap::with_capacity(excess));
            if heap.len()<excess {heap.push(key);}
            else if let Some(mut worst)=heap.peek_mut() {
                if key<*worst {*worst=key;}
            }
        }
        if let Some(heap)=chosen {
            for (_,_,i) in heap.into_sorted_vec() {self.evict(i);}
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
        // A warm speculative relay may deliver cached bytes before its
        // first 206 arrives. The same reader must not rewind the cursor or
        // pin on delayed verification; begin_read resets a new generation.
        let offset = offset.max(cursor.delivered);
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
        let mut p=Pool{pages:Vec::new(), vacancy_floor: 0,index:HashMap::new(),cursors:HashMap::new(),limit:8,
            tick:0,active_playback:None,coverage_revision:0,sample:None,sample_scans:0,eviction_checks:std::cell::Cell::new(0),eviction_trace:None};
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
    fn source_drop_trims_only_vacant_trailing_slots() {
        let mut p = moving_fixture();
        p.remove_source(2);
        assert_eq!(p.pages.len(), p.index.len());
        assert_eq!(p.free_slot(), 3);
        p.install_page(3, Page {
            key: (3, 0), data: Box::new([0; PAGE]), start: 0, end: 1, touched: 0,
        });
        p.remove_source(1);
        assert_eq!(p.index[&(3, 0)], 3);
        assert_eq!(p.free_slot(), 0);
        p.remove_source(3);
        assert!(p.pages.is_empty());
        assert_eq!(p.free_slot(), 0);
    }

    #[test]
    fn vacancy_search_rewinds_after_eviction_and_source_removal() {
        let mut p = moving_fixture();
        // Refill progressively later holes, then evict an earlier slot.
        for (old, source) in [(1, 11), (2, 12), (0, 13)] {
            p.evict(old);
            let expected = p.pages.iter().position(Option::is_none).unwrap();
            assert_eq!(p.free_slot(), expected);
            assert_eq!(p.free_slot(), expected);
            p.install_page(expected, Page {
                key: (source, 0), data: Box::new([source as u8; PAGE]),
                start: 0, end: PAGE, touched: source,
            });
        }
        // Source removal may create an earlier hole or trim the tail.
        p.remove_source(11);
        p.remove_source(2);
        for source in 20..24 {
            let expected = p.pages.iter().position(Option::is_none).unwrap_or(p.pages.len());
            assert_eq!(p.free_slot(), expected);
            p.install_page(expected, Page {
                key: (source, 0), data: Box::new([source as u8; PAGE]),
                start: 0, end: PAGE, touched: source,
            });
        }
        assert_eq!(p.pages.len(), p.index.len());
        for (key, &slot) in &p.index {
            assert_eq!(p.pages[slot].as_ref().unwrap().key, *key);
        }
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
        assert_eq!(p.sample_scans,5);
        // Revision wrap never resurrects a prior memo.
        for pool in [&mut p,&mut previous] {
            pool.coverage_revision=u64::MAX;
            pool.coverage_changed(2);
            assert!(pool.sample.is_none());
            assert_eq!(pool.coverage_revision,0);
        }
        check(&mut p,&mut previous,1,page,Some(island+20));
        assert_eq!(p.sample_scans,6);
        for pool in [&mut p,&mut previous] {
            pool.remove_source(1);
        }
        check(&mut p,&mut previous,1,0,Some(island));
        assert_eq!(p.sample_scans,7);
    }

    #[test]
    fn stable_sample_avoids_all_page_and_interval_walks_until_exact_change() {
        let mut p=Pool{pages:Vec::new(), vacancy_floor: 0,index:HashMap::new(),cursors:HashMap::new(),limit:8,
            tick:0,active_playback:None,coverage_revision:0,sample:None,sample_scans:0,eviction_checks:std::cell::Cell::new(0),eviction_trace:None};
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
        assert_eq!(p.sample_scans,3);
        p.cursors.entry(1).or_default().recoverable=true;
        assert!(p.sample_stats(1,cursor,probe).0.range_verified);
        assert_eq!(p.sample_scans,3);
        assert_eq!(p.sample_stats(2,cursor,probe).0.source_valid_bytes,0);
        assert_eq!(p.sample_scans,4);
        // The actual drop path changes global counts even for another route.
        add(&mut p,2,0,0,1);
        let before_drop=p.sample_stats(1,cursor,probe);
        assert_eq!(before_drop.0.allocated_bytes,4*PAGE as u64);
        p.remove_source(2);
        assert_eq!(p.sample_stats(1,cursor,probe).0.allocated_bytes,3*PAGE as u64);
        assert_eq!(p.sample_scans,5);
        p.remove_source(1);
        assert_eq!(p.sample_stats(1,cursor,probe).0.source_allocated_bytes,0);
        assert_eq!(p.sample_scans,6);
    }

    #[test]
    fn foreign_changes_preserve_source_sample_and_exact_reserve_accounting() {
        let mut p = moving_fixture();
        let mut reference = moving_fixture();
        let bytes = PAGE as u64;
        let id = 1;
        let mut seed = 0x551acfeu32;
        for step in 0..512u64 {
            seed ^= seed << 13; seed ^= seed >> 17; seed ^= seed << 5;
            let source = 1 + u64::from(seed % 3);
            let base = u64::from((seed >> 8) % 6) * bytes;
            for pool in [&mut p, &mut reference] {
                match (seed >> 20) % 5 {
                    0 => {
                        if !pool.index.contains_key(&(source, base)) {
                            let slot = pool.free_slot();
                            pool.install_page(slot, Page {
                                key: (source, base), data: Box::new([0; PAGE]),
                                start: 0, end: 1, touched: step,
                            });
                        }
                    }
                    1 => if let Some(&slot) = pool.index.get(&(source, base)) {
                        let at = (seed as usize >> 24) % 16;
                        pool.fill_page(slot, at, &[7; 3], step);
                    },
                    2 => if let Some(&slot) = pool.index.get(&(source, base)) {
                        pool.evict(slot);
                    },
                    3 => pool.remove_source(source),
                    _ => pool.cursors.entry(source).or_default().recoverable = seed & 8 != 0,
                }
            }
            let sample_id = if step % 8 == 0 { source } else { id };
            let cursor = u64::from(seed % 7) * bytes + u64::from((seed >> 16) % 18);
            let probe = (step % 3 != 0).then_some(base + u64::from(seed % 20));
            // Force the independent full-scan reference after every mutation,
            // even when the exact cursor/probe key repeats.
            reference.sample = None;
            assert_eq!(p.sample_stats(sample_id, cursor, probe),
                previous_sample_stats(&mut reference, sample_id, cursor, probe),
                "source {sample_id}, step {step}");
        }
        // Explicit reserve-tier allocation/removal, including a foreign fill
        // with no change in global allocation.
        let mut p = moving_fixture();
        p.limit = p.index.len();
        let first = p.sample_stats(id, 0, Some(bytes));
        let i = p.free_slot();
        p.install_page(i, Page { key: (3, 0), data: Box::new([0; PAGE]), start: 0, end: 1, touched: 0 });
        let grown = p.sample_stats(id, 0, Some(bytes));
        assert_eq!(grown.0.reserve_bytes, bytes);
        assert_eq!(grown.0.source_valid_bytes, first.0.source_valid_bytes);
        assert_eq!(grown.1, first.1);
        p.fill_page(i, 4, &[1, 2], 1);
        assert_eq!(p.sample_stats(id, 0, Some(bytes)), grown);
        p.remove_source(3);
        assert_eq!(p.sample_stats(id, 0, Some(bytes)), first);
        assert_eq!(p.sample_scans, 1);
    }

    // Keep the reference scan independent of cursor reuse and candidate ordering.
    fn previous_trim(p:&mut Pool){
        while p.index.len()>p.limit {
            let victim = p.pages.iter().enumerate().filter_map(|(i, slot)| {
                let page = slot.as_ref()?;
                let rank = p.eviction_rank(page);
                (rank < 3).then_some((i, rank, page.touched))
            }).min_by_key(|(_, rank, touched)| (*rank, *touched));
            let Some((i, _, _)) = victim else {break};
            p.evict(i);
        }
    }

    #[derive(Debug,PartialEq,Eq)]
    struct ReserveReceipt {
        trace:Vec<usize>,
        pages:Vec<(usize,Key,usize,usize,u64,Vec<u8>)>,
        index:Vec<(Key,usize)>,
        cursors:Vec<(u64,u64,u64,u64,bool,bool,bool,Option<(u64,u64)>,Option<u64>,bool,bool,bool)>,
        revision:u64,
        memo_invalidated:bool,
    }
    fn reserve_receipt(p:Pool)->ReserveReceipt{
        let pages=p.pages.iter().enumerate().filter_map(|(i,s)|s.as_ref().map(|page|
            (i,page.key,page.start,page.end,page.touched,page.data[page.start..page.end].to_vec()))).collect();
        let mut index=p.index.into_iter().collect::<Vec<_>>();index.sort_unstable();
        let mut cursors=p.cursors.into_iter().map(|(id,c)|
            (id,c.generation,c.delivered,c.sequential,c.recoverable,c.range_disabled,c.archive_stream,
             c.range_pin,c.sequential_waiting,c.parked,c.parked_loss,c.reclaimed)).collect::<Vec<_>>();
        cursors.sort_unstable();
        ReserveReceipt{trace:p.eviction_trace.unwrap(),pages,index,cursors,
            revision:p.coverage_revision,memo_invalidated:p.sample.is_none()}
    }
    fn reserve_fixture(limit:usize,excess:usize,eligible:Option<usize>)->Pool{
        let mut p=Pool{pages:Vec::new(), vacancy_floor: 0,index:HashMap::new(),cursors:HashMap::new(),limit,
            tick:0,active_playback:Some(7),coverage_revision:0,sample:None,sample_scans:0,
            eviction_checks:std::cell::Cell::new(0),eviction_trace:Some(Vec::new())};
        p.cursors.insert(1,Cursor{generation:5,parked:true,..Cursor::default()});
        p.cursors.insert(2,Cursor{generation:6,parked:true,recoverable:true,..Cursor::default()});
        p.cursors.insert(3,Cursor{generation:7,archive_stream:true,sequential:(limit/2*PAGE) as u64,..Cursor::default()});
        p.cursors.insert(4,Cursor{generation:8,recoverable:true,delivered:(limit/3*PAGE) as u64,..Cursor::default()});
        p.cursors.insert(5,Cursor{generation:9,recoverable:true,range_pin:Some((9,0)),..Cursor::default()});
        // All later bytes are protected by active forward-only policy.
        p.cursors.insert(7,Cursor{generation:11,range_pin:Some((11,0)),sequential_waiting:Some(0),..Cursor::default()});
        for i in 0..limit+excess{
            let id=match eligible{
                Some(n) if i<n=>if i%2==0{1}else{2},
                Some(_)=>7,
                None=>[1,2,3,4,5,6,7][i%7],
            };
            let mut data=Box::new([0;PAGE]);
            let start=i%9;let end=start+15;
            for (j,b) in data[start..end].iter_mut().enumerate(){*b=(i.wrapping_mul(13)+j) as u8;}
            let key=(id,(i*PAGE) as u64);
            let slot=p.free_slot();assert_eq!(slot,i);
            p.install_page(slot,Page{key,data,start,end,touched:((i%17)/2) as u64});
        }
        p.sample_stats(1,0,None);
        p.eviction_checks.set(0);
        p
    }
    #[test]
    fn eviction_reuses_cursor_but_ranks_each_page_across_holes() {
        let mut p = reserve_fixture(6, 0, Some(0));
        p.evict(1);
        p.cursors.insert(7, Cursor {
            archive_stream: true, sequential: (3 * PAGE) as u64, ..Cursor::default()
        });
        assert_eq!(p.candidates().collect::<Vec<_>>(), [(0, 0, 0), (0, 1, 2)]);
        p.cursors.get_mut(&7).unwrap().sequential = 0;
        assert_eq!(p.victim(), None);
    }

    fn compare_reserve(limit:usize,excess:usize,eligible:Option<usize>,removed:usize,expected_scans:(usize,usize)){
        let run=|old:bool|{
            let mut p=reserve_fixture(limit,excess,eligible);
            let started=std::time::Instant::now();
            if old{previous_trim(&mut p);}else{p.trim_reserve();}
            let elapsed=started.elapsed();let scans=p.eviction_checks.get();
            (reserve_receipt(p),scans,elapsed)
        };
        // Sequential pools, never two full payload pools at once.
        let (old,old_checks,old_time)=run(true);
        let (new,new_checks,new_time)=run(false);
        assert_eq!(old,new);
        assert_eq!(new.trace.len(),removed);
        assert_eq!(new.pages.len(),limit+excess-removed);
        assert_eq!(new.memo_invalidated,removed!=0);
        assert_eq!((old_checks,new_checks),expected_scans);
        eprintln!("reserve trim limit={limit} excess={excess} removed={removed} old_checks={old_checks} new_checks={new_checks} old={old_time:?} new={new_time:?}");
    }
    #[test]
    fn reserve_batch_preserves_exact_128_page_victim_sequence_and_content(){
        // Full process maximum 128MiB, plus 128 emergency pages.
        let limit=128*1024*1024/PAGE;
        let excess=RESERVE_PAGES;
        let old_checks=(0..excess).map(|i|limit+excess-i).sum();
        compare_reserve(limit,excess,None,excess,(old_checks,limit+excess));
    }
    #[test]
    fn reserve_batch_partial_all_pinned_and_single_page_match_previous(){
        // Three permitted victims; every remaining page still pinned.
        compare_reserve(16,8,Some(3),3,(24+23+22+21,24));
        // No eligible page: one scan, no change to the original memo/owner.
        compare_reserve(16,4,Some(0),0,(20,20));
        // Single page remains the original allocation-free path.
        compare_reserve(16,1,Some(2),1,(17,17));
        // No reserve: no eviction work at all.
        compare_reserve(16,0,Some(3),0,(0,0));
        // Low configured limit, full emergency burst, exact ties.
        let limit=16*1024*1024/PAGE;let excess=RESERVE_PAGES;
        let old_checks=(0..excess).map(|i|limit+excess-i).sum();
        compare_reserve(limit,excess,None,excess,(old_checks,limit+excess));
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
    fn delayed_same_generation_range_verification_preserves_delivered_cursor() {
        let cache=ByteCache::new();
        let receipt=|generation,delivered,pin| {
            let actual={
                let p=pool().0.lock().unwrap();
                let c=p.cursors.get(&cache.id).unwrap();
                (c.generation,c.delivered,c.range_pin)
            };
            assert_eq!(actual,(generation,delivered,pin));
            assert_eq!(cache.cursor.load(Ordering::Relaxed),delivered);
        };
        // A finite warm read can finish before its speculative 206 headers.
        cache.begin_read(1,100);
        cache.range_delivered(1,104);
        assert!(cache.range_verified(1,100));
        receipt(1,104,Some((1,104)));
        // A true forward admission within this reader still advances.
        assert!(cache.range_verified(1,128));
        receipt(1,128,Some((1,128)));
        cache.range_delivered(1,160);
        assert!(cache.range_verified(1,128));
        receipt(1,160,Some((1,160)));
        // A distinct backward seek resets the cursor and the old pin.
        cache.begin_read(2,20);
        receipt(2,20,None);
        assert!(cache.range_verified(2,20));
        receipt(2,20,Some((2,20)));
        assert!(!cache.range_verified(1,160));
        receipt(2,20,Some((2,20)));
        cache.range_finished(1);
        receipt(2,20,Some((2,20)));
        cache.range_finished(2);
        receipt(2,20,None);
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
        let mut p=Pool{pages:Vec::new(), vacancy_floor: 0,index:HashMap::new(),cursors:HashMap::new(),limit:2,tick:0,active_playback:None,coverage_revision:0,sample:None,sample_scans:0,eviction_checks:std::cell::Cell::new(0),eviction_trace:None};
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
            pages: Vec::new(), vacancy_floor: 0,
            index: HashMap::new(),
            cursors: HashMap::new(),
            limit: 2,
            tick: 0,
            active_playback: None,coverage_revision:0,sample:None,sample_scans:0,eviction_checks:std::cell::Cell::new(0),eviction_trace:None,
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
