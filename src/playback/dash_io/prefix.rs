//! Verified recovery of finite, already-admitted stateless HLS children.
//! libavformat's HTTP reconnect does not validate representation identity.
//! Reopen at most once, consume and hash the exact original delivered prefix
//! before returning any new bytes. No retained media copy or alternate
//! protocol/credential implementation; direct/native persistent HLS is not
//! wrapped here.
use super::{c_int, c_void, ffi, ffmpeg, ptr, CStr, CString, DashIo, IoClose, OnceLock, Ordering};

const MAX_PREFIX: i64 = 8 * 1024 * 1024;
const REPLAY_MICROS: i64 = 2_000_000;
const AVIO_BUFFER: c_int = 4096;

pub(super) struct ReplayOptions(*mut ffi::AVDictionary);
impl ReplayOptions {
    pub(super) unsafe fn capture(dict: *mut ffi::AVDictionary, url: &CStr) -> Option<Self> {
        // Never replay an opaque capability query, a byte-range/override
        // request, or a custom-header request. Ordinary first reads remain
        // supported; only an unprovable continuation is refused.
        if url.to_bytes().iter().any(|&b| b == b'?' || b == b'#')
            || [
                "http_proxy",
                "https_proxy",
                "all_proxy",
                "HTTP_PROXY",
                "HTTPS_PROXY",
                "ALL_PROXY",
            ]
            .iter()
            .any(|key| std::env::var_os(key).is_some_and(|v| !v.is_empty()))
        {
            return None;
        }
        for key in [
            c"offset",
            c"end_offset",
            c"headers",
            c"method",
            c"post_data",
            c"http_proxy",
            c"request_size",
            c"initial_request_size",
        ] {
            let entry = ffi::av_dict_get(dict, key.as_ptr(), ptr::null(), 0);
            if !entry.is_null() && !(*entry).value.is_null() {
                if key == c"post_data" {
                    return None;
                }
                let value = CStr::from_ptr((*entry).value).to_bytes();
                if value.is_empty()
                    || ((key == c"request_size" || key == c"initial_request_size") && value == b"0")
                    || (key == c"method" && value == b"GET")
                {
                    continue;
                }
                return None;
            }
        }
        let mut saved = Self(ptr::null_mut());
        if ffi::av_dict_copy(&mut saved.0, dict, 0) < 0 {
            return None;
        }
        Some(saved)
    }
    unsafe fn once(&self) -> Option<Self> {
        let mut out = Self(ptr::null_mut());
        if ffi::av_dict_copy(&mut out.0, self.0, 0) < 0 {
            return None;
        }
        // The replay itself is precisely one origin attempt. Keep the
        // original URL, whitelist, proxy and unrelated request options.
        for (key, value) in [
            (c"reconnect", c"0"),
            (c"reconnect_on_network_error", c"0"),
            (c"reconnect_on_http_error", c""),
            (c"reconnect_max_retries", c"0"),
            (c"max_redirects", c"0"),
        ] {
            if ffi::av_dict_set(&mut out.0, key.as_ptr(), value.as_ptr(), 0) < 0 {
                return None;
            }
        }
        Some(out)
    }
}
impl Drop for ReplayOptions {
    fn drop(&mut self) {
        unsafe { ffi::av_dict_free(&mut self.0) }
    }
}

struct Hash(*mut ffi::AVSHA);
impl Hash {
    unsafe fn new() -> Option<Self> {
        let h = Self(ffi::av_sha_alloc());
        if h.0.is_null() || ffi::av_sha_init(h.0, 256) != 0 {
            return None;
        }
        Some(h)
    }
    unsafe fn add(&mut self, data: *const u8, len: usize) {
        ffi::av_sha_update(self.0, data, len);
    }
    unsafe fn finalise(&mut self) -> [u8; 32] {
        let mut out = [0; 32];
        ffi::av_sha_final(self.0, out.as_mut_ptr());
        out
    }
}
impl Drop for Hash {
    fn drop(&mut self) {
        unsafe {
            ffi::av_free(self.0.cast());
        }
    }
}

