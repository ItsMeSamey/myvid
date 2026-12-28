//! DASH demuxers can silently skip a failed child fragment. Give their HTTP
//! opens a bounded retry policy, and carry the exhausted DASH failure back
//! through the enclosing demux operation. HLS also needs transport options
//! on its own HTTP child opens; retain its existing live-gap/error policy.
use ffmpeg_next::{self as ffmpeg, ffi, format::context::Input};
use std::{
    ffi::{c_char, c_int, c_void, CStr, CString},
    ptr,
    sync::{
        atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU64, Ordering},
        Arc, Mutex, OnceLock,
    },
};

mod prefix;

type IoOpen = unsafe extern "C" fn(
    *mut ffi::AVFormatContext,
    *mut *mut ffi::AVIOContext,
    *const c_char,
    c_int,
    *mut *mut ffi::AVDictionary,
) -> c_int;

type IoClose = unsafe extern "C" fn(*mut ffi::AVFormatContext, *mut ffi::AVIOContext) -> c_int;

struct DashIo {
    original: IoOpen,
    original_close: Option<IoClose>,
    // Only actual successful HTTP(S) HLS child opens enter this bounded-by-
    // active-AVIO owner set. FFmpeg may reuse one child for later segments.
    hls_children: Mutex<Vec<(usize,u64)>>,
    hls_seek_generation: AtomicU64,
    hls_seeking: AtomicBool,
    hls_child_cut: AtomicI32, // first actual incomplete HTTP child error
    enabled: AtomicBool, // DASH-only fatal child tracking
    hls_http_source: bool,
    failed: AtomicI32,
    admitted: bool,
    cache_path: Option<CString>,
    root_complete: AtomicBool,
    admission_refused: AtomicBool,
    replay_deadline: AtomicI64, // one admitted prefix verification, interrupt-owned
    // Input owns the interrupt guard through avformat_close_input;
    // the custom AVIO and its local reader are retired afterwards.
    initial: OnceLock<InitialIo>,
}

fn named(path: &str, extension: &str) -> bool {
    path.split(['?', '#'])
        .next()
        .is_some_and(|p| p.rsplit_once('.').is_some_and(|(_, e)| e.eq_ignore_ascii_case(extension)))
}
fn dash_name(path: &str) -> bool { named(path, "mpd") }

pub(super) fn candidate(path: &str, direct: bool) -> bool {
    // A direct adaptive URL may have no extension or redirect to another
    // demuxer. Install a pass-through hook, with HLS admitted only once the
    // actual HTTP source's enclosing demuxer is known to be HLS.
    dash_name(path) || direct || (http_url(path.as_bytes()) && named(path, "m3u8"))
}

fn http_url(url: &[u8]) -> bool {
    url.get(..7).is_some_and(|p| p.eq_ignore_ascii_case(b"http://"))
        || url.get(..8).is_some_and(|p| p.eq_ignore_ascii_case(b"https://"))
}

// The only bytes in this adapter come from the already admitted local
// cache. A custom AVIO deliberately exposes no local URL/mime/cookies to
// the HLS parser, so it resolves children against the genuine ctx.url.
struct InitialIo { local: usize, wrapper: usize }
impl InitialIo {
    unsafe fn open(path: &CStr, interrupt: &ffi::AVIOInterruptCB) -> Result<Self, ffmpeg::Error> {
        unsafe extern "C" fn read(opaque: *mut c_void, buffer: *mut u8, len: c_int) -> c_int {
            let n = ffi::avio_read(opaque.cast::<ffi::AVIOContext>(), buffer, len);
            if n == 0 { ffmpeg::Error::Eof.into() } else { n }
        }
        let mut local = ptr::null_mut();
        let mut opts = ffmpeg::Dictionary::new();
        opts.set("protocol_whitelist", "http,tcp");
        opts.set("http_proxy", "");
        opts.set("seekable", "0");
        let mut raw = opts.disown();
        let result = ffi::avio_open2(&mut local, path.as_ptr(), ffi::AVIO_FLAG_READ as c_int, interrupt, &mut raw);
        drop(ffmpeg::Dictionary::own(raw));
        if result < 0 { return Err(result.into()); }
        let buffer = ffi::av_malloc(4096).cast::<u8>();
        if buffer.is_null() {
            ffi::avio_closep(&mut local);
            return Err(ffmpeg::Error::Other { errno: ffmpeg::error::ENOMEM });
        }
        let wrapper = ffi::avio_alloc_context(buffer, 4096, 0, local.cast(), Some(read), None, None);
        if wrapper.is_null() {
            ffi::av_free(buffer.cast());
            ffi::avio_closep(&mut local);
            return Err(ffmpeg::Error::Other { errno: ffmpeg::error::ENOMEM });
        }
        Ok(Self { local: local as usize, wrapper: wrapper as usize })
    }
    fn pointer(&self) -> *mut ffi::AVIOContext { self.wrapper as *mut ffi::AVIOContext }
}
impl Drop for InitialIo {
    fn drop(&mut self) {
        // These handles are exclusively owned by the enclosing actor Input;
        // only the local reader is called by the custom AVIO read callback.
        unsafe {
            let mut wrapper = self.pointer();
            ffi::av_freep((&mut (*wrapper).buffer as *mut *mut u8).cast());
            ffi::avio_context_free(&mut wrapper);
            let mut local = self.local as *mut ffi::AVIOContext;
            ffi::avio_closep(&mut local);
        }
    }
}
fn auth_header(name: &[u8]) -> bool {
    [b"cookie".as_slice(), b"authorization", b"proxy-authorization"].iter()
        .any(|key| name.eq_ignore_ascii_case(key))
}
fn stateless_protocol_receipts(url: &CStr) -> bool {
    static HTTP: OnceLock<bool> = OnceLock::new();
    static HTTPS: OnceLock<bool> = OnceLock::new();
    let secure=url.to_bytes().get(..8).is_some_and(|prefix|prefix.eq_ignore_ascii_case(b"https://"));
    let owner=if secure{&HTTPS}else{&HTTP};
    *owner.get_or_init(||unsafe{
        let mut class=ffi::avio_protocol_get_class(if secure{c"https".as_ptr()}else{c"http".as_ptr()});
        if class.is_null(){return false}
        let object=(&mut class as *mut *const ffi::AVClass).cast::<c_void>();
        let scope=ffi::AV_OPT_SEARCH_FAKE_OBJ as c_int;
        let redirects=ffi::av_opt_find(object,c"max_redirects".as_ptr(),ptr::null(),0,scope);
        let cookies=ffi::av_opt_find(object,c"cookies".as_ptr(),ptr::null(),0,scope);
        // Fail before any network request if the linked HTTP protocol
        // cannot expose both required options on this actual scheme.
        !redirects.is_null() && (*redirects).min<=0. && (*redirects).max>=0.
            && !cookies.is_null()
    })
}
unsafe fn protected_child(url: *const c_char, options: *mut *mut ffi::AVDictionary) -> bool {
    if url.is_null() { return true; }
    // Only direct HTTP(S) child AVIO exposes a verifiable redirect and
    // accepted-cookie receipt. Nested/opaque protocols require the existing
    // supported direct HLS route, not an unverified credential handoff.
    let target=CStr::from_ptr(url);
    if !crate::transport::stateless_hls_url(target) || !stateless_protocol_receipts(target) { return true; }
    if options.is_null() || (*options).is_null() { return false; }
    for key in [c"cookies", c"authorization", c"proxy-authorization", c"user", c"password"] {
        let e = ffi::av_dict_get(*options, key.as_ptr(), ptr::null(), 0);
        if !e.is_null() && !(*e).value.is_null() && *(*e).value != 0 { return true; }
    }
    let proxy = ffi::av_dict_get(*options, c"http_proxy".as_ptr(), ptr::null(), 0);
    if !proxy.is_null() && !(*proxy).value.is_null() && *(*proxy).value != 0
        && !crate::transport::stateless_hls_url(CStr::from_ptr((*proxy).value)) { return true; }
    let header = ffi::av_dict_get(*options, c"headers".as_ptr(), ptr::null(), 0);
    if !header.is_null() && !(*header).value.is_null() {
        for line in CStr::from_ptr((*header).value).to_bytes().split(|&b| b == b'\n' || b == b'\r') {
            let Some(i) = line.iter().position(|&b| b == b':') else { continue; };
            if auth_header(line[..i].trim_ascii()) { return true; }
        }
    }
    false
}

impl DashIo {
    fn deny_admitted(&self) -> c_int {
        let denied = i32::from(ffmpeg::Error::Other { errno: ffmpeg::error::EACCES });
        self.admission_refused.store(true, Ordering::Release);
        let _ = self.failed.compare_exchange(0, denied, Ordering::AcqRel, Ordering::Acquire);
        denied
    }
}
unsafe fn stateless_child_receipt(pb: *mut ffi::AVIOContext) -> bool {
    if pb.is_null() { return false; }
    // The HTTP protocol exposes these options, including cookies accepted
    // in the just-completed response. Inspect presence only, and free the
    // allocated value immediately; never log/copy it into another request.
    let mut redirects = -1i64;
    let scope = ffi::AV_OPT_SEARCH_CHILDREN as c_int;
    let redirects_ok = ffi::av_opt_get_int(pb.cast(), c"max_redirects".as_ptr(), scope, &mut redirects) >= 0
        && redirects == 0;
    let mut cookie: *mut u8 = ptr::null_mut();
    let cookie_result = ffi::av_opt_get(pb.cast(), c"cookies".as_ptr(), scope, &mut cookie);
    let no_cookie = cookie_result >= 0 && (cookie.is_null() || *cookie == 0);
    if !cookie.is_null() { ffi::av_free(cookie.cast()); }
    redirects_ok && no_cookie
}

fn io_error() -> c_int { ffmpeg::Error::Other { errno: ffmpeg::error::EIO }.into() }

impl DashIo {
    fn child_failure(&self) -> c_int {
        let failed=self.failed.swap(0,Ordering::AcqRel);
        if failed < 0 { failed } else { self.hls_child_cut.load(Ordering::Acquire) }
    }
    fn remember_hls_child(&self, pb: *mut ffi::AVIOContext) {
        if self.original_close.is_none() || pb.is_null() { return; }
        let mut children=self.hls_children.lock().unwrap_or_else(|p|p.into_inner());
        let key=pb as usize;
        let generation=self.hls_seek_generation.load(Ordering::Acquire);
        if let Some(receipt)=children.iter_mut().find(|receipt|receipt.0==key) {
            receipt.1=generation;
        } else { children.push((key,generation)); }
    }
    fn retire_hls_child(&self, pb: *mut ffi::AVIOContext) -> Option<u64> {
        let mut children=self.hls_children.lock().unwrap_or_else(|p|p.into_inner());
        children.iter().position(|receipt|receipt.0==pb as usize)
            .map(|index|children.swap_remove(index).1)
    }
}

