//! DASH demuxers can silently skip a failed child fragment. Give their HTTP
//! opens a bounded retry policy, and carry the exhausted DASH failure back
//! through the enclosing demux operation. HLS also needs transport options
//! on its own HTTP child opens; retain its existing live-gap/error policy.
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
    enabled: AtomicBool, // DASH-only fatal child tracking
    hls_http_source: bool,
    failed: AtomicI32,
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
    if format == Some(b"dash".as_slice()) {
        state.enabled.store(true, Ordering::Release);
    }
    // A nominal .mpd endpoint can redirect to an actual HLS demuxer.
    // Its child opens must not inherit the DASH-only fatal receipt.
    let dash = !hls && state.enabled.load(Ordering::Acquire);
    if (!dash && !hls)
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
            hls_http_source: http_url(path.as_bytes()),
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
    state(input).is_some_and(|s| s.enabled.load(Ordering::Acquire)
        && unsafe { (*input.as_ptr()).iformat.as_ref().filter(|f| !f.name.is_null())
            .is_none_or(|f| CStr::from_ptr(f.name).to_bytes() != b"hls") })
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

    #[derive(Clone,Copy)]
    struct Fault { status:u16, remaining:Option<usize> }
    type Event=(String,u16);
    struct Origin {
        url:String, events:Arc<Mutex<Vec<Event>>>,
        stop:Arc<AtomicBool>, worker:Option<thread::JoinHandle<()>>,
    }
    impl Origin {
        fn new(files:HashMap<String,Vec<u8>>, path:&str, live:bool, mut fault:Option<Fault>)->Self {
            let listener=TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let url=format!("http://{}/{}",listener.local_addr().unwrap(),path);
            let events=Arc::new(Mutex::new(Vec::new()));
            let stop=Arc::new(AtomicBool::new(false));
            let (out,done)=(events.clone(),stop.clone());
            let path=path.to_owned();
            let worker=thread::spawn(move|| {
                let mut manifest_reads=0;
                while !done.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((peer,_))=>Self::serve(peer,&files,&path,live,&mut manifest_reads,&mut fault,&out),
                        Err(e) if e.kind()==std::io::ErrorKind::WouldBlock=>thread::sleep(Duration::from_millis(1)),
                        Err(e)=>panic!("{e}"),
                    }
                }
            });
            Self{url,events,stop,worker:Some(worker)}
        }
        fn serve(mut peer:TcpStream,files:&HashMap<String,Vec<u8>>,path:&str,live:bool,
            manifest_reads:&mut usize,fault:&mut Option<Fault>,events:&Mutex<Vec<Event>>) {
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
            if let Some(status)=status {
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
            events.lock().unwrap().push((route.into(),200));
            let mime=if is_manifest{"application/vnd.apple.mpegurl"}else{"video/mp2t"};
            if write!(peer,"HTTP/1.0 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",data.len()).is_ok(){
                let _=peer.write_all(data);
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
        let mut input=super::super::open_input(&origin.url,true,&revision,1,&seek).unwrap();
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
                Err(e)=>panic!("HLS demux: {e}"),
            }
        }
        out
    }
    fn segment_events(origin:&Origin)->Vec<u16>{
        origin.events.lock().unwrap().iter().filter(|(path,_)|path=="seg02.ts").map(|(_,s)|*s).collect()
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
