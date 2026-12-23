use super::*;
use std::{
    collections::HashMap,
    net::TcpStream,
    sync::{atomic::AtomicBool, Arc, Mutex},
};

struct Origin {
    root: String,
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
        let (out, cancel) = (requests.clone(), stop.clone());
        let thread = thread::spawn(move || {
            while !cancel.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((peer, _)) => Self::serve(peer, &files, &out, latency_ms),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1))
                    }
                    Err(e) => panic!("{e}"),
                }
            }
        });
        Self {
            root,
            requests,
            stop,
            thread: Some(thread),
        }
    }
    fn serve(
        mut peer: TcpStream,
        files: &HashMap<String, Vec<u8>>,
        out: &Mutex<Vec<(String, String, u16)>>,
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
        let Some(bytes) = files.get(route) else {
            out.lock().unwrap().push((method.into(), route.into(), 404));
            let _ = peer.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            return;
        };
        let mime = if route.ends_with(".m3u8") {
            "application/vnd.apple.mpegurl"
        } else if route.ends_with(".mpd") {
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
    adaptive_vod("ts", 0, "1", "0");
}
#[test]
#[ignore = "requires tests/controller.sh private muted audio and FFmpeg"]
fn hls_fmp4_audio_survives_resume_and_exact_backward_seek() {
    adaptive_vod("fmp4", 15, "1", "0");
}
#[test]
#[ignore = "requires tests/controller.sh private muted audio and FFmpeg; healthy bounded origin only"]
fn dash_vod_audio_survives_resume_and_exact_backward_seek() {
    adaptive_vod("dash", 0, "1", "0");
}
#[test]
#[ignore = "requires tests/controller.sh private muted audio and FFmpeg"]
fn hls_fmp4_long_fragments_bframes_survive_repeated_resume() {
    adaptive_vod("fmp4", 25, "4", "2");
}
fn adaptive_vod(format: &str, latency_ms: u64, segment: &str, bframes: &str) {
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
    let origin = Origin::new(&output, latency_ms);
    let url = format!(
        "{}/{}?fixture=1",
        origin.root,
        manifest.file_name().unwrap().to_str().unwrap()
    );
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
                && prop(s, "cache-kind") == "adaptive"
                && count(s, "decoded-video-frames") >= 3
                && count(s, played) > 48_000
                && (format != "fmp4"
                    || (prop(s, "time-pos").parse::<f64>().unwrap_or(0.0) > 2.5
                        && count(s, played) * 100 >= count(s, "decoded-audio-frames") * 85))
        },
    );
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
    assert_eq!(
        (requests[0].0.as_str(), requests[0].1.as_str()),
        (
            "GET",
            if format == "dash" {
                "/movie.mpd"
            } else {
                "/movie.m3u8"
            }
        )
    );
    assert!(requests
        .iter()
        .any(|(method, route, status)| method == "GET"
            && (route.ends_with(".ts") || route.ends_with(".m4s"))
            && *status < 300));
}