unsafe extern "C" fn io_close(
    ctx: *mut ffi::AVFormatContext, pb: *mut ffi::AVIOContext,
) -> c_int {
    let Some(state)=(!ctx.is_null()).then(||(*ctx).opaque.cast::<DashIo>().as_ref()).flatten() else {
        return ffmpeg::Error::Bug.into();
    };
    let Some(original)=state.original_close else { return ffmpeg::Error::Bug.into(); };
    let receipt=state.retire_hls_child(pb);
    let retiring_seek_predecessor=receipt.is_some_and(|generation|
        state.hls_seeking.load(Ordering::Acquire) &&
        generation!=state.hls_seek_generation.load(Ordering::Acquire));
    if receipt.is_some() && !retiring_seek_predecessor && !pb.is_null() && (*pb).eof_reached!=0 {
        let error=(*pb).error;
        // Both premature ending and a finite body read timeout have been
        // observed from actual owned HTTP children. HLS can swallow either
        // and report normal EOF after advancing the segment index. Carry
        // the original code, but never classify ordinary end, seek/cancel,
        // authentication refusal, or unrelated protocol errors as a cut.
        let timeout=i32::from(ffmpeg::Error::Other{errno:ffmpeg::error::ETIMEDOUT});
        if error==io_error()||error==timeout {
            let interrupted=(*ctx).interrupt_callback.callback
                .is_some_and(|callback|callback((*ctx).interrupt_callback.opaque)!=0);
            if !interrupted {
                let _=state.hls_child_cut.compare_exchange(0,error,Ordering::AcqRel,Ordering::Acquire);
            }
        }
    }
    if state.admitted { if let Some(result)=prefix::close(pb){return result;} }
    original(ctx,pb)
}

fn state(input: &Input) -> Option<&DashIo> {
    unsafe {
        let ctx = input.as_ptr();
    // Only contexts created by open() below install this exact callback.
    // FFmpeg documents that nested io_open contexts share the parent's
    // opaque pointer. Its lifetime is owned by the interrupt guard, which
    // outlives avformat_close_input and all nested contexts.
    if ctx.is_null()
        || !(*ctx).io_open.is_some_and(|f| std::ptr::fn_addr_eq(f, io_open as IoOpen))
    {
        return None;
    }
        (*ctx).opaque.cast::<DashIo>().as_ref()
    }
}

unsafe extern "C" fn io_open(
    ctx: *mut ffi::AVFormatContext,
    pb: *mut *mut ffi::AVIOContext,
    url: *const c_char,
    flags: c_int,
    options: *mut *mut ffi::AVDictionary,
) -> c_int {
    // The nested context's own io_open field need not equal the
    // callback that invoked us; FFmpeg preserves the outer opaque.
    let Some(state) = (!ctx.is_null()).then(|| (*ctx).opaque.cast::<DashIo>().as_ref()).flatten() else {
        return ffmpeg::Error::Bug.into();
    };
    let format = (*ctx).iformat.as_ref().filter(|f| !f.name.is_null())
        .map(|f| CStr::from_ptr(f.name).to_bytes());
    let hls = state.hls_http_source && format == Some(b"hls".as_slice());
    if state.admitted {
        let denied = i32::from(ffmpeg::Error::Other { errno: ffmpeg::error::EACCES });
        if state.admission_refused.load(Ordering::Acquire) { return denied; }
        let cut=state.hls_child_cut.load(Ordering::Acquire);
        if cut<0 { return cut; }
        let interrupted = || (*ctx).interrupt_callback.callback
            .is_some_and(|callback| callback((*ctx).interrupt_callback.opaque) != 0);
        // Do not silently strip a required credential or forward it through
        // a different cookie implementation. This refusal is terminal even
        // if the HLS demuxer would otherwise skip the child.
        let complete = state.root_complete.load(Ordering::Acquire)
            || state.cache_path.as_ref().and_then(|path|path.to_str().ok())
                .is_some_and(|path|crate::transport::admitted_hls_complete(path, interrupted));
        if interrupted() { return ffmpeg::Error::Exit.into(); }
        if !complete || flags & ffi::AVIO_FLAG_WRITE as c_int != 0 || protected_child(url, options) {
            return state.deny_admitted();
        }
        state.root_complete.store(true, Ordering::Release);
    }

    if format == Some(b"dash".as_slice()) {
        state.enabled.store(true, Ordering::Release);
    }
    // A nominal .mpd endpoint can redirect to an actual HLS demuxer.
    // Its child opens must not inherit the DASH-only fatal receipt.
    let dash = !hls && state.enabled.load(Ordering::Acquire);
    if (!dash && !hls && !state.admitted)
        || url.is_null()
        || flags & ffi::AVIO_FLAG_WRITE as c_int != 0
        || !http_url(CStr::from_ptr(url).to_bytes())
    {
        return (state.original)(ctx, pb, url, flags, options);
    }
    let mut local = ptr::null_mut();
    let dict = if options.is_null() { &mut local as *mut _ } else { options };
    let mut result = 0;
    for (key, value, flags) in [
        (c"rw_timeout", c"5000000", ffi::AV_DICT_DONT_OVERWRITE as c_int),
        (c"reconnect", if state.admitted&&hls { c"0" } else { c"1" }, 0),
        (c"reconnect_on_network_error", c"1", 0),
        (c"reconnect_on_http_error", c"5xx", 0),
        // Initial attempt, then immediate and one-second retries. Do not
        // trust unbounded origin Retry-After delays in an interactive seek.
        (c"reconnect_delay_max", c"1", 0),
        (c"reconnect_max_retries", c"2", 0),
        (c"reconnect_delay_total_max", c"2", 0),
        (c"respect_retry_after", c"0", 0),
    ] {
        result = ffi::av_dict_set(dict, key.as_ptr(), value.as_ptr(), flags);
        if result < 0 {
            break;
        }
    }
    if result >= 0 && state.admitted {
        // A redirect can set a scoped cookie before the next hop. FFmpeg
        // cannot expose that intermediate receipt to this callback, so
        // the newly sniffed/stateless route refuses child redirects.
        result = ffi::av_dict_set(dict, c"max_redirects".as_ptr(), c"0".as_ptr(), 0);
    }
    // Capture the exact anonymous request before the native open consumes
    // its dictionary. Unknown/non-finite/credentialed byte ranges remain
    // usable normally, but cannot silently reconnect unverified.
    let replay=if result>=0&&state.admitted&&hls {
        prefix::ReplayOptions::capture(*dict,CStr::from_ptr(url))
    }else{None};
    if result >= 0 {
        // Preserve the original FFmpeg open/close pair, interrupt callback,
        // protocol whitelist/blacklist, and every unrelated child option.
        result = (state.original)(ctx, pb, url, flags, dict);
    }
    if options.is_null() {
        ffi::av_dict_free(&mut local);
    }
    if state.admitted {
        if result >= 0 && (pb.is_null() || !stateless_child_receipt(*pb)) {
            if !pb.is_null() && !(*pb).is_null() {
                if let Some(close) = (*ctx).io_close2 { close(ctx, *pb); *pb = ptr::null_mut(); }
                else { ffi::avio_closep(pb); }
            }
            return state.deny_admitted();
        }
        if result < 0 {
            let error = ffmpeg::Error::from(result);
            // FFmpeg reports a refused redirect as EIO. A failure in
            // this class cannot prove stateless continuation. Preserve
            // regular live 404 gaps, but no parser skip after auth or
            // an ambiguous network/policy failure in the new route.
            if !matches!(error, ffmpeg::Error::Exit | ffmpeg::Error::HttpNotFound) {
                return state.deny_admitted();
            }
        }
    }
    if hls && result>=0 && !pb.is_null() {
        if let Some(request)=replay { prefix::wrap(ctx,pb,CStr::from_ptr(url),flags,request,state); }
        state.remember_hls_child(*pb);
    }
    if dash && result < 0 {
        // DASH child failure can be swallowed during an exact seek. HLS has
        // independent playlist/live-gap and segment policy; do not turn its
        // missing/expired segments into DASH's fatal parser receipt.
        // A child open returning EOF/EAGAIN is not a valid fragment.
        // Treat it as invalid data rather than ordinary actor read EOF.
        let error = ffmpeg::Error::from(result);
        let fatal = if error == ffmpeg::Error::Eof
            || error == (ffmpeg::Error::Other { errno: ffmpeg::error::EAGAIN })
        {
            ffmpeg::Error::InvalidData.into()
        } else {
            result
        };
        let _ = state.failed.compare_exchange(0, fatal, Ordering::AcqRel, Ordering::Acquire);
    }
    result
}

