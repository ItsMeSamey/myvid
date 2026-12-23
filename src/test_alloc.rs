use std::{alloc::{GlobalAlloc, Layout, System}, cell::Cell};

// Counts only the measuring thread, leaving parallel test actors alone.
// Never included in production staticlib.
thread_local! {
    static COUNTS:Cell<Option<[usize;3]>>=const{Cell::new(None)};
}
struct Counter;
fn count(i: usize) {
    let _ = COUNTS.try_with(|c| {
        if let Some(mut v) = c.get() {
            v[i] += 1;
            c.set(Some(v))
        }
    });
}
unsafe impl GlobalAlloc for Counter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        count(0);
        p
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc_zeroed(layout) };
        count(0);
        p
    }
    unsafe fn realloc(&self, p: *mut u8, layout: Layout, n: usize) -> *mut u8 {
        let p = unsafe { System.realloc(p, layout, n) };
        count(1);
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        count(2);
        unsafe { System.dealloc(p, layout) }
    }
}
#[global_allocator]
static ALLOCATOR: Counter = Counter;
pub(crate) fn measure(f: impl FnOnce()) -> [usize; 3] {
    begin();
    f();
    end()
}

fn begin() { COUNTS.with(|c| { assert!(c.replace(Some([0; 3])).is_none()); }); }
fn end() -> [usize; 3] { COUNTS.with(|c| c.replace(None).unwrap()) }

#[derive(Clone, Copy, Default)]
struct Phase {
    calls: [usize; 3],
    ns: u128,
    cpu_ns: u64,
}
// Linux benchmark, test-only. THREAD_CPUTIME_ID excludes descheduling and
// time spent blocked on the reader lock, unlike the wall-time receipt.
fn cpu_ns() -> u64 {
    #[repr(C)]
    struct Timespec { sec: std::ffi::c_long, nsec: std::ffi::c_long }
    unsafe extern "C" { fn clock_gettime(clock: std::ffi::c_int, time: *mut Timespec) -> std::ffi::c_int; }
    let mut ts=Timespec{sec:0,nsec:0};
    assert_eq!(unsafe { clock_gettime(3,&mut ts) },0);
    ts.sec as u64*1_000_000_000+ts.nsec as u64
}
impl Phase {
    fn finish(start: std::time::Instant,start_cpu:u64) -> Self {
        let elapsed = start.elapsed().as_nanos();
        Self { calls: end(), ns: elapsed, cpu_ns:cpu_ns().saturating_sub(start_cpu) }
    }
    fn add(&mut self, other: Self) {
        for (sum, count) in self.calls.iter_mut().zip(other.calls) { *sum += count; }
        self.ns += other.ns;
        self.cpu_ns += other.cpu_ns;
    }
}

/// Test-only actor-side measurements. Production builds have no probe branch
/// or allocator wrapper. All other threads and non-publication work excluded.
pub(crate) struct ProducerProbe {
    start: std::time::Instant,
    start_cpu:u64,
    cpu_samples: Vec<u64>,
    wall_samples: Vec<u128>,
    current: [Phase; 3],
    totals: [Phase; 3],
    samples: usize,
    property_count: usize,
    cache_kind: &'static str,
}
impl ProducerProbe {
    pub(crate) fn new() -> Option<Self> {
        std::env::var_os("MYVID_TEST_SNAPSHOT_PRODUCER").map(|_| Self {
            start: std::time::Instant::now(),
            start_cpu:0,cpu_samples:Vec::with_capacity(256),wall_samples:Vec::with_capacity(256),
            current: [Phase::default(); 3],
            totals: [Phase::default(); 3],
            samples: 0,
            property_count: 0,
            cache_kind: "local",
        })
    }
    pub(crate) fn begin(&mut self) {
        self.start = std::time::Instant::now();
        self.start_cpu=cpu_ns();
        begin();
    }
    pub(crate) fn checkpoint(&mut self, phase: usize) {
        self.current[phase] = Phase::finish(self.start,self.start_cpu);
        self.begin();
    }
    pub(crate) fn finish(&mut self, active: bool, count: usize, ram: bool) {
        self.current[2] = Phase::finish(self.start,self.start_cpu);
        if active {
            self.samples += 1;
            self.property_count += count;
            if ram { self.cache_kind = "ram"; }
            for (total, sample) in self.totals.iter_mut().zip(self.current) { total.add(sample); }
            self.cpu_samples.push(self.current.iter().map(|p|p.cpu_ns).sum());
            self.wall_samples.push(self.current.iter().map(|p|p.ns).sum());
        }
    }
    pub(crate) fn report(mut self) {
        self.cpu_samples.sort_unstable();self.wall_samples.sort_unstable();
        let percentile=|n:usize| (self.samples*n).div_ceil(100).saturating_sub(1);
        let cpu=[self.cpu_samples.get(percentile(50)).copied().unwrap_or(0),self.cpu_samples.get(percentile(95)).copied().unwrap_or(0)];
        let wall=[self.wall_samples.get(percentile(50)).copied().unwrap_or(0),self.wall_samples.get(percentile(95)).copied().unwrap_or(0)];
        eprintln!("SNAPSHOT_PRODUCER {{\"source\":\"{}\",\"samples\":{},\"properties\":{},\"snapshot\":{:?},\"cache\":{:?},\"swap_retire\":{:?},\"ns\":{:?},\"cpu_ns\":{:?},\"cpu_p50_p95_ns\":{:?},\"wall_p50_p95_ns\":{:?}}}",
            self.cache_kind,self.samples,self.property_count,self.totals[0].calls,self.totals[1].calls,self.totals[2].calls,
            self.totals.map(|p|p.ns),self.totals.map(|p|p.cpu_ns),cpu,wall);
    }
}