struct Deadline<'a> {
    state: &'a DashIo,
    until: i64,
}
impl<'a> Deadline<'a> {
    fn start(state: &'a DashIo) -> Option<Self> {
        let until = unsafe { ffi::av_gettime_relative() }.saturating_add(REPLAY_MICROS);
        state
            .replay_deadline
            .compare_exchange(0, until, Ordering::AcqRel, Ordering::Acquire)
            .ok()?;
        Some(Self { state, until })
    }
    fn alive(&self) -> bool {
        (unsafe { ffi::av_gettime_relative() }) < self.until
    }
}
impl Drop for Deadline<'_> {
    fn drop(&mut self) {
        let _ = self.state.replay_deadline.compare_exchange(
            self.until,
            0,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }
}

struct Child {
    owner: *mut ffi::AVFormatContext,
    native: *mut ffi::AVIOContext,
    close: IoClose,
    state: *const DashIo,
    generation: u64,
    request: ReplayOptions,
    url: CString,
    flags: c_int,
    length: i64,
    frontier: i64,
    hash: Option<Hash>,
    attempted: bool,
    terminal: c_int,
}
impl Child {
    fn state(&self) -> &DashIo {
        unsafe { &*self.state }
    }
    fn current(&self) -> bool {
        self.state().hls_seek_generation.load(Ordering::Acquire) == self.generation
    }
    unsafe fn interrupted(&self) -> bool {
        let cb = (*self.owner).interrupt_callback;
        cb.callback.is_some_and(|f| f(cb.opaque) != 0)
    }
    unsafe fn failure(&mut self, error: c_int) -> c_int {
        if self.interrupted() {
            return ffmpeg::Error::Exit.into();
        }
        if !self.current() {
            return error;
        }
        self.terminal = error;
        let _ = self.state().hls_child_cut.compare_exchange(
            0,
            error,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        error
    }
    unsafe fn replay(&mut self, buffer: *mut u8, len: c_int) -> Result<(), c_int> {
        self.attempted = true;
        let original = self.state().original;
        let mut opts = self.request.once().ok_or_else(super::io_error)?;
        let Some(mut expected) = self.hash.take() else {
            return Err(super::io_error());
        };
        let digest = expected.finalise();
        drop(expected);
        let mut actual = Hash::new().ok_or_else(super::io_error)?;
        let state = &*self.state;
        let deadline = Deadline::start(state).ok_or_else(super::io_error)?;
        let mut fresh = NativeOwner {
            owner: self.owner,
            close: self.close,
            pb: ptr::null_mut(),
        };
        let result = original(
            self.owner,
            &mut fresh.pb,
            self.url.as_ptr(),
            self.flags,
            &mut opts.0,
        );
        if result < 0 || fresh.pb.is_null() || !deadline.alive() {
            return Err(super::io_error());
        }
        if !super::stateless_child_receipt(fresh.pb) {
            return Err(state.deny_admitted());
        }
        if !exact_location(fresh.pb, &self.url) || finite_length(fresh.pb) != self.length {
            return Err(ffmpeg::Error::InvalidData.into());
        }
        // Reuse the caller's destination as discard space. A negative
        // return exposes none of these bytes to the demuxer.
        let mut remaining = self.frontier;
        while remaining > 0 {
            if !deadline.alive() || !self.current() {
                return Err(super::io_error());
            }
            let got = ffi::avio_read_partial(fresh.pb, buffer, len.min(remaining as c_int));
            if got <= 0 || !deadline.alive() {
                return Err(super::io_error());
            }
            actual.add(buffer, got as usize);
            remaining -= i64::from(got);
        }
        if actual.finalise() != digest {
            return Err(ffmpeg::Error::InvalidData.into());
        }
        if !self.current() || !deadline.alive() {
            return Err(super::io_error());
        }
        // The native close may not use the caller's wrapper. Its owner
        // and original close callback are exact and remain live here.
        (self.close)(self.owner, self.native);
        self.native = std::mem::replace(&mut fresh.pb, ptr::null_mut());
        Ok(())
    }
}
impl Drop for Child {
    fn drop(&mut self) {
        if !self.native.is_null() {
            unsafe {
                (self.close)(self.owner, self.native);
            }
        }
    }
}
struct NativeOwner {
    owner: *mut ffi::AVFormatContext,
    close: IoClose,
    pb: *mut ffi::AVIOContext,
}
impl Drop for NativeOwner {
    fn drop(&mut self) {
        if !self.pb.is_null() {
            unsafe {
                (self.close)(self.owner, self.pb);
            }
        }
    }
}

unsafe fn exact_stateless(pb: *mut ffi::AVIOContext, url: &CStr) -> bool {
    super::stateless_child_receipt(pb) && exact_location(pb, url)
}
unsafe fn exact_location(pb: *mut ffi::AVIOContext, url: &CStr) -> bool {
    let mut location = ptr::null_mut();
    let result = ffi::av_opt_get(
        pb.cast(),
        c"location".as_ptr(),
        ffi::AV_OPT_SEARCH_CHILDREN as c_int,
        &mut location,
    );
    let same = result >= 0 && !location.is_null() && CStr::from_ptr(location.cast()) == url;
    if !location.is_null() {
        ffi::av_free(location.cast());
    }
    same
}
unsafe fn finite_length(pb: *mut ffi::AVIOContext) -> i64 {
    // Unlike avio_size, AVSEEK_SIZE alone never seeks to end/reopens
    // an unknown-length HTTP resource to infer its size.
    ffi::avio_seek(pb, 0, ffi::AVSEEK_SIZE as c_int)
}
unsafe extern "C" fn read(opaque: *mut c_void, buffer: *mut u8, len: c_int) -> c_int {
    let Some(child) = opaque.cast::<Child>().as_mut() else {
        return super::io_error();
    };
    if buffer.is_null() || len <= 0 {
        return ffmpeg::Error::Eof.into();
    }
    if child.terminal < 0 {
        return child.terminal;
    }
    let mut n = ffi::avio_read_partial(child.native, buffer, len);
    if n > 0 {
        child.frontier = child.frontier.saturating_add(i64::from(n));
        if child.frontier <= MAX_PREFIX {
            if let Some(h) = child.hash.as_mut() {
                h.add(buffer, n as usize);
            }
        } else {
            child.hash = None;
        }
        return n;
    }
    let timeout = c_int::from(ffmpeg::Error::Other {
        errno: ffmpeg::error::ETIMEDOUT,
    });
    if n != super::io_error() && n != timeout {
        return if n == 0 { ffmpeg::Error::Eof.into() } else { n };
    }
    if child.interrupted() {
        return ffmpeg::Error::Exit.into();
    }
    if !child.current() {
        return n;
    }
    if !child.attempted
        && child.hash.is_some()
        && child.frontier > 0
        && child.frontier < child.length
        && child.frontier <= MAX_PREFIX
        && exact_stateless(child.native, &child.url)
    {
        match child.replay(buffer, len) {
            Ok(()) => {
                if child.interrupted() || !child.current() {
                    return ffmpeg::Error::Exit.into();
                }
                n = ffi::avio_read_partial(child.native, buffer, len);
                if n > 0 {
                    return n;
                }
                if n != super::io_error() && n != timeout {
                    return if n == 0 { ffmpeg::Error::Eof.into() } else { n };
                }
            }
            Err(e) => {
                // A changed prefix/length/location is distinct from an
                // exhausted timeout or failed reopen. Never let the next
                // HLS segment hide this generation's actual cut.
                if e == c_int::from(ffmpeg::Error::InvalidData)
                    || e == c_int::from(ffmpeg::Error::Other {
                        errno: ffmpeg::error::EACCES,
                    })
                {
                    return child.failure(e);
                }
            }
        }
    }
    child.failure(n)
}

// Public AVOption child traversal forwards only metadata queries to the
// original native AVIO (not its private URLContext). HLS can still resolve
// nested playlist locations exactly. The admitted root already disables
// native HTTP persistence; this wrapper is never installed on direct HLS.
unsafe extern "C" fn opt_child(obj: *mut c_void, prev: *mut c_void) -> *mut c_void {
    if !prev.is_null() {
        return ptr::null_mut();
    }
    obj.cast::<ffi::AVIOContext>()
        .as_ref()
        .and_then(|p| p.opaque.cast::<Child>().as_ref())
        .map_or(ptr::null_mut(), |c| c.native.cast())
}
struct PublicClass(ffi::AVClass);
// Immutable static class contains only pointers to static names/functions.
unsafe impl Send for PublicClass {}
unsafe impl Sync for PublicClass {}
fn class() -> *const ffi::AVClass {
    static CLASS: OnceLock<PublicClass> = OnceLock::new();
    &CLASS
        .get_or_init(|| unsafe {
            let mut c: ffi::AVClass = std::mem::zeroed();
            c.class_name = c"MyVid verified HLS child".as_ptr();
            c.item_name = Some(ffi::av_default_item_name);
            c.version = ffi::avutil_version() as c_int;
            c.child_next = Some(opt_child);
            PublicClass(c)
        })
        .0
}
pub(super) unsafe fn wrap(
    owner: *mut ffi::AVFormatContext,
    pb: *mut *mut ffi::AVIOContext,
    url: &CStr,
    flags: c_int,
    request: ReplayOptions,
    state: &DashIo,
) {
    let Some(close) = state.original_close else {
        return;
    };
    if pb.is_null() || (*pb).is_null() {
        return;
    }
    let native = *pb;
    if !exact_stateless(native, url) {
        return;
    }
    let length = finite_length(native);
    if length <= 0 {
        return;
    }
    let Some(hash) = Hash::new() else {
        return;
    };
    let buffer = ffi::av_malloc(AVIO_BUFFER as usize).cast::<u8>();
    if buffer.is_null() {
        return;
    }
    let child = Box::new(Child {
        owner,
        native,
        close,
        state,
        generation: state.hls_seek_generation.load(Ordering::Acquire),
        request,
        url: url.to_owned(),
        flags,
        length,
        frontier: 0,
        hash: Some(hash),
        attempted: false,
        terminal: 0,
    });
    let opaque = Box::into_raw(child);
    let wrapper = ffi::avio_alloc_context(
        buffer,
        AVIO_BUFFER,
        0,
        opaque.cast(),
        Some(read),
        None,
        None,
    );
    if wrapper.is_null() {
        let mut child = Box::from_raw(opaque);
        child.native = ptr::null_mut();
        drop(child);
        ffi::av_free(buffer.cast());
        return;
    }
    (*wrapper).av_class = class();
    // Large demux reads bypass the small AVIO buffer; no additional
    // retained segment/prefix buffer and no extra copy for those reads.
    (*wrapper).direct = 1;
    *pb = wrapper;
}
pub(super) unsafe fn close(pb: *mut ffi::AVIOContext) -> Option<c_int> {
    if pb.is_null() || (*pb).av_class != class() {
        return None;
    }
    let mut child = Box::from_raw((*pb).opaque.cast::<Child>());
    let result = (child.close)(child.owner, child.native);
    child.native = ptr::null_mut();
    drop(child);
    ffi::av_freep((&mut (*pb).buffer as *mut *mut u8).cast());
    let mut wrapper = pb;
    ffi::avio_context_free(&mut wrapper);
    Some(result)
}