pub(super) fn open<F>(
    path: &str,
    closure: F,
    options: ffmpeg::Dictionary<'_>,
) -> Result<Input, ffmpeg::Error>
where F: FnMut() -> bool + Send + 'static {
    let path = CString::new(path).map_err(|_| ffmpeg::Error::InvalidData)?;
    open_owned(path, None, closure, options)
}
pub(super) fn open_admitted_hls<F>(
    cache_path: &str, origin: &CStr, closure: F, options: ffmpeg::Dictionary<'_>,
) -> Result<Input, ffmpeg::Error>
where F: FnMut() -> bool + Send + 'static {
    let cache = CString::new(cache_path).map_err(|_| ffmpeg::Error::InvalidData)?;
    if !crate::transport::stateless_hls_url(origin) { return Err(ffmpeg::Error::InvalidData); }
    open_owned(origin.to_owned(), Some(cache), closure, options)
}
fn open_owned<F>(
    cpath: CString, cache: Option<CString>, mut closure: F, mut options: ffmpeg::Dictionary<'_>,
) -> Result<Input, ffmpeg::Error>
where F: FnMut() -> bool + Send + 'static {
    let admitted = cache.is_some();
    unsafe {
        let mut ctx = ffi::avformat_alloc_context();
        if ctx.is_null() {
            return Err(ffmpeg::Error::Other { errno: ffmpeg::error::ENOMEM });
        }
        let Some(original)=(*ctx).io_open.filter(|_| (*ctx).opaque.is_null()) else {
            ffi::avformat_free_context(ctx);
            if admitted { return Err(ffmpeg::Error::Bug); }
            return ffmpeg::format::input_with_interrupt_and_dictionary(
                cpath.to_str().map_err(|_|ffmpeg::Error::InvalidData)?, closure, options);
        };
        let guard = Arc::new(DashIo {
            original,
            original_close:(*ctx).io_close2,
            hls_children:Mutex::new(Vec::new()),
            hls_seek_generation:AtomicU64::new(0),
            hls_seeking:AtomicBool::new(false),
            hls_child_cut:AtomicI32::new(0),
            enabled: AtomicBool::new(!admitted && cpath.to_str().is_ok_and(dash_name)),
            hls_http_source: http_url(cpath.to_bytes()),
            failed: AtomicI32::new(0),
            admitted,
            cache_path: cache.clone(),
            root_complete: AtomicBool::new(false),
            admission_refused: AtomicBool::new(false),
            replay_deadline:AtomicI64::new(0),
            initial: OnceLock::new(),
        });
        (*ctx).opaque = Arc::as_ptr(&guard).cast_mut().cast();
        (*ctx).io_open = Some(io_open);
        if guard.original_close.is_some() { (*ctx).io_close2=Some(io_close); }
        let keep_alive = Arc::clone(&guard);
        let interrupt = ffmpeg::util::interrupt::new(Box::new(move || {
            if !keep_alive.admitted{return closure();}
            if closure(){return true;}
            let deadline=keep_alive.replay_deadline.load(Ordering::Acquire);
            deadline!=0&&ffi::av_gettime_relative()>=deadline
        }));
        (*ctx).interrupt_callback = interrupt.interrupt;
        let mut format = ptr::null();
        if let Some(cache) = cache {
            format = ffi::av_find_input_format(c"hls".as_ptr());
            if format.is_null() { ffi::avformat_free_context(ctx); return Err(ffmpeg::Error::DemuxerNotFound); }
            // Custom input has no protocol defaults to inherit. Explicitly
            // disallow file/data/concat and non-HTTP input transports.
            options.set("protocol_whitelist", "http,https,tcp,tls,httpproxy");
            let initial = match InitialIo::open(&cache, &(*ctx).interrupt_callback) {
                Ok(initial) => initial,
                Err(error) => { ffi::avformat_free_context(ctx); return Err(error); }
            };
            (*ctx).pb = initial.pointer();
            (*ctx).flags |= ffi::AVFMT_FLAG_CUSTOM_IO as c_int;
            let _ = guard.initial.set(initial);
        }
        let mut opts = options.disown();
        let result = ffi::avformat_open_input(&mut ctx, cpath.as_ptr(), format, &mut opts);
        drop(ffmpeg::Dictionary::own(opts));
        if result < 0 {
            let child_failure=guard.child_failure();
            return Err(if (admitted || guard.hls_child_cut.load(Ordering::Acquire)<0) && child_failure<0 {
                child_failure.into()
            } else { result.into() });
        }
        let cut=guard.hls_child_cut.load(Ordering::Acquire);
        if cut<0 {
            ffi::avformat_close_input(&mut ctx);
            return Err(cut.into());
        }
        let result = ffi::avformat_find_stream_info(ctx, ptr::null_mut());
        let child_failure = guard.child_failure();
        if result < 0 || child_failure < 0 {
            ffi::avformat_close_input(&mut ctx);
            return Err(if child_failure < 0 { child_failure.into() } else { result.into() });
        }
        Ok(Input::wrap_with_interrupt(ctx, interrupt.guard))
    }
}

pub(super) fn enabled(input: &Input) -> bool {
    state(input).is_some_and(|s| s.enabled.load(Ordering::Acquire)
        && unsafe { (*input.as_ptr()).iformat.as_ref().filter(|f| !f.name.is_null())
            .is_none_or(|f| CStr::from_ptr(f.name).to_bytes() != b"hls") })
}

pub(super) fn begin(input: &Input) {
    if let Some(s) = state(input) {
        let failure = if s.admission_refused.load(Ordering::Acquire) {
            i32::from(ffmpeg::Error::Other { errno: ffmpeg::error::EACCES })
        } else { 0 };
        s.failed.store(failure, Ordering::Release);
    }
}

pub(super) fn finish<T>(input: &Input, result: Result<T, ffmpeg::Error>) -> Result<T, ffmpeg::Error> {
    if let Some(s) = state(input) {
        let failed = s.child_failure();
        if failed < 0 && !matches!(result, Err(ffmpeg::Error::Exit)) {
            return Err(failed.into());
        }
    }
    result
}

