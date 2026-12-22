// Production player entry-point tests. Run with tests/controller.sh; the
// harness supplies an isolated, muted Pulse sink and no desktop compositor.
use super::{my_cmd, my_drop, my_free, my_new, my_open, my_snapshot};
use serde_json::Value;
use std::{
    ffi::{c_char, c_void, CStr, CString},
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(5);

fn secure_test_audio() {
    assert_eq!(std::env::var("MYVID_ISOLATED_TEST").as_deref(), Ok("1"));
    assert_eq!(std::env::var("MYVID_HEADLESS_TEST").as_deref(), Ok("1"));
    assert_eq!(std::env::var("MYVID_QUIET_TEST").as_deref(), Ok("1"));
    assert_eq!(std::env::var("PULSE_SINK").as_deref(), Ok("myvid_null"));
    let server = std::env::var("PULSE_SERVER").unwrap();
    assert!(server.starts_with("unix:"));
    let probe = Command::new("pactl")
        .env("LC_ALL", "C")
        .args(["-s", &server, "get-sink-mute", "myvid_null"])
        .output()
        .unwrap();
    assert!(probe.status.success());
    assert!(String::from_utf8_lossy(&probe.stdout).contains("Mute: yes"));
}

struct Fixtures(PathBuf);
impl Fixtures {
    fn new() -> Self {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join(format!(
            "controller-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn clip(&self, name: &str, size: &str) -> PathBuf {
        let file = self.0.join(name);
        self.ffmpeg([
            "-f",
            "lavfi",
            "-i",
            &format!("testsrc2=size={size}:rate=24"),
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000",
            "-t",
            "1.5",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-threads",
            "1",
            "-c:a",
            "aac",
            file.to_str().unwrap(),
        ]);
        file
    }
    fn ffmpeg<const N: usize>(&self, args: [&str; N]) {
        let result = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-nostdin"])
            .args(args)
            .stdin(Stdio::null())
            .status()
            .unwrap();
        assert!(result.success());
    }
}
impl Drop for Fixtures {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Player(*mut c_void);
impl Player {
    fn new() -> Self {
        let player = my_new();
        assert!(!player.is_null());
        Self(player)
    }
    fn open(&self, path: &str) {
        my_open(self.0, CString::new(path).unwrap().as_ptr(), false);
    }
    fn command(&self, action: &str, argument: &str, value: &str) {
        let [a, b, c] = [action, argument, value].map(|s| CString::new(s).unwrap());
        assert_eq!(my_cmd(self.0, a.as_ptr(), b.as_ptr(), c.as_ptr()), 0);
    }
    fn snapshot(&self) -> Value {
        struct Owned(*mut c_char);
        impl Drop for Owned {
            fn drop(&mut self) {
                my_free(self.0);
            }
        }
        let snapshot = Owned(my_snapshot(self.0));
        assert!(!snapshot.0.is_null());
        serde_json::from_slice(unsafe { CStr::from_ptr(snapshot.0) }.to_bytes()).unwrap()
    }
    fn wait(&self, description: &str, ready: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let state = self.snapshot();
            if ready(&state) {
                return state;
            }
            assert!(
                Instant::now() < deadline,
                "waiting for {description}: {state}"
            );
            thread::sleep(Duration::from_millis(15));
        }
    }
}
impl Drop for Player {
    fn drop(&mut self) {
        my_drop(self.0);
    }
}

fn prop<'a>(state: &'a Value, key: &str) -> &'a str {
    state["properties"][key].as_str().unwrap_or("")
}
fn count(state: &Value, key: &str) -> u64 {
    prop(state, key).parse().unwrap_or(0)
}
fn serial(state: &Value) -> u64 {
    state["serial"].as_u64().unwrap_or(0)
}

struct StalledHttp {
    url: String,
    waiting: mpsc::Receiver<()>,
    closed: mpsc::Receiver<bool>,
    worker: Option<thread::JoinHandle<()>>,
}
impl StalledHttp {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/stalled.m3u8", listener.local_addr().unwrap());
        let (started, waiting) = mpsc::channel();
        let (send_closed, closed) = mpsc::channel();
        let worker = thread::spawn(move || {
            let deadline = Instant::now() + TIMEOUT;
            let mut peer = loop {
                match listener.accept() {
                    Ok((peer, _)) => break peer,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => return,
                }
            };
            peer.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut header = Vec::new();
            let mut chunk = [0u8; 1024];
            while !header.ends_with(b"\r\n\r\n") && header.len() < 16_384 {
                let Ok(n) = peer.read(&mut chunk) else { return };
                if n == 0 {
                    return;
                }
                header.extend_from_slice(&chunk[..n]);
            }
            assert!(header.starts_with(b"GET /stalled.m3u8 "));
            peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: 1048576\r\n\r\n").unwrap();
            started.send(()).unwrap();
            // Never provide an input byte. The production libavformat
            // interrupt callback must release the actual active socket.
            let close = match peer.read(&mut chunk) {
                Ok(0) => true,
                Err(e) => e.kind() == std::io::ErrorKind::ConnectionReset,
                Ok(_) => false,
            };
            let _ = send_closed.send(close);
        });
        Self {
            url,
            waiting,
            closed,
            worker: Some(worker),
        }
    }
}
impl Drop for StalledHttp {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            worker.join().unwrap();
        }
    }
}

