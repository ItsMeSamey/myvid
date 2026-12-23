//! DASH demuxers can silently skip a failed child fragment. Give their HTTP
//! opens a bounded retry policy, and carry the exhausted failure back through
//! the enclosing demux operation instead of publishing a later frame as exact.
use ffmpeg_next::{self as ffmpeg, ffi, format::context::Input};
use std::{
    ffi::{c_char, c_int, CStr, CString},
    ptr,
    sync::{
        atomic::{AtomicBool, AtomicI32, Ordering},
        Arc,
    },
};

type IoOpen = unsafe extern "C" fn(
    *mut ffi::AVFormatContext,
    *mut *mut ffi::AVIOContext,
    *const c_char,
    c_int,
    *mut *mut ffi::AVDictionary,
) -> c_int;

struct DashIo {
    original: IoOpen,
    enabled: AtomicBool,
    failed: AtomicI32,
}

fn dash_name(path: &str) -> bool {
    path.split(['?', '#'])
        .next()
        .is_some_and(|p| p.rsplit_once('.').is_some_and(|(_, e)| e.eq_ignore_ascii_case("mpd")))
}

pub(super) fn candidate(path: &str, direct: bool) -> bool {
    // Extensionless adaptive HTTP endpoints may also be DASH. For those,
    // install a pass-through hook which enables itself only when the
    // enclosing FFmpeg demuxer's type is known to be DASH.
    dash_name(path)
        || (direct
            && !path.split(['?', '#']).next().is_some_and(|p|
                p.rsplit_once('.').is_some_and(|(_, e)| e.eq_ignore_ascii_case("m3u8"))))
}

fn http_url(url: &[u8]) -> bool {
    url.get(..7).is_some_and(|p| p.eq_ignore_ascii_case(b"http://"))
        || url.get(..8).is_some_and(|p| p.eq_ignore_ascii_case(b"https://"))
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
    if !state.enabled.load(Ordering::Acquire) {
        let format = (*ctx).iformat;
        if !format.is_null() && !(*format).name.is_null()
            && CStr::from_ptr((*format).name).to_bytes() == b"dash"
        {
            state.enabled.store(true, Ordering::Release);
        }
    }
    if !state.enabled.load(Ordering::Acquire)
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
        (c"reconnect", c"1", 0),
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
    if result >= 0 {
        // Preserve the original FFmpeg open/close pair, interrupt callback,
        // protocol whitelist/blacklist, and every unrelated child option.
        result = (state.original)(ctx, pb, url, flags, dict);
    }
    if options.is_null() {
        ffi::av_dict_free(&mut local);
    }
    if result < 0 {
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
    mut closure: F,
    options: ffmpeg::Dictionary<'_>,
) -> Result<Input, ffmpeg::Error>
where
    F: FnMut() -> bool + Send + 'static,
{
    let cpath = CString::new(path).map_err(|_| ffmpeg::Error::InvalidData)?;
    unsafe {
        let mut ctx = ffi::avformat_alloc_context();
        if ctx.is_null() {
            return Err(ffmpeg::Error::Other { errno: ffmpeg::error::ENOMEM });
        }
        let Some(original)=(*ctx).io_open.filter(|_| (*ctx).opaque.is_null()) else {
            ffi::avformat_free_context(ctx);
            return ffmpeg::format::input_with_interrupt_and_dictionary(path, closure, options);
        };
        let guard = Arc::new(DashIo {
            original,
            enabled: AtomicBool::new(dash_name(path)),
            failed: AtomicI32::new(0),
        });
        (*ctx).opaque = Arc::as_ptr(&guard).cast_mut().cast();
        (*ctx).io_open = Some(io_open);
        let keep_alive = Arc::clone(&guard);
        let interrupt = ffmpeg::util::interrupt::new(Box::new(move || {
            let _keep = &keep_alive;
            closure()
        }));
        (*ctx).interrupt_callback = interrupt.interrupt;
        let mut opts = options.disown();
        let result = ffi::avformat_open_input(&mut ctx, cpath.as_ptr(), ptr::null_mut(), &mut opts);
        drop(ffmpeg::Dictionary::own(opts));
        if result < 0 {
            return Err(result.into());
        }
        let result = ffi::avformat_find_stream_info(ctx, ptr::null_mut());
        let child_failure = guard.failed.swap(0, Ordering::AcqRel);
        if result < 0 || child_failure < 0 {
            ffi::avformat_close_input(&mut ctx);
            return Err(if child_failure < 0 { child_failure.into() } else { result.into() });
        }
        Ok(Input::wrap_with_interrupt(ctx, interrupt.guard))
    }
}

pub(super) fn enabled(input: &Input) -> bool {
    state(input).is_some_and(|s| s.enabled.load(Ordering::Acquire))
}

pub(super) fn begin(input: &Input) {
    if let Some(s) = state(input) {
        s.failed.store(0, Ordering::Release);
    }
}

pub(super) fn finish<T>(input: &Input, result: Result<T, ffmpeg::Error>) -> Result<T, ffmpeg::Error> {
    if let Some(s) = state(input) {
        let failed = s.failed.swap(0, Ordering::AcqRel);
        if failed < 0 && !matches!(result, Err(ffmpeg::Error::Exit)) {
            return Err(failed.into());
        }
    }
    result
}