/// A close receipt survives demux operations until the actor handles it
/// or explicitly establishes a new seek timeline. Never reset it simply
/// because HLS swallowed the old child's error and returned another packet.
pub(super) fn hls_child_cut(input:&Input)->bool {
    state(input).is_some_and(|s|s.hls_child_cut.load(Ordering::Acquire)<0)
}
pub(super) fn take_hls_child_cut(input:&Input)->bool {
    state(input).is_some_and(|s|s.hls_child_cut.swap(0,Ordering::AcqRel)<0)
}
pub(super) fn begin_seek(input:&Input) {
    if let Some(s)=state(input) {
        s.hls_child_cut.store(0,Ordering::Release);
        s.hls_seek_generation.fetch_add(1,Ordering::AcqRel);
        s.hls_seeking.store(true,Ordering::Release);
    }
    begin(input);
}
pub(super) fn end_seek(input:&Input) {
    if let Some(s)=state(input) { s.hls_seeking.store(false,Ordering::Release); }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::HashMap, fs,
        io::{Read, Write},
        net::{TcpListener, TcpStream},
        path::PathBuf,
        process::Command,
        sync::{atomic::AtomicU64, Mutex},
        thread,
        time::{Duration, Instant},
    };

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!("myvid-hls-child-{}-{}",
                std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            fs::create_dir(&path).unwrap();
            let result = Self(path);
            // Entire fixture is generated solid-colour silent video. Each
            // two-second segment has 24 packets and independent keyframes.
            let output = Command::new("ffmpeg").args([
                "-nostdin", "-hide_banner", "-loglevel", "error", "-f", "lavfi",
                "-i", "color=c=red:s=160x90:r=12", "-t", "8", "-an",
                "-c:v", "mpeg2video", "-threads", "1", "-filter_threads", "1",
                "-g", "12", "-sc_threshold", "0", "-f", "hls",
                "-hls_time", "2", "-hls_playlist_type", "vod", "-hls_segment_filename",
            ]).arg(result.0.join("seg%02d.ts")).arg(result.0.join("movie.m3u8"))
                .output().unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            result
        }
        fn files(&self) -> HashMap<String,Vec<u8>> {
            fs::read_dir(&self.0).unwrap().map(|f| {
                let f=f.unwrap();
                (f.file_name().into_string().unwrap(), fs::read(f.path()).unwrap())
            }).collect()
        }
    }
    impl Drop for Fixture { fn drop(&mut self) { let _=fs::remove_dir_all(&self.0); } }

    const STALL_RESPONSE:u16=1; // test-only body pause, not an HTTP status
    #[derive(Clone,Copy)]
    struct Fault { status:u16, remaining:Option<usize> }
    type Event=(String,u16);
    struct Origin {
        url:String, events:Arc<Mutex<Vec<Event>>>, resume_offset:Arc<AtomicU64>,
        stop:Arc<AtomicBool>, worker:Option<thread::JoinHandle<()>>,
    }
    impl Origin {
        fn new(files:HashMap<String,Vec<u8>>, path:&str, live:bool, fault:Option<Fault>)->Self {
            Self::with_range(files,path,live,fault,false)
        }
        fn with_range(files:HashMap<String,Vec<u8>>, path:&str, live:bool, mut fault:Option<Fault>, range_supported:bool)->Self {
            let listener=TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let url=format!("http://{}/{}",listener.local_addr().unwrap(),path);
            let events=Arc::new(Mutex::new(Vec::new()));
            let stop=Arc::new(AtomicBool::new(false));
            let (out,done)=(events.clone(),stop.clone());
            let resume_offset=Arc::new(AtomicU64::new(0));let resumed=resume_offset.clone();
            let path=path.to_owned();
            let worker=thread::spawn(move|| {
                let mut manifest_reads=0;
                while !done.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((peer,_))=>Self::serve(peer,&files,&path,live,&mut manifest_reads,&mut fault,&out,range_supported,&resumed),
                        Err(e) if e.kind()==std::io::ErrorKind::WouldBlock=>thread::sleep(Duration::from_millis(1)),
                        Err(e)=>panic!("{e}"),
                    }
                }
            });
            Self{url,events,resume_offset,stop,worker:Some(worker)}
        }
        fn serve(mut peer:TcpStream,files:&HashMap<String,Vec<u8>>,path:&str,live:bool,
            manifest_reads:&mut usize,fault:&mut Option<Fault>,events:&Mutex<Vec<Event>>,range_supported:bool,resume_offset:&AtomicU64) {
            peer.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
            peer.set_write_timeout(Some(Duration::from_millis(500))).unwrap();
            let(mut request,mut chunk)=(Vec::new(),[0;1024]);
            while !request.windows(4).any(|w|w==b"\r\n\r\n") && request.len()<16384 {
                match peer.read(&mut chunk){Ok(n) if n>0=>request.extend_from_slice(&chunk[..n]),_=>return}
            }
            let request=String::from_utf8_lossy(&request);
            let mut words=request.lines().next().unwrap_or("").split_ascii_whitespace();
            assert_eq!(words.next(),Some("GET"));
            let route=words.next().unwrap().trim_start_matches('/').split('?').next().unwrap();
            let status=if route=="seg02.ts" {
                fault.as_mut().and_then(|f|match f.remaining.as_mut(){
                    Some(0)=>None,Some(n)=>{*n-=1;Some(f.status)},None=>Some(f.status)
                })
            }else{None};
            let stall=status==Some(STALL_RESPONSE);
            let cut=status==Some(0)||stall; // finite incomplete body after successful headers
            if let Some(status)=status.filter(|&status|status!=0&&status!=STALL_RESPONSE) {
                events.lock().unwrap().push((route.into(),status));
                let reason=match status{401=>"Unauthorized",403=>"Forbidden",404=>"Not Found",503=>"Service Unavailable",_=>"Failure"};
                let _=write!(peer,"HTTP/1.0 {status} {reason}\r\nContent-Length: 0\r\nRetry-After: 3600\r\nConnection: close\r\n\r\n");
                return
            }
            let is_manifest=route==path;
            let bytes=if is_manifest{files.get("movie.m3u8")}else{files.get(route)};
            let Some(bytes)=bytes else {
                events.lock().unwrap().push((route.into(),404));
                let _=peer.write_all(b"HTTP/1.0 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");return
            };
            let mut live_manifest=String::new();
            let data=if is_manifest&&live{
                *manifest_reads+=1;
                live_manifest.push_str(&String::from_utf8_lossy(bytes).replace("#EXT-X-PLAYLIST-TYPE:VOD\n",""));
                // Start as a genuine sliding/live playlist, then let the
                // next refresh legitimately announce end-of-stream.
                if *manifest_reads==1{live_manifest=live_manifest.replace("#EXT-X-ENDLIST\n","");}
                live_manifest.as_bytes()
            }else{bytes.as_slice()};
            let mut response=200;let mut range_header=String::new();
            let data=if range_supported&&!is_manifest {
                if let Some(range)=request.lines().filter_map(|line|line.split_once(':')).find(|(key,_)|key.eq_ignore_ascii_case("range")).map(|(_,v)|v.trim()){
                    let (start,end)=range.strip_prefix("bytes=").unwrap().split_once('-').unwrap();
                    let lo=start.parse::<usize>().unwrap();let hi=if end.is_empty(){data.len()-1}else{end.parse().unwrap()};
                    assert!(lo<=hi&&hi<data.len());response=206;
                    range_header=format!("Accept-Ranges: bytes\r\nContent-Range: bytes {lo}-{hi}/{}\r\n",data.len());
                    if route=="seg02.ts"&&lo>0{resume_offset.store(lo as u64,Ordering::Release);}
                    &data[lo..=hi]
                }else{data}
            }else{data};
            events.lock().unwrap().push((route.into(),response));
            let mime=if is_manifest{"application/vnd.apple.mpegurl"}else{"video/mp2t"};
            if write!(peer,"HTTP/1.0 {response} Fixture\r\nContent-Type: {mime}\r\nContent-Length: {}\r\n{range_header}Connection: close\r\n\r\n",data.len()).is_ok(){
                let _=peer.write_all(if cut {&data[..data.len()/2]}else{data});
                if stall {
                    // Production HTTP child rw_timeout is five seconds.
                    // The server remains open but cannot deliver the tail.
                    thread::sleep(Duration::from_secs(7));
                    let _=peer.write_all(&data[data.len()/2..]);
                }
            }
        }
    }
    impl Drop for Origin {
        fn drop(&mut self){self.stop.store(true,Ordering::Release);self.worker.take().unwrap().join().unwrap();}
    }

    type Packet=(Option<i64>,Option<i64>,Vec<u8>);
    fn packets(origin:&Origin)->Vec<Packet>{
        ffmpeg::init().unwrap();
        let seek=Arc::new(crate::seek_control::SeekControl::default());
        seek.begin_row(1,1);
        let _io=seek.enable_io();
        let revision=Arc::new(AtomicU64::new(1));
        let input=super::super::open_input(&origin.url,true,&revision,1,&seek).unwrap();
        read_packets(input,&seek).unwrap()
    }
    fn read_packets(mut input:Input, seek:&crate::seek_control::SeekControl)->Result<Vec<Packet>,ffmpeg::Error>{
        assert!(!enabled(&input),"HLS must not enable DASH fatal tracking");
        let stream=input.streams().best(ffmpeg::media::Type::Video).unwrap().index();
        let mut out=Vec::new();
        let deadline=Instant::now()+Duration::from_secs(12);
        loop{
            assert!(Instant::now()<deadline,"bounded HLS fixture");
            let mut packet=ffmpeg::Packet::empty();
            let (result,interrupted)=super::super::read_pack(&mut packet,&mut input,&seek);
            assert!(!interrupted);
            match result{
                Ok(())=>if packet.stream()==stream{out.push((packet.pts(),packet.dts(),packet.data().unwrap().to_vec()));},
                Err(ffmpeg::Error::Eof)=>break,
                Err(e)=>return Err(e),
            }
        }
        Ok(out)
    }
    fn segment_events(origin:&Origin)->Vec<u16>{
        origin.events.lock().unwrap().iter().filter(|(path,_)|path=="seg02.ts").map(|(_,s)|*s).collect()
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum AdmissionCase { Octet, CrLf, HeadRefusalRedirect, RootCookie, RedirectCookie, Userinfo,
        RootRefusal, Malformed, MalformedCr, ChildCookie, ChildRedirectCookie, ChildUserinfo, FileChild, Incomplete,
        ChildPartial, ChildTimeout, ChildChanged, ChildChangedTimeout, ChildReplayCookie,
        ChildReplayRedirect, ChildReplaySlow, ChildQueryPartial, ChildReplayCutTwice, ChildPrefixCap, Nested, ExplicitRestart, SupersededRestart }
    struct AdmittedOrigin {
        url:String, events:Arc<Mutex<Vec<(String,String,u16,bool)>>>,
        stop:Arc<AtomicBool>, cross_poll:Arc<AtomicU64>, worker:Option<thread::JoinHandle<()>>,
        release_restart:Arc<AtomicBool>, restart_written:Arc<AtomicBool>,
    }
    impl AdmittedOrigin {
        fn new(files:HashMap<String,Vec<u8>>, case:AdmissionCase)->Self{
            let listener=TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let address=listener.local_addr().unwrap();
            let cross=if matches!(case,AdmissionCase::ChildRedirectCookie|AdmissionCase::ChildReplayRedirect){
                let peer=TcpListener::bind("127.0.0.1:0").unwrap();
                peer.set_nonblocking(true).unwrap();Some(peer)
            }else{None};
            let cross_address=cross.as_ref().map(|peer|peer.local_addr().unwrap());
            let url=if case==AdmissionCase::Userinfo{format!("http://fixture@{address}/entry")}
                else{format!("http://{address}/entry")};
            let events=Arc::new(Mutex::new(Vec::new()));
            let stop=Arc::new(AtomicBool::new(false));
            let (out,done)=(events.clone(),stop.clone());
            let cross_poll=Arc::new(AtomicU64::new(0));let polled=cross_poll.clone();
            let release_restart=Arc::new(AtomicBool::new(false));let released=release_restart.clone();
            let restart_written=Arc::new(AtomicBool::new(false));let written=restart_written.clone();
            let worker=thread::spawn(move||{
                let redirect=matches!(case,AdmissionCase::HeadRefusalRedirect|AdmissionCase::RedirectCookie);
                let restart=matches!(case,AdmissionCase::ExplicitRestart|AdmissionCase::SupersededRestart);
                let mut root_gets=0u8;
                while !done.load(Ordering::Acquire){
                    // A different port is a distinct origin; a redirect
                    // must not make any request here, even anonymously.
                    if let Some(cross)=cross.as_ref(){
                        if let Ok((mut peer,_))=cross.accept(){
                            out.lock().unwrap().push(("GET".into(),"/cross-origin".into(),403,false));
                            let _=peer.write_all(b"HTTP/1.0 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
                        }
                        polled.fetch_add(1,Ordering::Release);
                    }
                    let mut peer=match listener.accept(){
                        Ok((peer,_))=>peer,
                        Err(e) if e.kind()==std::io::ErrorKind::WouldBlock=>{thread::sleep(Duration::from_millis(1));continue},
                        Err(e)=>panic!("{e}"),
                    };
                    peer.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
                    peer.set_write_timeout(Some(Duration::from_millis(500))).unwrap();
                    let mut request=Vec::new();
                    let mut buf=[0;1024];
                    while !request.windows(4).any(|w|w==b"\r\n\r\n")&&request.len()<16384{
                        match peer.read(&mut buf){Ok(n) if n>0=>request.extend_from_slice(&buf[..n]),_=>break}
                    }
                    let req=String::from_utf8_lossy(&request);
                    let mut line=req.lines().next().unwrap_or("").split_ascii_whitespace();
                    let Some(method)=line.next() else{continue};
                    let Some(path)=line.next() else{continue};
                    let auth=req.lines().skip(1).any(|line|line.split_once(':').is_some_and(|(k,_)|
                        ["cookie","authorization","proxy-authorization"].iter().any(|s|k.eq_ignore_ascii_case(s))));
                    let mut status=404;
                    let mut payload=Vec::new();
                    let mut headers=String::new();
                    let mut declared_extra=0;
                    if method=="HEAD"&&case==AdmissionCase::HeadRefusalRedirect{status=405;}
                    else if path=="/entry"&&redirect{
                        status=302;headers.push_str("Location: /media/movie\r\n");
                        if case==AdmissionCase::RedirectCookie{headers.push_str("Set-Cookie: fixture=scope; Path=/other; HttpOnly\r\n");}
                    }else if path=="/entry"&&!redirect||path=="/media/movie"&&redirect{
                        status=if case==AdmissionCase::RootRefusal{403}else if root_gets>=(if restart{2}else{1})&&method=="GET"{410}else{200};
                        if status==200 {
                            if method=="GET"{root_gets+=1;}
                            payload=files["movie.m3u8"].clone();
                            match case {
                                AdmissionCase::Nested=>payload=b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=100000\nnested/child.m3u8\n".to_vec(),
                                AdmissionCase::ChildQueryPartial=>payload=String::from_utf8(payload).unwrap().replace("seg02.ts","seg02.ts?fixture=owner").into_bytes(),
                                AdmissionCase::RootCookie=>headers.push_str("Set-Cookie: fixture=scope; Path=/; HttpOnly\r\n"),
                                AdmissionCase::Malformed=>payload[7]=b'x',
                                AdmissionCase::MalformedCr=>{payload[7]=b'\r';payload.insert(8,b'x');},
                                AdmissionCase::CrLf=>payload=String::from_utf8(payload).unwrap().replace('\n',"\r\n").into_bytes(),
                                AdmissionCase::ChildUserinfo=>{
                                    payload=String::from_utf8(payload).unwrap().replace("seg00.ts",&format!("http://fixture@{address}/seg00.ts")).into_bytes();
                                },
                                AdmissionCase::FileChild=>{
                                    payload=String::from_utf8(payload).unwrap().replace("seg00.ts","file:///nonexistent/myvid-owned-fixture.ts").into_bytes();
                                },
                                AdmissionCase::Incomplete=>declared_extra=100,
                                _=>{},
                            }
                        }
                    }else if case==AdmissionCase::Nested&&path=="/nested/child.m3u8"{
                        status=200;payload=files["movie.m3u8"].clone();
                    }else if let Some(name)=if redirect{path.strip_prefix("/media/")}else if case==AdmissionCase::Nested{path.strip_prefix("/nested/")}else{path.strip_prefix('/') .map(|v|v.split('?').next().unwrap())}{
                        if let Some(data)=files.get(name).filter(|_|name.starts_with("seg")){
                            status=200;payload=data.clone();
                            if matches!(case,AdmissionCase::ChildCookie|AdmissionCase::ChildRedirectCookie)&&name=="seg00.ts"{
                                headers.push_str("Set-Cookie: fixture=scope; Path=/; HttpOnly\r\n");
                                if case==AdmissionCase::ChildRedirectCookie {
                                    status=302;payload.clear();
                                    headers.push_str(&format!("Location: http://{}/cross-origin\r\n",cross_address.unwrap()));
                                }
                            }
                        }
                    }
                    let prior=out.lock().unwrap().iter().filter(|event|event.1==path&&event.0=="GET").count();
                    let target=path=="/seg02.ts"||path=="/seg02.ts?fixture=owner";
                    let cut=target&&((prior==0&&matches!(case,AdmissionCase::ChildPartial|AdmissionCase::ChildTimeout
                        |AdmissionCase::ChildChanged|AdmissionCase::ChildChangedTimeout|AdmissionCase::ChildReplayCookie
                        |AdmissionCase::ChildReplayRedirect|AdmissionCase::ChildReplaySlow|AdmissionCase::ChildQueryPartial
                        |AdmissionCase::ChildReplayCutTwice|AdmissionCase::ChildPrefixCap))
                        ||(prior==1&&case==AdmissionCase::ChildReplayCutTwice));
                    let stall=cut&&matches!(case,AdmissionCase::ChildTimeout|AdmissionCase::ChildChangedTimeout);
                    let slow_replay=target&&prior==1&&case==AdmissionCase::ChildReplaySlow;
                    if target&&matches!(case,AdmissionCase::ChildChanged|AdmissionCase::ChildChangedTimeout){
                        if prior==1{
                            let length=payload.len();payload=files["seg01.ts"].clone();payload.resize(length,0);
                            headers.push_str("ETag: \"changed\"\r\n");
                        }else{headers.push_str("ETag: \"original\"\r\n");}
                    }
                    if target&&prior==1&&case==AdmissionCase::ChildReplayCookie{
                        headers.push_str("Set-Cookie: fixture=scope; Path=/; HttpOnly\r\n");
                    }
                    if target&&prior==1&&case==AdmissionCase::ChildReplayRedirect{
                        status=302;payload.clear();headers.push_str(&format!("Location: http://{}/cross-origin\r\n",cross_address.unwrap()));
                    }
                    out.lock().unwrap().push((method.into(),path.into(),status,auth));
                    let replacement=restart&&path=="/entry"&&method=="GET"&&root_gets==2&&status==200;
                    if replacement {
                        while !released.load(Ordering::Acquire)&&!done.load(Ordering::Acquire){
                            thread::sleep(Duration::from_millis(1));
                        }
                    }
                    let _=write!(peer,"HTTP/1.0 {status} Fixture\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n",
                        payload.len()+declared_extra);
                    if method=="GET"{
                        if slow_replay{
                            let _=peer.write_all(&payload[..100]);thread::sleep(Duration::from_secs(3));let _=peer.write_all(&payload[100..]);
                        }else{
                            let _=peer.write_all(if cut{&payload[..payload.len()/2]}else{&payload});
                            // Give the genuine five-second timeout a bounded
                            // opportunity to reopen on this sequential fixture.
                            if stall {thread::sleep(Duration::from_millis(5300));let _=peer.write_all(&payload[payload.len()/2..]);}
                        }
                    }
                    if replacement{written.store(true,Ordering::Release);}
                }
            });
            Self{url,events,stop,cross_poll,worker:Some(worker),release_restart,restart_written}
        }
        fn cross_checked(&self){
            let before=self.cross_poll.load(Ordering::Acquire);
            let deadline=Instant::now()+Duration::from_secs(1);
            while self.cross_poll.load(Ordering::Acquire)==before{
                assert!(Instant::now()<deadline,"second-hop fixture not polled");
                thread::sleep(Duration::from_millis(1));
            }
        }
        fn root_gets(&self)->usize{self.gets().iter().filter(|e|e.0=="/entry").count()}
        fn child_gets(&self)->usize{self.gets().iter().filter(|e|e.0.starts_with("/seg")).count()}
        fn gets(&self)->Vec<(String,u16,bool)>{
            self.events.lock().unwrap().iter().filter(|e|e.0=="GET").map(|e|(e.1.clone(),e.2,e.3)).collect()
        }
    }
    impl Drop for AdmittedOrigin {fn drop(&mut self){self.stop.store(true,Ordering::Release);self.worker.take().unwrap().join().unwrap();}}
    fn admitted_stream(origin:&AdmittedOrigin)->Result<crate::transport::Progressive,String>{
        match crate::transport::sniff_remote(origin.url.clone(),&AtomicBool::new(false),1024*1024)?{
            crate::transport::SniffedRemote::Media(stream)=>Ok(stream),
            _=>Err("Unexpected archive".into()),
        }
    }
    fn admitted_packets(stream:&crate::transport::Progressive)->Result<Vec<Packet>,ffmpeg::Error>{
        assert!(stream.admitted_hls());
        ffmpeg::init().unwrap();
        let seek=Arc::new(crate::seek_control::SeekControl::default());seek.begin_row(1,1);
        let _io=seek.enable_io();let revision=Arc::new(AtomicU64::new(1));
        let input=super::super::open_input(&stream.url,true,&revision,1,&seek)?;
        read_packets(input,&seek)
    }
    #[test]
    fn admitted_hls_actual_prefix_uses_one_root_and_effective_relative_children(){
        let fixture=Fixture::new();
        let expected=packets(&Origin::new(fixture.files(),"movie.m3u8",false,None));
        assert_eq!(expected.len(),96);
        for case in [AdmissionCase::Octet,AdmissionCase::CrLf,AdmissionCase::HeadRefusalRedirect]{
            let origin=AdmittedOrigin::new(fixture.files(),case);
            let stream=admitted_stream(&origin).unwrap();
            assert_eq!(admitted_packets(&stream).unwrap(),expected);
            let redirect=case==AdmissionCase::HeadRefusalRedirect;
            let mut gets=vec![("/entry".to_owned(),if redirect{302}else{200},false)];
            if redirect{gets.push(("/media/movie".into(),200,false));}
            for n in 0..4{gets.push((format!("{}seg{n:02}.ts",if redirect{"/media/"}else{"/"}),200,false));}
            assert_eq!(origin.gets(),gets,"{case:?}: no root replay or wrong relative base");
        }
    }
    #[test]
    fn admitted_hls_prefix_replays_exact_same_entity_and_nested_children(){
        let fixture=Fixture::new();
        let expected=packets(&Origin::new(fixture.files(),"movie.m3u8",false,None));
        assert_eq!(expected.len(),96);
        for case in [AdmissionCase::ChildPartial,AdmissionCase::ChildTimeout,AdmissionCase::Nested]{
            let origin=AdmittedOrigin::new(fixture.files(),case);
            let stream=admitted_stream(&origin).unwrap();
            assert_eq!(admitted_packets(&stream).unwrap(),expected,"{case:?}: exact packets");
            assert_eq!(origin.root_gets(),1,"no re-admission");
            assert!(origin.gets().iter().all(|e|!e.2));
            if case==AdmissionCase::Nested{
                assert_eq!(origin.gets().iter().map(|e|e.0.as_str()).collect::<Vec<_>>(),
                    ["/entry","/nested/child.m3u8","/nested/seg00.ts","/nested/seg01.ts","/nested/seg02.ts","/nested/seg03.ts"]);
            }else{
                assert_eq!(origin.gets().iter().map(|e|e.0.as_str()).collect::<Vec<_>>(),
                    ["/entry","/seg00.ts","/seg01.ts","/seg02.ts","/seg02.ts","/seg03.ts"]);
            }
            println!("ADMITTED_PREFIX_EXACT96 {case:?}");
        }
    }

    #[test]
    fn admitted_hls_prefix_rejects_replay_cookie_redirect_deadline_and_capability_query(){
        ffmpeg::init().unwrap();
        let fixture=Fixture::new();
        let expected=packets(&Origin::new(fixture.files(),"movie.m3u8",false,None));
        let eio=ffmpeg::Error::Other{errno:ffmpeg::error::EIO};
        let denied=ffmpeg::Error::Other{errno:ffmpeg::error::EACCES};
        for (case,replay,error) in [(AdmissionCase::ChildReplayCookie,true,denied),
            (AdmissionCase::ChildReplayRedirect,true,eio),(AdmissionCase::ChildReplaySlow,true,eio),
            (AdmissionCase::ChildQueryPartial,false,eio),(AdmissionCase::ChildReplayCutTwice,true,eio)]{
            let origin=AdmittedOrigin::new(fixture.files(),case);
            let stream=admitted_stream(&origin).unwrap();
            let seek=Arc::new(crate::seek_control::SeekControl::default());seek.begin_row(1,1);
            let _io=seek.enable_io();let revision=Arc::new(AtomicU64::new(1));
            let mut input=super::super::open_input(&stream.url,true,&revision,1,&seek).unwrap();
            let stream_index=input.streams().best(ffmpeg::media::Type::Video).unwrap().index();
            let mut actual=Vec::new();
            let started=Instant::now();
            let outcome=loop{
                let mut packet=ffmpeg::Packet::empty();
                let (result,interrupted)=super::super::read_pack(&mut packet,&mut input,&seek);
                assert!(!interrupted);
                match result{
                    Ok(())=>if packet.stream()==stream_index{actual.push((packet.pts(),packet.dts(),packet.data().unwrap().to_vec()));},
                    Err(error)=>break error,
                }
            };
            assert_eq!(outcome,error,"{case:?}");
            assert!(!actual.is_empty()&&actual.len()<72);
            assert_eq!(actual,expected[..actual.len()],"{case:?}: no mixed bytes");
            assert!(hls_child_cut(&input),"{case:?}: current row cut");
            if case==AdmissionCase::ChildReplaySlow{assert!(started.elapsed()<Duration::from_millis(2900));}
            if case==AdmissionCase::ChildReplayRedirect{origin.cross_checked();}
            let gets=origin.gets();
            assert_eq!(gets.iter().filter(|e|e.0.starts_with("/seg02.ts")).count(),if replay{2}else{1});
            assert!(gets.iter().all(|e|!e.2&&e.0!="/cross-origin"&&e.0!="/seg03.ts"));
            println!("ADMITTED_PREFIX_DENIED {case:?} packets={}",actual.len());
        }
    }

    #[test]
    fn admitted_hls_prefix_large_consumed_prefix_is_not_replayed(){
        ffmpeg::init().unwrap();
        let fixture=Fixture::new();
        let expected=packets(&Origin::new(fixture.files(),"movie.m3u8",false,None));
        let mut files=fixture.files();
        let segment=files.get_mut("seg02.ts").unwrap();
        // In-memory MPEG-TS null packets, not a large file. Half of this
        // finite response really exceeds the eight-MiB prefix budget.
        let mut null=[0xff;188];null[..4].copy_from_slice(&[0x47,0x1f,0xff,0x10]);
        while segment.len()<=16*1024*1024+188{segment.extend_from_slice(&null);}
        let origin=AdmittedOrigin::new(files,AdmissionCase::ChildPrefixCap);
        let cache=admitted_stream(&origin).unwrap();
        let seek=Arc::new(crate::seek_control::SeekControl::default());seek.begin_row(1,1);
        let _io=seek.enable_io();let revision=Arc::new(AtomicU64::new(1));
        let mut input=super::super::open_input(&cache.url,true,&revision,1,&seek).unwrap();
        let index=input.streams().best(ffmpeg::media::Type::Video).unwrap().index();
        let mut actual=Vec::new();
        let outcome=loop{
            let mut packet=ffmpeg::Packet::empty();
            let (result,interrupted)=super::super::read_pack(&mut packet,&mut input,&seek);
            assert!(!interrupted);
            match result{
                Ok(())=>if packet.stream()==index{actual.push((packet.pts(),packet.dts(),packet.data().unwrap().to_vec()));},
                Err(error)=>break error,
            }
        };
        assert_eq!(outcome,ffmpeg::Error::Other{errno:ffmpeg::error::EIO});
        assert!(actual.len()<=72&&!actual.is_empty());
        assert_eq!(actual,expected[..actual.len()]);
        assert!(hls_child_cut(&input));
        assert_eq!(origin.gets().iter().filter(|e|e.0=="/seg02.ts").count(),1);
        assert!(origin.gets().iter().all(|e|!e.2&&e.0!="/seg03.ts"));
        println!("ADMITTED_PREFIX_CAP_DENIED packets={}",actual.len());
    }

    #[test]
    fn admitted_hls_prefix_cancelled_reopen_has_no_stale_failure_or_next_child(){
        ffmpeg::init().unwrap();
        let fixture=Fixture::new();
        let origin=AdmittedOrigin::new(fixture.files(),AdmissionCase::ChildReplaySlow);
        let stream=admitted_stream(&origin).unwrap();
        let seek=Arc::new(crate::seek_control::SeekControl::default());seek.begin_row(1,1);
        let _io=seek.enable_io();let revision=Arc::new(AtomicU64::new(1));
        let mut input=super::super::open_input(&stream.url,true,&revision,1,&seek).unwrap();
        let events=origin.events.clone();let newer=revision.clone();
        let cancel=thread::spawn(move||{
            let deadline=Instant::now()+Duration::from_secs(3);
            while events.lock().unwrap().iter().filter(|e|e.1=="/seg02.ts"&&e.0=="GET").count()<2{
                assert!(Instant::now()<deadline,"no actual replay to cancel");
                thread::sleep(Duration::from_millis(1));
            }
            newer.store(2,Ordering::Release);
        });
        let started=Instant::now();
        loop{
            let mut packet=ffmpeg::Packet::empty();
            let (result,interrupted)=super::super::read_pack(&mut packet,&mut input,&seek);
            if interrupted||result.is_err(){break;}
        }
        cancel.join().unwrap();
        assert!(started.elapsed()<Duration::from_millis(1500));
        assert!(!hls_child_cut(&input),"superseded owner cannot mark failure");
        assert!(origin.gets().iter().all(|e|!e.2&&e.0!="/seg03.ts"));
    }

    #[test]
    fn admitted_hls_protected_or_invalid_root_and_child_fail_closed(){
        let fixture=Fixture::new();
        for case in [AdmissionCase::RootCookie,AdmissionCase::RedirectCookie,AdmissionCase::Userinfo,AdmissionCase::RootRefusal]{
            let origin=AdmittedOrigin::new(fixture.files(),case);
            let err=admitted_stream(&origin).err().expect("protected or refused root admitted");
            if case!=AdmissionCase::RootRefusal{assert!(err.contains("Authenticated adaptive manifests"),"{case:?}");}
            let gets=origin.gets();
            assert_eq!(gets.len(),if case==AdmissionCase::RedirectCookie{2}else{1});
            assert!(gets.iter().all(|e|!e.0.contains("seg")));
        }
        for case in [AdmissionCase::Malformed,AdmissionCase::MalformedCr]{
            let malformed=AdmittedOrigin::new(fixture.files(),case);
            let stream=admitted_stream(&malformed).unwrap();assert!(!stream.admitted_hls());
            let seek=Arc::new(crate::seek_control::SeekControl::default());seek.begin_row(1,1);
            let _io=seek.enable_io();let revision=Arc::new(AtomicU64::new(1));
            let input=super::super::open_input(&stream.url,false,&revision,1,&seek);
            assert!(input.is_err(),"malformed marker must not force the HLS parser");
            assert_eq!(malformed.gets().len(),1);
        }
        for case in [AdmissionCase::ChildCookie,AdmissionCase::ChildRedirectCookie,AdmissionCase::ChildUserinfo,AdmissionCase::FileChild,AdmissionCase::Incomplete]{
            let origin=AdmittedOrigin::new(fixture.files(),case);
            let stream=admitted_stream(&origin).unwrap();
            assert!(admitted_packets(&stream).is_err(),"{case:?} was not rejected");
            if case==AdmissionCase::ChildRedirectCookie{origin.cross_checked();}
            let gets=origin.gets();
            assert_eq!(gets[0],("/entry".into(),200,false));
            assert!(gets.iter().all(|e|!e.2),"credential sent to child");
            assert!(gets.iter().all(|e|e.0=="/entry"||matches!(case,AdmissionCase::ChildCookie|AdmissionCase::ChildRedirectCookie)&&e.0=="/seg00.ts"),"{case:?}: unexpected child");
            if case==AdmissionCase::ChildCookie||case==AdmissionCase::ChildRedirectCookie {
                assert_eq!(gets.len(),2,"{case:?}: no child retry or second hop");
            }
        }
        unsafe{
            let target=c"http://example.invalid/a/seg.ts";
            let mut opts=ffmpeg::Dictionary::new();opts.set("headers","Cookie: fixture=x\r\n");
            let mut raw=opts.disown();
            assert!(protected_child(target.as_ptr(),&mut raw));
            drop(ffmpeg::Dictionary::own(raw));
            let mut opts=ffmpeg::Dictionary::new();opts.set("cookies","fixture=x; Path=/other; Domain=example.invalid");
            let mut raw=opts.disown();
            assert!(protected_child(target.as_ptr(),&mut raw));
            drop(ffmpeg::Dictionary::own(raw));
            assert!(protected_child(c"file:///nonexistent/fixture.ts".as_ptr(),ptr::null_mut()));
            assert!(protected_child(c"http://fixture@example.invalid/seg.ts".as_ptr(),ptr::null_mut()));
        }
    }
    #[test]
    #[ignore = "requires isolated HOME/network and software-only decoder"]
    fn admitted_hls_full_player_adapter_after_head_refusal(){
        // This test must run with an owned private HOME/network and software
        // decoder; it exercises the actual actor + selected-source adapter,
        // not a direct demux helper or a physical user session.
        assert_eq!(std::env::var("MYVID_QUIET_TEST").as_deref(),Ok("1"));
        assert_eq!(std::env::var("MYVID_HWDEC").as_deref(),Ok("software"));
        let fixture=Fixture::new();
        let origin=AdmittedOrigin::new(fixture.files(),AdmissionCase::HeadRefusalRedirect);
        struct Player(*mut c_void);impl Drop for Player{fn drop(&mut self){crate::my_drop(self.0)}}
        let player=Player(crate::my_new());assert!(!player.0.is_null());
        let source=CString::new(origin.url.clone()).unwrap();
        assert_eq!(unsafe{crate::my_open_sources(player.0,&source.as_ptr(),1,false)},0);
        let prop=|key:&CStr|{let raw=crate::my_prop(player.0,key.as_ptr());
            assert!(!raw.is_null());let value=unsafe{CStr::from_ptr(raw)}.to_string_lossy().into_owned();crate::my_free(raw);value};
        let deadline=Instant::now()+Duration::from_secs(15);
        while prop(c"playback-eof")!="yes"{
            assert!(Instant::now()<deadline,"actor failed to finish the admitted HLS fixture");
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(prop(c"decoded-video-frames"),"96");
        assert_eq!(prop(c"video-packets"),"96");
        assert_eq!(prop(c"cache-kind"),"adaptive");
        {
            let events=origin.events.lock().unwrap();
            assert!(events.iter().any(|e|e.0=="HEAD"&&e.1=="/entry"&&e.2==405));
            assert_eq!(events.iter().filter(|e|e.0=="GET"&&e.1=="/media/movie").count(),1);
            assert_eq!(events.iter().filter(|e|e.0=="GET"&&e.1.starts_with("/media/seg")).count(),4);
        }
        struct Reader(*mut c_void);impl Drop for Reader{fn drop(&mut self){unsafe{crate::ui_snapshot::my_ui_snapshot_drop(self.0)}}}
        let reader=Reader(crate::ui_snapshot::my_ui_snapshot_new());assert!(!reader.0.is_null());
        for (case,expected) in [
            (AdmissionCase::RootCookie,"Authenticated adaptive manifests"),
            (AdmissionCase::ChildCookie,"Adaptive child could not be opened safely"),
        ]{
            let protected=AdmittedOrigin::new(fixture.files(),case);
            let source=CString::new(protected.url.clone()).unwrap();
            assert_eq!(unsafe{crate::my_open_sources(player.0,&source.as_ptr(),1,false)},0);
            let deadline=Instant::now()+Duration::from_secs(5);
            loop{
                let status=unsafe{crate::ui_snapshot::status_slice_for_test(player.0,reader.0)};
                if status.as_deref().is_some_and(|status|status.contains(expected)){break}
                assert!(Instant::now()<deadline,"{case:?}: missing explicit safety status");
                thread::sleep(Duration::from_millis(20));
            }
            assert_eq!(protected.gets().len(),if case==AdmissionCase::RootCookie{1}else{2});
        }
    }

    #[test]
    #[ignore = "run alone with owned private HOME/network and 16 MiB cache"]
    fn admitted_hls_reclaimed_row_explicit_restart_and_supersession(){
        assert_eq!(std::env::var("MYVID_QUIET_TEST").as_deref(),Ok("1"));
        assert_eq!(std::env::var("MYVID_HWDEC").as_deref(),Ok("software"));
        assert_eq!(std::env::var("MYVID_COMPRESSED_CACHE_MIB").as_deref(),Ok("16"));
        assert_eq!(std::env::var("MYVID_TEST_ADAPTIVE_RESTART_ROW").as_deref(),Ok("1"));
        struct Actor(*mut c_void);
        impl Drop for Actor{fn drop(&mut self){crate::my_drop(self.0);}}
        impl Actor{
            fn prop(&self,key:&CStr)->String{
                let raw=crate::my_prop(self.0,key.as_ptr());
                let text=unsafe{CStr::from_ptr(raw)}.to_string_lossy().into_owned();
                crate::my_free(raw);text
            }
            fn command(&self,a:&CStr,b:&CStr,c:&CStr){
                assert_eq!(crate::my_cmd(self.0,a.as_ptr(),b.as_ptr(),c.as_ptr()),0);
            }
            fn wait(&self,description:&str,condition:impl Fn()->bool){
                let deadline=Instant::now()+Duration::from_secs(8);
                while !condition(){
                    assert!(Instant::now()<deadline,"{description}; row {} restart {} path {} seek {}",
                        self.prop(c"playlist-pos"),self.prop(c"restart-state"),self.prop(c"path"),self.prop(c"seek-outcome"));
                    thread::sleep(Duration::from_millis(15));
                }
            }
            fn identity(&self)->[String;3]{[self.prop(c"test-active-row-id"),self.prop(c"test-active-group-row"),self.prop(c"test-active-group-selection")]}
        }
        for case in [AdmissionCase::ExplicitRestart,AdmissionCase::SupersededRestart]{
            let fixture=Fixture::new();
            let origin=AdmittedOrigin::new(fixture.files(),case);
            let old_caption=fixture.0.join("owned.srt");
            fs::write(&old_caption,"1\n00:00:00,000 --> 00:00:07,000\nOwned caption\n").unwrap();
            let second=fixture.0.join("seg00.ts");
            let actor=Actor(crate::my_new());assert!(!actor.0.is_null());
            let source=CString::new(origin.url.clone()).unwrap();
            assert_eq!(unsafe{crate::my_open_sources(actor.0,&source.as_ptr(),1,false)},0);
            actor.wait("original adaptive video",||actor.prop(c"cache-kind")=="adaptive"&&
                actor.prop(c"time-pos").parse::<f64>().is_ok_and(|t|t>=0.5));
            actor.command(c"set",c"pause",c"yes");actor.wait("old paused",||actor.prop(c"pause")=="yes");
            let caption=CString::new(old_caption.to_str().unwrap()).unwrap();
            actor.command(c"sub-add",&caption,c"select");
            actor.wait("external selected and settled",||actor.prop(c"sid").parse::<usize>().is_ok_and(|id|id>=1_000_000)
                &&actor.prop(c"seek-pending")!="yes"&&actor.prop(c"time-pos").parse::<f64>().is_ok_and(|t|t>=0.5));
            let sid=actor.prop(c"sid");
            let identity=actor.identity();
            assert!(identity.iter().all(|s|!s.is_empty()),"stable row and group receipts");
            let old_path=actor.prop(c"path");
            assert!(crate::transport::admitted_hls_origin(&old_path).is_some());
            let local=CString::new(second.to_str().unwrap()).unwrap();
            assert_eq!(crate::my_enqueue(actor.0,local.as_ptr(),false),0);
            actor.wait("second queued",||actor.prop(c"playlist-count")=="2");
            actor.command(c"playlist-next",c"",c"");
            actor.wait("second local",||actor.prop(c"playlist-pos")=="1"&&actor.prop(c"path")==second.to_str().unwrap());
            actor.command(c"set",c"pause",c"yes");
            actor.wait("second paused",||actor.prop(c"pause")=="yes");
            assert_eq!(actor.prop(c"sid"),"no","previous row controls differ");
            assert!(crate::transport::test_reclaim_parked_hls(&old_path),"actual parked root lost its cache page under pressure");
            actor.command(c"playlist-prev",c"",c"");
            actor.wait("reclaimed row asks restart",||actor.prop(c"playlist-pos")=="0"&&actor.prop(c"restart-state")=="failed");
            let target=actor.prop(c"time-pos").parse::<f64>().unwrap();
            assert!(target>=0.5);assert_eq!(actor.identity(),identity);
            assert_eq!(origin.root_gets(),1,"revisit must not replay the root");
            let before_children=origin.child_gets();
            assert_eq!(crate::my_restart(actor.0),0);
            actor.wait("explicit restart root admitted",||origin.root_gets()==2&&actor.prop(c"test-adaptive-restart-pending")=="yes");
            assert_eq!(crate::my_restart(actor.0),0,"duplicate click while one receipt owns restart");
            if case==AdmissionCase::SupersededRestart {
                actor.command(c"playlist-next",c"",c"");
                actor.wait("superseding row cancels restart",||actor.prop(c"playlist-pos")=="1"&&
                    actor.prop(c"path")==second.to_str().unwrap()&&actor.prop(c"test-adaptive-restart-pending")=="no");
                origin.release_restart.store(true,Ordering::Release);
                actor.wait("stale origin completed",||origin.restart_written.load(Ordering::Acquire));
                // The old worker's cancellation wait is bounded to 100ms;
                // give the late response its complete retirement interval.
                thread::sleep(Duration::from_millis(150));
                assert_eq!(actor.prop(c"playlist-pos"),"1");
                assert_eq!(actor.prop(c"path"),second.to_str().unwrap());
                assert_eq!(origin.root_gets(),2);
                assert_eq!(origin.child_gets(),before_children,"superseded root cannot open any child");
            }else{
                origin.release_restart.store(true,Ordering::Release);
                actor.wait("same row restart scanned to target",||actor.prop(c"playlist-pos")=="0"&&
                    actor.prop(c"restart-state").is_empty()&&actor.prop(c"seek-outcome")=="presented");
                assert_eq!(actor.identity(),identity,"stable row and group must survive replacement");
                assert_ne!(actor.prop(c"path"),old_path);
                assert_eq!(actor.prop(c"cache-kind"),"adaptive");
                assert_eq!(actor.prop(c"sid"),sid,"preserve the selected external subtitle, not other row controls");
                assert_eq!(actor.prop(c"pause"),"yes","explicit restart restores a paused target");
                assert!((actor.prop(c"time-pos").parse::<f64>().unwrap()-target).abs()<0.13);
                assert_eq!(origin.root_gets(),2,"exactly one additional explicit representation GET");
            }
            assert_eq!(actor.prop(c"playlist-count"),"2");
            drop(actor);
            crate::transport::select_playback_cache(None);
        }
    }

    #[test]
    fn hls_nonrange_partial_child_is_not_a_successful_eof_or_later_packet() {
        let fixture=Fixture::new();
        let healthy=Origin::new(fixture.files(),"movie.m3u8",false,None);
        let expected=packets(&healthy);assert_eq!(expected.len(),96);drop(healthy);
        let origin=Origin::new(fixture.files(),"movie.m3u8",false,Some(Fault{status:0,remaining:Some(1)}));
        let seek=Arc::new(crate::seek_control::SeekControl::default());seek.begin_row(1,1);
        let _io=seek.enable_io();let revision=Arc::new(AtomicU64::new(1));
        let mut input=super::super::open_input(&origin.url,true,&revision,1,&seek).unwrap();
        let stream=input.streams().best(ffmpeg::media::Type::Video).unwrap().index();
        let mut actual=Vec::new();
        loop{
            let mut packet=ffmpeg::Packet::empty();
            let (result,interrupted)=super::super::read_pack(&mut packet,&mut input,&seek);
            assert!(!interrupted);
            match result {
                Ok(())=>if packet.stream()==stream{actual.push((packet.pts(),packet.dts(),packet.data().unwrap().to_vec()));},
                Err(error)=>{assert_eq!(i32::from(error),io_error(),"truncated child was swallowed as EOF");break},
            }
        }
        assert!(!actual.is_empty()&&actual.len()<72,"later segment must not publish after incomplete child");
        assert_eq!(actual,expected[..actual.len()],"no duplicate or corrupt published prefix");
        assert!(hls_child_cut(&input));assert_eq!(segment_events(&origin),[200]);
        // A normal read cannot erase the old cut. Only an explicit
        // actor-owned new timeline can retire it.
        begin(&input);assert_eq!(finish(&input,Ok(())).unwrap_err(),ffmpeg::Error::Other{errno:ffmpeg::error::EIO});
        let next=expected[actual.len()].0.unwrap();
        begin_seek(&input);
        let result=unsafe{ffi::av_seek_frame(input.as_mut_ptr(),stream as i32,next,ffi::AVSEEK_FLAG_BACKWARD)};
        end_seek(&input);
        assert_eq!(finish(&input,if result<0{Err(result.into())}else{Ok(())}),Ok(()),
            "explicit seek must establish a new timeline on this owned VOD");
        assert!(!hls_child_cut(&input));
        let mut resumed=Vec::new();
        loop{
            let mut packet=ffmpeg::Packet::empty();
            let (result,interrupted)=super::super::read_pack(&mut packet,&mut input,&seek);
            assert!(!interrupted);
            match result{
                Ok(())=>if packet.stream()==stream&&packet.pts().is_some_and(|pts|pts>=next){
                    resumed.push((packet.pts(),packet.dts(),packet.data().unwrap().to_vec()));},
                Err(ffmpeg::Error::Eof)=>break,
                Err(error)=>panic!("explicit seek child failed: {error}"),
            }
        }
        assert_eq!(resumed,expected[actual.len()..],"explicit timeline seek suffix, no duplicate or changed packet");
        assert_eq!(segment_events(&origin),[200,200],"one explicit segment re-open, no blind read retry");
        drop(input);
        let origin=AdmittedOrigin::new(fixture.files(),AdmissionCase::ChildChanged);
        let stream=admitted_stream(&origin).unwrap();
        assert_eq!(admitted_packets(&stream).unwrap_err(),ffmpeg::Error::InvalidData);
        assert_eq!(origin.gets().iter().filter(|event|event.0=="/seg02.ts").count(),2);
        assert!(origin.gets().iter().all(|event|!event.2));
    }

    #[test]
    fn hls_timeout_child_preserves_exact_error_and_never_false_eof(){
        let fixture=Fixture::new();
        let healthy=Origin::new(fixture.files(),"movie.m3u8",false,None);
        let expected=packets(&healthy);assert_eq!(expected.len(),96);drop(healthy);
        let timed_out=ffmpeg::Error::Other{errno:ffmpeg::error::ETIMEDOUT};
        let mut traces=Vec::new();
        for admitted in [false,true]{
            let direct=(!admitted).then(||Origin::new(fixture.files(),"movie.m3u8",false,Some(Fault{status:STALL_RESPONSE,remaining:Some(1)})));
            let unknown=admitted.then(||AdmittedOrigin::new(fixture.files(),AdmissionCase::ChildChangedTimeout));
            let cache=unknown.as_ref().map(|origin|admitted_stream(origin).unwrap());
            let path=direct.as_ref().map(|origin|origin.url.as_str()).or_else(||cache.as_ref().map(|stream|stream.url.as_str())).unwrap();
            let seek=Arc::new(crate::seek_control::SeekControl::default());seek.begin_row(1,1);
            let _io=seek.enable_io();let revision=Arc::new(AtomicU64::new(1));
            let mut input=super::super::open_input(path,true,&revision,1,&seek).unwrap();
            let stream=input.streams().best(ffmpeg::media::Type::Video).unwrap().index();
            let mut actual=Vec::new();
            let outcome=loop{
                let mut packet=ffmpeg::Packet::empty();
                let (result,interrupted)=super::super::read_pack(&mut packet,&mut input,&seek);
                assert!(!interrupted);
                match result{
                    Ok(())=>if packet.stream()==stream{actual.push((packet.pts(),packet.dts(),packet.data().unwrap().to_vec()));},
                    Err(error)=>break error,
                }
            };
            let sticky=hls_child_cut(&input);
            println!("HLS_TIMEOUT_TRACE admitted={admitted} packets={} error={} sticky={sticky}",actual.len(),i32::from(outcome));
            // Observe both real routes before failing the old baseline.
            let wanted=if admitted{ffmpeg::Error::InvalidData}else{timed_out};
            traces.push((actual.len(),outcome,sticky,wanted));
            if outcome==wanted{
                assert!(!actual.is_empty()&&actual.len()<72);
                assert_eq!(actual,expected[..actual.len()],"no later packet or duplicate prefix");
                begin(&input);assert_eq!(finish(&input,Ok(())).unwrap_err(),wanted);
                {
                    let next=expected[actual.len()].0.unwrap();begin_seek(&input);
                    let result=unsafe{ffi::av_seek_frame(input.as_mut_ptr(),stream as i32,next,ffi::AVSEEK_FLAG_BACKWARD)};end_seek(&input);
                    assert_eq!(finish(&input,if result<0{Err(result.into())}else{Ok(())}),Ok(()));
                    assert!(!hls_child_cut(&input));
                    let resumed=read_packets(input,&seek).unwrap().into_iter().filter(|p|p.0.is_some_and(|pts|pts>=next)).collect::<Vec<_>>();
                    assert_eq!(resumed,expected[actual.len()..],"explicit new timeline does not duplicate the old prefix");
                    if let Some(origin)=direct.as_ref(){assert_eq!(segment_events(origin),[200,200]);}
                }
            }else{drop(input);}
            if let Some(origin)=unknown.as_ref(){assert_eq!(origin.root_gets(),1);assert_eq!(origin.gets().iter().filter(|event|event.0=="/seg02.ts").count(),3);assert!(origin.gets().iter().all(|e|!e.2));}
        }
        assert!(traces.iter().all(|(count,error,sticky,wanted)|*count<72&&error==wanted&&*sticky),"actual HLS swallowed timeout: {traces:?}");
    }

    #[test]
    fn hls_verified_range_timeout_recovers_exact_packets_without_cut(){
        let fixture=Fixture::new();let expected=packets(&Origin::new(fixture.files(),"movie.m3u8",false,None));
        let ranged=Origin::with_range(fixture.files(),"movie.m3u8",false,Some(Fault{status:STALL_RESPONSE,remaining:Some(1)}),true);
        assert_eq!(packets(&ranged),expected);
        assert_eq!(segment_events(&ranged),[206,206]);
        assert_eq!(ranged.resume_offset.load(Ordering::Acquire),fixture.files()["seg02.ts"].len() as u64/2);
        println!("HLS_TIMEOUT_VERIFIED_RANGE_EXACT96 offset={}",ranged.resume_offset.load(Ordering::Acquire));
    }

    #[test]
    #[ignore = "requires private HOME/network and software-only decoder"]
    fn hls_partial_actor_stops_on_current_row_with_real_status() {hls_incomplete_actor(false);}

    #[test]
    #[ignore = "requires private HOME/network and software-only decoder"]
    fn hls_timeout_actor_stops_on_current_row_with_real_status() {hls_incomplete_actor(true);}

    fn hls_incomplete_actor(timed_out:bool){
        assert_eq!(std::env::var("MYVID_QUIET_TEST").as_deref(),Ok("1"));
        assert_eq!(std::env::var("MYVID_HWDEC").as_deref(),Ok("software"));
        struct Player(*mut c_void);impl Drop for Player{fn drop(&mut self){crate::my_drop(self.0)}}
        struct Reader(*mut c_void);impl Drop for Reader{fn drop(&mut self){unsafe{crate::ui_snapshot::my_ui_snapshot_drop(self.0)}}}
        for admitted in [false,true] {
            let fixture=Fixture::new();
            let direct=(!admitted).then(||Origin::new(fixture.files(),"movie.m3u8",false,Some(Fault{status:if timed_out{STALL_RESPONSE}else{0},remaining:Some(1)})));
            let unknown=admitted.then(||AdmittedOrigin::new(fixture.files(),if timed_out{AdmissionCase::ChildChangedTimeout}else{AdmissionCase::ChildChanged}));
            let source=CString::new(direct.as_ref().map(|o|o.url.as_str()).or_else(||unknown.as_ref().map(|o|o.url.as_str())).unwrap()).unwrap();
            let queued=CString::new(fixture.0.join("seg00.ts").to_str().unwrap()).unwrap();
            let items=[source.as_ptr(),queued.as_ptr()];
            let player=Player(crate::my_new());assert!(!player.0.is_null());
            let reader=Reader(crate::ui_snapshot::my_ui_snapshot_new());assert!(!reader.0.is_null());
            assert_eq!(unsafe{crate::my_open_sources(player.0,items.as_ptr(),items.len(),false)},0);
            let prop=|key:&CStr|{
                let raw=crate::my_prop(player.0,key.as_ptr());assert!(!raw.is_null());
                let text=unsafe{CStr::from_ptr(raw)}.to_string_lossy().into_owned();crate::my_free(raw);text
            };
            let deadline=Instant::now()+Duration::from_secs(if timed_out{20}else{12});
            loop{
                let status=unsafe{crate::ui_snapshot::status_slice_for_test(player.0,reader.0)};
                if status.as_deref().is_some_and(|s|s.contains(if admitted{"Stream interrupted (response changed)"}else if timed_out{"Stream interrupted (response timed out)"}else{"Stream interrupted (incomplete response)"})){break;}
                assert!(Instant::now()<deadline,"{admitted}: missing actual incomplete response status");
                thread::sleep(Duration::from_millis(20));
            }
            assert_eq!(prop(c"pause"),"yes");
            assert_eq!(prop(c"playback-eof"),"no");
            assert_eq!(prop(c"playlist-pos"),"0");
            assert_eq!(prop(c"playlist-count"),"2");
            let count=prop(c"decoded-video-frames").parse::<u64>().unwrap();
            assert!(count>0&&count<72);
            let position=prop(c"time-pos");
            thread::sleep(Duration::from_millis(250));
            assert_eq!(prop(c"time-pos"),position);
            assert_eq!(prop(c"decoded-video-frames"),count.to_string());
            assert_eq!(prop(c"playlist-pos"),"0");
            if let Some(origin)=direct.as_ref(){assert_eq!(segment_events(origin),[200]);}
            if let Some(origin)=unknown.as_ref(){assert_eq!(origin.gets().iter().filter(|e|e.0=="/seg02.ts").count(),2);}
        }
    }

    #[test]
    fn hls_http_child_retry_exact_packets_and_no_complete_refusal_retry(){
        let fixture=Fixture::new();
        let healthy=Origin::new(fixture.files(),"movie.m3u8",false,None);
        let expected=packets(&healthy);assert_eq!(expected.len(),96);
        drop(healthy);
        // Named and extensionless direct HLS open the exact same segment.
        for path in ["movie.m3u8","manifest"]{
            let origin=Origin::new(fixture.files(),path,false,Some(Fault{status:503,remaining:Some(1)}));
            let actual=packets(&origin);
            assert_eq!(actual,expected,"{path}: no lost or duplicate packets");
            assert_eq!(segment_events(&origin),[503,200],"{path}: same child retry");
        }
        for status in [401,403,404]{
            let origin=Origin::new(fixture.files(),"movie.m3u8",false,Some(Fault{status,remaining:None}));
            let actual=packets(&origin);
            assert_eq!(segment_events(&origin),[status],"complete refusal must not be retried");
            assert_eq!(actual.len(),72,"existing HLS final-child policy");
        }
        let origin=Origin::new(fixture.files(),"movie.m3u8",false,Some(Fault{status:503,remaining:None}));
        let actual=packets(&origin);
        assert_eq!(segment_events(&origin),[503,503,503],"bounded child budget");
        assert_eq!(actual.len(),72,"preserve HLS policy after exhausted retry");
    }

    #[test]
    fn hls_live_expired_segment_preserves_existing_gap_policy(){
        let fixture=Fixture::new();
        let healthy=Origin::new(fixture.files(),"movie.m3u8",true,None);
        let expected=packets(&healthy);assert_eq!(expected.len(),72);
        drop(healthy);
        let origin=Origin::new(fixture.files(),"movie.m3u8",true,Some(Fault{status:404,remaining:None}));
        let actual=packets(&origin);
        assert_eq!(segment_events(&origin),[404]);
        assert_eq!(actual.len(),48,"live gap must not become a fatal DASH receipt");
        assert_eq!(actual.first(),expected.first());
        assert_eq!(actual.last(),expected.last());
    }
}