#[test]
#[ignore = "requires tests/controller.sh private muted audio and headless sandbox"]
fn blocked_http_stop_and_rapid_replacement_never_accept_stale_generation() {
    secure_test_audio();
    let fixtures = Fixtures::new();
    let a = fixtures.clip("first.mp4", "160x90");
    let b = fixtures.clip("second.mp4", "192x108");
    let a = a.to_str().unwrap();
    let b = b.to_str().unwrap();
    let player = Player::new();
    let io = StalledHttp::new();
    player.open(&io.url);
    io.waiting.recv_timeout(TIMEOUT).unwrap();
    player.command("stop", "", "");
    player.open(a);
    player.command("stop", "", "");
    player.open(b);
    let selected = player.wait("the exact second file with decoded video", |state| {
        prop(state, "path") == b && count(state, "decoded-video-frames") > 0
    });
    let chosen = serial(&selected);
    assert!(chosen > 0);
    assert_eq!(prop(&selected, "video-params/w"), "192");
    assert!(io.closed.recv_timeout(TIMEOUT).unwrap());
    for _ in 0..8 {
        let state = player.snapshot();
        assert_eq!(prop(&state, "path"), b);
        assert_eq!(serial(&state), chosen);
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
#[ignore = "requires tests/controller.sh private muted audio and headless sandbox"]
fn playlist_navigation_and_eof_use_live_counters() {
    secure_test_audio();
    let fixtures = Fixtures::new();
    let a = fixtures.clip("short-a.mp4", "160x90");
    let b = fixtures.clip("short-b.mp4", "192x108");
    let a = a.to_str().unwrap();
    let b = b.to_str().unwrap();
    let player = Player::new();
    player.open(&format!("{a}\n{b}"));
    let first = player.wait("first playlist item", |s| prop(s, "path") == a);
    player.command("set", "pause", "yes");
    assert_eq!(prop(&first, "playlist-count"), "2");
    assert_eq!(prop(&first, "playlist-pos"), "0");
    player.command("playlist-next", "force", "");
    let next = player.wait("next item", |s| prop(s, "path") == b);
    assert_eq!(serial(&next), serial(&first) + 1);
    assert_eq!(prop(&next, "playlist-pos"), "1");
    player.command("playlist-prev", "force", "");
    let previous = player.wait("previous item", |s| prop(s, "path") == a);
    assert_eq!(serial(&previous), serial(&next) + 1);
    let advanced = player.wait("natural first-item EOF advances", |s| prop(s, "path") == b);
    assert_eq!(serial(&advanced), serial(&previous) + 1);
    let eof = player.wait("last decoder reaches EOF", |s| {
        prop(s, "playback-eof") == "yes"
    });
    assert_eq!(prop(&eof, "path"), b);
    assert_eq!(prop(&eof, "pause"), "yes");
    assert_eq!(count(&eof, "decoded-video-frames"), 36);
    assert_eq!(count(&eof, "video-packets"), 36);
    assert_eq!(count(&eof, "video-preroll-frames"), 0);
    assert_eq!(count(&eof, "seek-count"), 0);
    assert_eq!(count(&eof, "dropped-video-frames"), 0);
    assert!(count(&eof, "decoded-audio-frames") >= 68_000);
    assert!(count(&eof, "played-audio-frames") >= 68_000);
    if std::env::var("MYVID_AUDIO_CLOCK_DIAGNOSTICS").as_deref() == Ok("1") {
        assert!(count(&eof, "audio-clock-samples") > 0);
        for key in [
            "audio-clock-first-drift-ms",
            "audio-clock-last-drift-ms",
            "audio-clock-min-drift-ms",
            "audio-clock-max-drift-ms",
            "audio-clock-last-latency-ms",
        ] {
            assert!(
                prop(&eof, key).parse::<f64>().is_ok_and(|n| n.is_finite()),
                "{key}: {eof}"
            );
        }
    }
}

#[test]
#[ignore = "requires tests/controller.sh private muted audio and headless sandbox"]
fn external_audio_and_caption_are_selected_and_consumed() {
    secure_test_audio();
    let fixtures = Fixtures::new();
    let video = fixtures.clip("base.mp4", "160x90");
    let audio = fixtures.0.join("alternate.wav");
    let subs = fixtures.0.join("captions.srt");
    fixtures.ffmpeg([
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=700:sample_rate=48000",
        "-t",
        "1.5",
        "-c:a",
        "pcm_s16le",
        audio.to_str().unwrap(),
    ]);
    std::fs::write(
        &subs,
        "1\n00:00:00,000 --> 00:00:01,400\ncontroller subtitle sentinel\n",
    )
    .unwrap();
    let player = Player::new();
    player.open(video.to_str().unwrap());
    player.wait("internal audio first acknowledged", |s| {
        prop(s, "audio-codec") == "aac"
    });
    player.command("audio-add", audio.to_str().unwrap(), "select");
    player.command("sub-add", subs.to_str().unwrap(), "select");
    let selected = player.wait("external streams and decoded cue text", |s| {
        prop(s, "audio-codec") == "pcm_s16le"
            && prop(s, "sub-text").contains("controller subtitle sentinel")
    });
    let aid = count(&selected, "aid");
    let sid = count(&selected, "sid");
    assert!(aid > 0 && sid > 0 && aid != sid);
    for (kind, id) in [("audio", aid), ("sub", sid)] {
        assert!(selected["tracks"].as_array().unwrap().iter().any(|track| {
            track["id"].as_u64() == Some(id) && track["type"] == kind && track["external"] == true
        }));
    }
    let played = count(&selected, "played-audio-frames");
    player.wait("the selected audio reaches the private sink", |s| {
        prop(s, "audio-codec") == "pcm_s16le" && count(s, "played-audio-frames") > played + 4_800
    });
}

#[test]
#[ignore = "requires tests/controller.sh private muted audio and headless sandbox"]
fn dropping_player_interrupts_actual_stalled_http() {
    secure_test_audio();
    let io = StalledHttp::new();
    let player = Player::new();
    player.open(&io.url);
    io.waiting.recv_timeout(TIMEOUT).unwrap();
    let started = Instant::now();
    drop(player);
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "FFmpeg drop blocked for {:?}",
        started.elapsed()
    );
    assert!(io.closed.recv_timeout(TIMEOUT).unwrap());
}
