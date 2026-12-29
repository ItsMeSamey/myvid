use super::*;
use std::{
    collections::HashMap,
    net::TcpStream,
    sync::{atomic::AtomicBool, Arc, Mutex},
};

struct Fault {
    route: String,
    // None is a persistent failure, Some(n) fails the next n GETs.
    remaining: Option<usize>,
}
struct Origin {
    root: String,
    fault: Arc<Mutex<Option<Fault>>>,
    requests: Arc<Mutex<Vec<(String, String, u16)>>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Origin {
    fn new(path: &Path, latency_ms: u64) -> Self {
        let files: HashMap<String, Vec<u8>> = std::fs::read_dir(path)
            .unwrap()
            .map(|f| {
                let f = f.unwrap();
                (
                    format!("/{}", f.file_name().into_string().unwrap()),
                    std::fs::read(f.path()).unwrap(),
                )
            })
            .collect();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let root = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let fault = Arc::new(Mutex::new(None));
        let armed = fault.clone();
        let (out, cancel) = (requests.clone(), stop.clone());
        let thread = thread::spawn(move || {
            while !cancel.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((peer, _)) => Self::serve(peer, &files, &out, &armed, latency_ms),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1))
                    }
                    Err(e) => panic!("{e}"),
                }
            }
        });
        Self {
            root,
            fault,
            requests,
            stop,
            thread: Some(thread),
        }
    }
    fn serve(
        mut peer: TcpStream,
        files: &HashMap<String, Vec<u8>>,
        out: &Mutex<Vec<(String, String, u16)>>,
        fault: &Mutex<Option<Fault>>,
        latency_ms: u64,
    ) {
        peer.set_read_timeout(Some(Duration::from_millis(750)))
            .unwrap();
        peer.set_write_timeout(Some(Duration::from_millis(750)))
            .unwrap();
        let mut request = Vec::new();
        let mut chunk = [0; 4096];
        while !request.windows(4).any(|w| w == b"\r\n\r\n") && request.len() < 16 * 1024 {
            match peer.read(&mut chunk) {
                Ok(n) if n > 0 => request.extend_from_slice(&chunk[..n]),
                _ => return,
            }
        }
        let headers = String::from_utf8_lossy(&request);
        let mut first = headers
            .lines()
            .next()
            .unwrap_or("")
            .split_ascii_whitespace();
        let method = first.next().unwrap_or("");
        let route = first.next().unwrap_or("").split('?').next().unwrap_or("");
        let failed = {
            let mut fault = fault.lock().unwrap();
            if let Some(f) = fault.as_mut().filter(|f| method == "GET" && f.route == route) {
                match f.remaining.as_mut() {
                    Some(0) => false,
                    Some(n) => { *n -= 1; true }
                    None => true,
                }
            } else {
                false
            }
        };
        if failed {
            out.lock().unwrap().push((method.into(), route.into(), 503));
            // Advertise a long Retry-After deliberately. Interactive
            // recovery must obey its own bounded budget, not this header.
            let _ = peer.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nRetry-After: 3600\r\nConnection: close\r\n\r\n");
            return;
        }
        let Some(bytes) = files.get(route) else {
            out.lock().unwrap().push((method.into(), route.into(), 404));
            let _ = peer.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            return;
        };
        let mime = if route.ends_with(".m3u8") {
            "application/vnd.apple.mpegurl"
        } else if route.ends_with(".mpd") || route == "/manifest" {
            "application/dash+xml"
        } else if route.ends_with(".mp4") || route.ends_with(".m4s") {
            "video/mp4"
        } else {
            "video/mp2t"
        };
        let range = headers.lines().find_map(|line| {
            let (k, v) = line.split_once(':')?;
            if !k.eq_ignore_ascii_case("Range") {
                return None;
            }
            let (a, b) = v.trim().strip_prefix("bytes=")?.split_once('-')?;
            let a = a.parse::<usize>().ok()?;
            let b = if b.is_empty() {
                bytes.len() - 1
            } else {
                b.parse::<usize>().ok()?.min(bytes.len() - 1)
            };
            (a <= b && b < bytes.len()).then_some((a, b))
        });
        let (status, description, first, last, extra) = match range {
            Some((a, b)) => (
                206,
                "Partial Content",
                a,
                b,
                format!("Content-Range: bytes {a}-{b}/{}\r\n", bytes.len()),
            ),
            None => (200, "OK", 0, bytes.len() - 1, String::new()),
        };
        out.lock()
            .unwrap()
            .push((method.into(), route.into(), status));
        let head=format!("HTTP/1.1 {status} {description}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\n{extra}Connection: close\r\n\r\n",last-first+1);
        // Bounded latency before headers, never deliberately hold a DASH
        // child after returning headers (known FFmpeg 9.1 cancellation bug).
        if latency_ms > 0 {
            thread::sleep(Duration::from_millis(latency_ms));
        }
        if peer.write_all(head.as_bytes()).is_ok() && method == "GET" {
            let _ = peer.write_all(&bytes[first..=last]);
        }
    }
}
impl Drop for Origin {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.thread.take().unwrap().join().unwrap();
    }
}

#[test]
#[ignore = "requires tests/controller.sh private muted audio and FFmpeg"]
fn hls_transport_stream_audio_survives_exact_seek_and_resume() {
    adaptive_vod("ts", 0, "1", "0", false, false);
}
#[test]
#[ignore = "requires tests/controller.sh private muted audio and FFmpeg"]
fn hls_fmp4_audio_survives_resume_and_exact_backward_seek() {
    adaptive_vod("fmp4", 15, "1", "0", false, false);
}
#[test]
#[ignore = "requires tests/controller.sh private muted audio and FFmpeg; healthy bounded origin only"]
fn dash_vod_audio_survives_resume_and_exact_backward_seek() {
    adaptive_vod("dash", 0, "1", "0", false, false);
}
#[test]
#[ignore = "requires tests/controller.sh private muted audio and FFmpeg"]
fn hls_fmp4_long_fragments_bframes_survive_repeated_resume() {
    adaptive_vod("fmp4", 25, "4", "2", false, false);
}
#[test]
#[ignore = "requires tests/controller.sh private muted audio and FFmpeg"]
fn dash_transient_fragment_retry_and_persistent_exact_seek_failure() {
    adaptive_vod("dash", 0, "1", "0", true, false);
}
#[test]
#[ignore = "requires tests/controller.sh private muted audio and FFmpeg"]
fn dash_extensionless_adaptive_endpoint_retries_children() {
    adaptive_vod("dash", 0, "1", "0", true, true);
}
#[test]
#[ignore = "requires tests/controller.sh private muted audio and FFmpeg"]
fn hls_root_transient_retry_then_persistent_failure_is_bounded() {
    adaptive_vod_with_root_fault("ts", 0, "1", "0", false, false, true);
}
fn adaptive_vod(format: &str, latency_ms: u64, segment: &str, bframes: &str, faults: bool, extensionless: bool) {
    adaptive_vod_with_root_fault(format, latency_ms, segment, bframes, faults, extensionless, false);
}
fn adaptive_vod_with_root_fault(format: &str, latency_ms: u64, segment: &str, bframes: &str, faults: bool, extensionless: bool, root_fault: bool) {
    use crate::native_bridge::{
        my_video_next, my_video_renderer_drop, my_video_renderer_new, PlaybackFrameInfo,
        PlaybackRenderer,
    };
    secure_test_audio();
    let fixtures = Fixtures::new();
    let source = fixtures.0.join("source.mp4");
    let output = fixtures.0.join("hls");
    std::fs::create_dir(&output).unwrap();
    let manifest = output.join(if format == "dash" {
        "movie.mpd"
    } else {
        "movie.m3u8"
    });
    fixtures.ffmpeg([
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=24",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000",
        "-t",
        "14",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-threads",
        "1",
        "-g",
        "24",
        "-bf",
        bframes,
        "-keyint_min",
        "24",
        "-sc_threshold",
        "0",
        "-pix_fmt",
        "yuv420p",
        "-c:a",
        "aac",
        source.to_str().unwrap(),
    ]);
    match format {
        "dash" => fixtures.ffmpeg([
            "-i",
            source.to_str().unwrap(),
            "-c",
            "copy",
            "-f",
            "dash",
            "-seg_duration",
            segment,
            "-use_template",
            "1",
            "-use_timeline",
            "1",
            manifest.to_str().unwrap(),
        ]),
        "fmp4" => fixtures.ffmpeg([
            "-i",
            source.to_str().unwrap(),
            "-c",
            "copy",
            "-f",
            "hls",
            "-hls_time",
            segment,
            "-hls_playlist_type",
            "vod",
            "-hls_segment_type",
            "fmp4",
            "-hls_segment_filename",
            output.join("clip-%03d.m4s").to_str().unwrap(),
            manifest.to_str().unwrap(),
        ]),
        _ => fixtures.ffmpeg([
            "-i",
            source.to_str().unwrap(),
            "-c",
            "copy",
            "-f",
            "hls",
            "-hls_time",
            segment,
            "-hls_playlist_type",
            "vod",
            "-hls_segment_filename",
            output.join("clip-%03d.ts").to_str().unwrap(),
            manifest.to_str().unwrap(),
        ]),
    }
    let route = if extensionless {
        std::fs::copy(&manifest, output.join("manifest")).unwrap();
        "manifest"
    } else {
        manifest.file_name().unwrap().to_str().unwrap()
    };
    let origin = Origin::new(&output, latency_ms);
    let root_route = format!("/{route}");
    if root_fault {
        *origin.fault.lock().unwrap() = Some(Fault { route: root_route.clone(), remaining: Some(1) });
    }
    let url = format!("{}/{route}?fixture=1",origin.root);
    let player = Player::new();
    struct Renderer(*mut PlaybackRenderer);
    impl Drop for Renderer {
        fn drop(&mut self) {
            unsafe { my_video_renderer_drop(self.0) }
        }
    }
    let renderer = Renderer(my_video_renderer_new(player.0, false));
    assert!(!renderer.0.is_null());
    player.open(&url);
    let played = "played-audio-frames";
    let first = player.wait(
        "actual continuous adaptive PCM submitted to private Pulse",
        |s| {
            prop(s, "path") == url
                // cache_view uses filename classification; extensionless
                // adaptive inputs still use the direct demux path.
                && prop(s, "cache-kind") == if extensionless { "direct" } else { "adaptive" }
                && count(s, "decoded-video-frames") >= 3
                && count(s, played) > 48_000
                && (format != "fmp4"
                    || (prop(s, "time-pos").parse::<f64>().unwrap_or(0.0) > 2.5
                        && count(s, played) * 100 >= count(s, "decoded-audio-frames") * 85))
        },
    );
    if root_fault {
        let hits: Vec<_> = origin.requests.lock().unwrap().iter()
            .filter(|(m,r,_)| m=="GET" && r==&root_route)
            .map(|(_,_,status)| *status).collect();
        assert_eq!(hits.first(),Some(&503),"root, not a child, must fail first: {hits:?}");
        assert!(hits.get(1).is_some_and(|s| *s<300),"root must retry and admit healthy representation: {hits:?}");
        // These are production controller snapshots, not just successful
        // transport bytes: the original wait proved decoded video and PCM.
        player.command("set", "pause", "yes");
        player.wait("root retry played then paused", |s| prop(s,"pause")=="yes");
        drop(renderer);
        drop(player);

        *origin.fault.lock().unwrap()=Some(Fault {route:root_route.clone(),remaining:None});
        let start_requests=origin.requests.lock().unwrap().len();
        let failed=Player::new();
        let started=Instant::now();
        failed.open(&url);
        loop {
            let terminal=crate::frontend(failed.0).unwrap().snapshot.lock().unwrap().status.starts_with("Cannot open media:");
            if terminal {break;}
            assert!(started.elapsed()<Duration::from_secs(8),"persistent root failure was not bounded");
            thread::sleep(Duration::from_millis(15));
        }
        let state=failed.snapshot();
        assert_eq!(count(&state,"decoded-video-frames"),0);
        assert_eq!(count(&state,played),0);
        let hits: Vec<_>=origin.requests.lock().unwrap()[start_requests..].iter()
            .filter(|(m,r,_)|m=="GET"&&r==&root_route).map(|(_,_,status)|*status).collect();
        assert_eq!(hits,vec![503;4],"exact root initial attempt + three retries");
        return;
    }
    if format == "fmp4" {
        let queued = count(&first, "hls-video-queue-peak-bytes");
        eprintln!(
            "fMP4 played={} decoded={} position={} peak_queue={} packets={}",
            count(&first, played),
            count(&first, "decoded-audio-frames"),
            prop(&first, "time-pos"),
            queued,
            count(&first, "hls-video-queue-peak-packets")
        );
        assert!(queued > 0 && queued <= 8 * 1024 * 1024);
        assert!(count(&first, "hls-video-queue-peak-packets") <= 256);
        if segment == "4" {
            assert!(count(&first, "hls-video-queue-peak-packets") > 48);
        }
    }

    player.command("set", "pause", "yes");
    let paused = player.wait("HLS pause", |s| prop(s, "pause") == "yes");
    let paused_audio = count(&paused, played);
    thread::sleep(Duration::from_millis(if latency_ms > 0 {
        500
    } else {
        120
    }));
    assert_eq!(paused_audio, count(&player.snapshot(), played));
    player.command("set", "pause", "no");
    player.wait("resume without reposition", |s| {
        prop(s, "pause") == "no" && count(s, played) > paused_audio + 4800
    });
    player.command("set", "pause", "yes");
    let paused = player.wait("second pause", |s| prop(s, "pause") == "yes");
    let paused_audio = count(&paused, played);
    let mode = c"absolute+exact";
    let transient = "/chunk-stream0-00010.m4s";
    if faults {
        assert!(output.join(&transient[1..]).is_file());
        *origin.fault.lock().unwrap() = Some(Fault { route: transient.into(), remaining: Some(1) });
    }
    for target in [9.25, 2.25] {
        let amount = CString::new(target.to_string()).unwrap();
        let ticket = crate::my_seek(player.0, amount.as_ptr(), mode.as_ptr());
        assert_ne!(ticket, 0);
        let state = player.wait("HLS exact paused seek", |s| {
            count(s, "seek-ticket") == ticket
                && matches!(prop(s, "seek-outcome"), "presented" | "failed")
        });
        assert_eq!(prop(&state, "seek-outcome"), "presented", "{state}");
        assert_eq!(prop(&state, "pause"), "yes");
        assert_eq!(count(&state, played), paused_audio);
        let mut frame = std::mem::MaybeUninit::<PlaybackFrameInfo>::zeroed();
        assert_eq!(unsafe { my_video_next(renderer.0, frame.as_mut_ptr()) }, 1);
        let frame = unsafe { frame.assume_init() };
        let pts = prop(&state, "seek-frame-pts").parse::<f64>().unwrap();
        assert_eq!(frame.epoch, count(&state, "seek-frame-epoch"));
        assert!((frame.pts - pts).abs() < 0.001);
        assert!(
            (target - 0.001..=target + 1.0 / 24.0 + 0.001).contains(&pts),
            "target {target}: {pts}"
        );
    }
    if faults {
        let requests = origin.requests.lock().unwrap();
        let hits: Vec<_> = requests.iter().filter(|(m,r,_)| m == "GET" && r == transient)
            .map(|(_,_,status)| *status).collect();
        assert!(hits.windows(2).any(|w| w[0] == 503 && w[1] < 300), "{hits:?}");
        drop(requests);

        let persistent = "/chunk-stream0-00012.m4s";
        assert!(output.join(&persistent[1..]).is_file());
        *origin.fault.lock().unwrap() = Some(Fault { route: persistent.into(), remaining: None });
        let requests_before = origin.requests.lock().unwrap().len();
        let started = Instant::now();
        let ticket = crate::my_seek(player.0, c"11.25".as_ptr(), mode.as_ptr());
        assert_ne!(ticket, 0);
        let failed = player.wait("DASH exact seek exhausted its bounded fragment retries", |s| {
            count(s, "seek-ticket") == ticket && matches!(prop(s,"seek-outcome"),"presented"|"failed")
        });
        assert_eq!(prop(&failed, "seek-outcome"), "failed", "{failed}");
        assert_eq!(prop(&failed, "pause"), "yes");
        assert_eq!(count(&failed, played), paused_audio);
        let attempts = origin.requests.lock().unwrap()[requests_before..].iter()
            .filter(|(m,r,status)| m == "GET" && r == persistent && *status == 503).count();
        assert_eq!(attempts, 3, "persistent failure exceeded retry budget");
        assert!(started.elapsed() < Duration::from_secs(3));
        let mut frame = std::mem::MaybeUninit::<PlaybackFrameInfo>::zeroed();
        assert_eq!(unsafe { my_video_next(renderer.0, frame.as_mut_ptr()) }, 0,
            "failed seek must not publish a skipped later frame");
        thread::sleep(Duration::from_millis(100));
        assert_eq!(unsafe { my_video_next(renderer.0, frame.as_mut_ptr()) }, 0,
            "failed seek must stay parked instead of warming a later fragment");
        *origin.fault.lock().unwrap() = None;
        let ticket = crate::my_seek(player.0, c"2.25".as_ptr(), mode.as_ptr());
        assert_ne!(ticket,0);
        let next = player.wait("DASH exact seek after exhausted child retries", |s|
            count(s,"seek-ticket") == ticket && matches!(prop(s,"seek-outcome"),"presented"|"failed"));
        assert_eq!(prop(&next,"seek-outcome"),"presented","{next}");
        assert_eq!(unsafe { my_video_next(renderer.0, frame.as_mut_ptr()) },1);
        let frame = unsafe { frame.assume_init() };
        let pts = prop(&next, "seek-frame-pts").parse::<f64>().unwrap();
        assert_eq!(frame.epoch,count(&next, "seek-frame-epoch"));
        assert!((frame.pts - pts).abs() < 0.001);
        assert!((2.249..=2.25 + 1.0 / 24.0 + 0.001).contains(&pts), "{pts}");
        eprintln!("DASH transient retry exact; persistent failed after {attempts} GETs; recovered frame {pts}");
    }
    player.command("set", "pause", "no");
    let resumed = player.wait("HLS resumed PCM and video", |s| {
        prop(s, "pause") == "no"
            && prop(s, "time-pos").parse::<f64>().unwrap_or(0.0) > 2.5
            && count(s, played) > paused_audio + 4_800
    });
    assert!(count(&resumed, "decoded-video-frames") > count(&paused, "decoded-video-frames"));
    player.command("set", "pause", "yes");
    player.wait("HLS stopped reading before test teardown", |s| {
        prop(s, "pause") == "yes"
    });

    let requests = origin.requests.lock().unwrap().clone();
    let top = format!("/{route}");
    if extensionless {
        // Unknown endpoints legitimately need a type probe before direct
        // DASH dispatch. Known manifests must not perform an extra HEAD.
        assert_eq!((requests[0].0.as_str(),requests[0].1.as_str()), ("HEAD", top.as_str()));
        assert!(requests.iter().any(|(m,r,status)| m == "GET" && r == &top && *status < 300));
    } else {
        assert_eq!((requests[0].0.as_str(),requests[0].1.as_str()), ("GET",top.as_str()));
    }
    assert!(requests
        .iter()
        .any(|(method, route, status)| method == "GET"
            && (route.ends_with(".ts") || route.ends_with(".m4s"))
            && *status < 300));
}
