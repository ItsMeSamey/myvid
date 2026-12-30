// Production player entry-point tests. Run with tests/controller.sh; the
// harness supplies an isolated, muted Pulse sink and no desktop compositor.
use super::{my_cmd, my_drop, my_free, my_new, my_open, my_enqueue, my_restart, my_snapshot};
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

#[path = "nonref_oracle.rs"]
mod nonref_oracle;

#[path = "malformed_sources.rs"]
mod malformed_sources;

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
    fn enqueue(&self,path:&str){
        assert_eq!(my_enqueue(self.0,CString::new(path).unwrap().as_ptr(),false),0);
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
fn enqueue_preserves_playing_source_and_order_across_adapter_batches(){
    secure_test_audio();
    let fixtures=Fixtures::new();
    let a=fixtures.clip("queue-first.mp4","160x90");
    let b=fixtures.clip("queue-second.mp4","192x108");
    let c=fixtures.clip("queue-third.mp4","128x72");
    let origin=SeekRangeHttp::new(std::fs::read(a).unwrap(),usize::MAX);
    let next=SeekRangeHttp::new(std::fs::read(b).unwrap(),usize::MAX);
    let player=Player::new();
    player.open(&origin.url);
    let first=player.wait("network playback",|s|count(s,"decoded-video-frames")>2&&prop(s,"cache-kind")=="ram");
    player.command("set","pause","yes");
    let paused=player.wait("paused active",|s|prop(s,"pause")=="yes");
    let path=prop(&paused,"path").to_owned();
    let pos=prop(&paused,"time-pos").parse::<f64>().unwrap();
    player.enqueue(&next.url);
    player.enqueue(c.to_str().unwrap());
    let list=player.wait("both appended entries",|s|count(s,"playlist-count")==3);
    assert_eq!(serial(&list),serial(&first));
    assert_eq!(prop(&list,"path"),path);
    assert_eq!(prop(&list,"pause"),"yes");
    assert_eq!(prop(&list,"playlist-pos"),"0");
    assert!((prop(&list,"time-pos").parse::<f64>().unwrap()-pos).abs()<0.01);
    assert_eq!(prop(&list,"cache-kind"),"ram");
    assert_eq!(list["playlist"][0]["title"],origin.url);
    assert_eq!(list["playlist"][1]["title"],next.url);
    assert_eq!(list["playlist"][2]["title"],c.to_str().unwrap());
    player.command("set","pause","no");
    let next_item=player.wait("automatic next URL at EOF",|s|prop(s,"playlist-pos")=="1"&&count(s,"decoded-video-frames")>0);
    assert_eq!(serial(&next_item),serial(&first)+1);
    let last=player.wait("automatic local item at EOF",|s|prop(s,"path")==c.to_str().unwrap());
    assert_eq!(serial(&last),serial(&first)+2);
    player.wait("last item at EOF",|s|prop(s,"playback-eof")=="yes");
    player.enqueue(&format!("{}?new=1",next.url));
    let replay=player.wait("new queue entry after EOF",|s|prop(s,"playlist-pos")=="3"&&count(s,"decoded-video-frames")>0);
    assert_eq!(serial(&replay),serial(&last)+1);
    player.command("stop","","");
    player.wait("stopped",|s|prop(s,"idle-active")=="yes");
    player.enqueue(c.to_str().unwrap());
    let reopened=player.wait("idle add starts fresh",|s|prop(s,"path")==c.to_str().unwrap()&&prop(s,"idle-active")=="no");
    assert_eq!(prop(&reopened,"playlist-count"),"1");
}

#[test]
#[ignore="requires tests/controller.sh private muted audio and headless sandbox"]
fn queue_resume_remembers_each_row_and_same_row_reopen(){
    secure_test_audio();let fixtures=Fixtures::new();
    let a=fixtures.clip("resume-a.mp4","160x90");let b=fixtures.clip("resume-b.mp4","192x108");
    let a=a.to_str().unwrap();let b=b.to_str().unwrap();let player=Player::new();
    player.open(&format!("{a}\n{b}"));
    let initial=player.wait("two queued items",|s|prop(s,"path")==a&&count(s,"playlist-count")==2);
    let seek_pause=|at:&str|{
        player.command("set","pause","yes");player.wait("paused row",|s|prop(s,"pause")=="yes");
        let old=count(&player.snapshot(),"seek-ticket");player.command("seek",at,"absolute+exact");
        let settled=player.wait("settled bookmark",|s|count(s,"seek-ticket")>old&&prop(s,"seek-outcome")=="presented"&&!prop(s,"seek-frame-pts").is_empty());
        prop(&settled,"seek-frame-pts").parse::<f64>().unwrap()
    };
    let aa=seek_pause("0.5");
    player.command("playlist-play-index","1",b);let next=player.wait("row B opens",|s|serial(s)>serial(&initial)&&prop(s,"path")==b);
    let bb=seek_pause("0.875");
    let select=|row:&str,path:&str,old_serial:u64,expected:f64|{
        let prior=count(&player.snapshot(),"seek-ticket");player.command("playlist-play-index",row,path);
        let restored=player.wait("real frame at independent saved queue position",|s|serial(s)>old_serial&&prop(s,"path")==path&&count(s,"seek-ticket")>prior&&prop(s,"seek-outcome")=="presented"&&!prop(s,"seek-frame-pts").is_empty());
        let frame=prop(&restored,"seek-frame-pts").parse::<f64>().unwrap();
        assert!((frame-expected).abs()<0.13,"expected {expected}, presented {frame}");
        player.command("set","pause","yes");player.wait("restored row paused",|s|prop(s,"pause")=="yes");
        serial(&restored)
    };
    let first=select("0",a,serial(&next),aa);
    let same=select("0",a,first,aa);
    let last=select("1",b,same,bb);
    eprintln!("queue independently restored {aa:.3}, {bb:.3}; same-row reopen succeeded");
    player.command("set","pause","no");player.wait("row B natural EOF",|s|serial(s)==last&&prop(s,"playback-eof")=="yes");
    player.command("playlist-play-index","1",b);let replay=player.wait("completed row replays from beginning",|s|serial(s)>last&&prop(s,"path")==b&&count(s,"decoded-video-frames")>0);
    assert_eq!(count(&replay,"seek-count"),0);
    assert!(prop(&replay,"time-pos").parse::<f64>().unwrap()<0.5);
}

#[test]
#[ignore="requires tests/controller.sh private muted audio and headless sandbox"]
fn duplicate_remote_enqueue_is_noop_and_queries_remain_distinct(){
    secure_test_audio();let fixtures=Fixtures::new();let media=fixtures.clip("remote-resume.mp4","160x90");
    let origin=SeekRangeHttp::new(std::fs::read(media).unwrap(),usize::MAX);let player=Player::new();
    player.open(&format!("{}\n{}",origin.url,origin.url));
    let first=player.wait("one remote row only",|s|count(s,"decoded-video-frames")>0&&prop(s,"cache-kind")=="ram");
    player.command("set","pause","yes");let paused=player.wait("remote first paused",|s|prop(s,"pause")=="yes");
    let before=origin.requests.load(Ordering::Acquire);let pos=prop(&paused,"time-pos").to_owned();let path=prop(&paused,"path").to_owned();
    player.enqueue(&origin.url);player.enqueue(&format!("{}\n{}",origin.url,origin.url));thread::sleep(Duration::from_millis(200));
    let unchanged=player.snapshot();assert_eq!(count(&unchanged,"playlist-count"),1);assert_eq!(serial(&unchanged),serial(&first));assert_eq!(prop(&unchanged,"time-pos"),pos);assert_eq!(prop(&unchanged,"path"),path);assert_eq!(origin.requests.load(Ordering::Acquire),before);
    let other=format!("{}?variant=2",origin.url);player.enqueue(&other);
    let two=player.wait("distinct query retained",|s|count(s,"playlist-count")==2);assert_eq!(two["playlist"][1]["title"],other);assert_eq!(serial(&two),serial(&first));
}

#[test]
#[ignore="requires tests/controller.sh private muted audio and headless sandbox"]
fn playback_bookmarks_survive_new_player_and_backward_seek(){
    secure_test_audio();let fixtures=Fixtures::new();let file=fixtures.clip("durable-position.mp4","160x90");let file=file.to_str().unwrap();let store=fixtures.0.join("positions.bin");
    std::env::set_var("MYVID_RESUME_FILE",&store);
    struct Env;impl Drop for Env{fn drop(&mut self){std::env::remove_var("MYVID_RESUME_FILE");}}let _guard=Env;
    let player=Player::new();player.open(file);player.wait("opened local",|s|prop(s,"path")==file&&count(s,"decoded-video-frames")>0);
    player.command("set","pause","yes");player.wait("paused",|s|prop(s,"pause")=="yes");
    let seek=|target:&str|{let old=count(&player.snapshot(),"seek-ticket");player.command("seek",target,"absolute+exact");let got=player.wait("new exact bookmark",|s|count(s,"seek-ticket")>old&&prop(s,"seek-outcome")=="presented"&&!prop(s,"seek-frame-pts").is_empty());prop(&got,"seek-frame-pts").parse::<f64>().unwrap()};
    let forward=seek("0.875");let back=seek("0.5");assert!(back<forward);drop(player);
    assert!(store.exists());let data=std::fs::read(&store).unwrap();assert!(!data.windows(file.len()).any(|s|s==file.as_bytes()));
    let fresh=Player::new();fresh.open(file);let restored=fresh.wait("fresh worker loaded durable actual frame",|s|prop(s,"path")==file&&prop(s,"seek-outcome")=="presented"&&!prop(s,"seek-frame-pts").is_empty());let actual=prop(&restored,"seek-frame-pts").parse::<f64>().unwrap();assert!((actual-back).abs()<0.05,"expected {back}, got {actual}");
    fresh.wait("finished media",|s|prop(s,"playback-eof")=="yes");drop(fresh);
    let replay=Player::new();replay.open(file);let start=replay.wait("completed bookmark cleared",|s|prop(s,"path")==file&&count(s,"decoded-video-frames")>0);assert_eq!(count(&start,"seek-count"),0);assert!(prop(&start,"time-pos").parse::<f64>().unwrap()<0.4);
}

#[test]
#[ignore="requires tests/controller.sh private muted audio and headless sandbox"]
fn nonresumable_stream_restarts_only_on_command_at_previous_position(){
    secure_test_audio();
    for audio_only in [false,true]{verify_manual_restart(audio_only);}
}
fn verify_manual_restart(audio_only:bool){
    let fixtures=Fixtures::new();
    let stream=fixtures.0.join("restart.ts");
    if audio_only{
        fixtures.ffmpeg(["-f","lavfi","-i","sine=frequency=440:sample_rate=48000","-t","9","-c:a","aac","-f","mpegts",stream.to_str().unwrap()]);
    }else{
        fixtures.ffmpeg(["-f","lavfi","-i","testsrc2=size=320x180:rate=24","-f","lavfi","-i","sine=frequency=440:sample_rate=48000","-t","9","-c:v","libx264","-preset","ultrafast","-threads","1","-c:a","aac","-f","mpegts",stream.to_str().unwrap()]);
    }
    let queued=fixtures.clip("queued.mp4","160x90");
    let data=std::fs::read(stream).unwrap();
    let listener=TcpListener::bind("127.0.0.1:0").unwrap();listener.set_nonblocking(true).unwrap();
    let url=format!("http://{}/movie.ts",listener.local_addr().unwrap());
    let (cut,wait)=mpsc::channel();let (accepted,seen)=mpsc::channel();
    let worker=thread::spawn(move||{
        for retry in [false,true]{
            let deadline=Instant::now()+Duration::from_secs(10);
            let mut socket=loop{match listener.accept(){Ok((s,_))=>break s,Err(e) if e.kind()==std::io::ErrorKind::WouldBlock&&Instant::now()<deadline=>thread::sleep(Duration::from_millis(5)),Err(e)=>panic!("origin connection missing: {e}")}};
            socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut request=Vec::new();while !request.ends_with(b"\r\n\r\n"){let mut b=[0];socket.read_exact(&mut b).unwrap();request.push(b[0]);}
            let request=String::from_utf8(request).unwrap().to_ascii_lowercase();
            assert!(request.starts_with("get /movie.ts "));assert!(!request.contains("range:"));
            accepted.send(retry).unwrap();
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n").unwrap();
            let limit=if retry{data.len()}else{data.len()*2/3};
            for chunk in data[..limit].chunks(32*1024){write!(socket,"{:x}\r\n",chunk.len()).unwrap();socket.write_all(chunk).unwrap();socket.write_all(b"\r\n").unwrap();}
            if retry{socket.write_all(b"0\r\n\r\n").unwrap();}
            else{wait.recv_timeout(Duration::from_secs(8)).unwrap();}
        }
    });
    let player=Player::new();player.enqueue(&format!("{}\n{}",url,queued.to_str().unwrap()));
    assert!(!seen.recv_timeout(TIMEOUT).unwrap());
    let before=player.wait("initial media and queued file",|s|
        (if audio_only{count(s,"played-audio-frames")>9600}else{count(s,"decoded-video-frames")>8})&&
        prop(s,"time-pos").parse::<f64>().is_ok_and(|v|v>0.15)&&count(s,"playlist-count")==2);
    cut.send(()).unwrap();
    player.wait("non-resumable connection explicitly reports failure",|s|prop(s,"cache-health")=="restart-required");
    assert!(seen.try_recv().is_err(),"nonresumable source restarted automatically");
    player.command("set","pause","yes");let paused=player.wait("pause old timeline",|s|prop(s,"pause")=="yes");
    let at=prop(&paused,"time-pos").parse::<f64>().unwrap();
    assert!(at>0.05&&at<8.0,"target {at}");
    assert_eq!(my_restart(player.0),0);
    assert!(seen.recv_timeout(TIMEOUT).unwrap());
    let recovered=player.wait("explicit restart decoded the old position",|s|serial(s)>serial(&before)&&prop(s,"restart-state").is_empty()&&prop(s,"pause")=="yes"&&prop(s,"seek-outcome")=="presented");
    let actual=prop(&recovered,"time-pos").parse::<f64>().unwrap();
    assert!(actual>=at-0.001&&actual-at<0.15,"expected {at}, got {actual}, audio_only={audio_only}");
    println!("Forward-only restart audio_only={audio_only}: old={at:.3}, recovered={actual:.3}");
    assert_eq!(count(&recovered,"playlist-count"),2);
    assert_eq!(recovered["playlist"][1]["title"],queued.to_str().unwrap());
    assert_ne!(prop(&recovered,"path"),prop(&before,"path"));
    drop(player);worker.join().unwrap();
}

#[test]
#[ignore = "requires tests/controller.sh private muted audio and headless sandbox"]
fn missing_external_caption_does_not_restore_failed_choice_on_revisit() {
    secure_test_audio();
    let fixtures = Fixtures::new();
    let first = fixtures.clip("first.mp4", "160x90");
    let second = fixtures.0.join("next.mp4");
    std::fs::copy(&first, &second).unwrap();
    // Not a matching local sidecar: only the explicit user choice owns it.
    let subs = fixtures.0.join("external.srt");
    let data = "1\n00:00:00,000 --> 00:00:01,400\nexternal retry sentinel\n";
    std::fs::write(&subs, data).unwrap();
    let player = Player::new();
    player.open(first.to_str().unwrap());
    player.wait("first local media", |s| prop(s, "path") == first.to_str().unwrap());
    player.command("sub-add", subs.to_str().unwrap(), "select");
    let active = player.wait("external caption selected", |s| prop(s, "sub-text").contains("external retry sentinel"));
    let sid = count(&active, "sid").to_string();
    player.enqueue(second.to_str().unwrap());
    player.wait("second row enqueued", |s| count(s, "playlist-count") == 2);
    player.command("playlist-next", "", "");
    player.wait("second media", |s| prop(s, "path") == second.to_str().unwrap());
    std::fs::remove_file(&subs).unwrap();
    player.command("playlist-prev", "", "");
    let missing = player.wait("failed restore leaves captions off", |s| {
        prop(s, "path") == first.to_str().unwrap() && prop(s, "sid") == "no"
            // Diagnostic JSON omits status; the native UI receives it
            // from the same published snapshot's separate status field.
            && super::frontend(player.0).unwrap().snapshot.lock().unwrap().status.contains("Subtitles unavailable")
    });
    assert!(missing["tracks"].as_array().unwrap().iter().any(|s| s["id"].as_u64() == sid.parse::<u64>().ok()));
    std::fs::write(&subs, data).unwrap();
    player.command("playlist-next", "", "");
    player.wait("second media again", |s| prop(s, "path") == second.to_str().unwrap());
    player.command("playlist-prev", "", "");
    player.wait("failed caption is not silently restored when file reappears", |s| {
        prop(s, "path") == first.to_str().unwrap() && prop(s, "sid") == "no"
    });
    player.command("set", "sid", &sid);
    player.wait("manual retry restores recovered caption", |s| {
        prop(s, "sid") == sid && prop(s, "sub-text").contains("external retry sentinel")
    });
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
    player.command("set","pause","yes");
    let paused=player.wait("paused existing subtitle cue",|s|prop(s,"pause")=="yes"&&prop(s,"sub-text").contains("controller subtitle sentinel"));
    let at=prop(&paused,"time-pos").parse::<f64>().unwrap();
    let frames=count(&paused,"decoded-video-frames");
    for delay in ["-60","0","60","0"] {
        player.command("set","sub-delay",delay);
        let changed=player.wait("immediate paused subtitle reprojection",|s|prop(s,"sub-delay")==delay&&
            (prop(s,"sub-text").contains("controller subtitle sentinel")==(delay=="0")));
        assert_eq!(serial(&changed),serial(&paused));
        assert_eq!(count(&changed,"decoded-video-frames"),frames);
        assert!((prop(&changed,"time-pos").parse::<f64>().unwrap()-at).abs()<0.01);
    }
    player.command("set","sub-visibility","no");
    player.wait("paused subtitles disabled",|s|prop(s,"sub-text").is_empty()&&prop(s,"sub-visibility")=="no");
    player.command("set","sub-visibility","yes");
    player.wait("paused subtitles restored",|s|prop(s,"sub-text").contains("controller subtitle sentinel"));
    player.command("set","pause","no");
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

#[test]
#[ignore = "requires the private software-only controller fixture"]
fn burst_seek_lands_near_latest_target_and_video_advances_after_resume() {
    use crate::native_bridge::{
        my_video_next, my_video_renderer_drop, my_video_renderer_new, PlaybackFrameInfo,
    };

    // The stock headless engine intentionally discards decoded video. A
    // child still uses the private audio server but enables its real CPU
    // frame queue without creating a Qt window or touching the GPU.
    if std::env::var_os("MYVID_CONTROLLER_FRAME_CHILD").is_none() {
        secure_test_audio();
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "controller_tests::burst_seek_lands_near_latest_target_and_video_advances_after_resume",
                "--ignored",
                "--nocapture",
            ])
            .env_remove("MYVID_HEADLESS_TEST")
            .env("MYVID_HWDEC", "software")
            .env("MYVID_CONTROLLER_FRAME_CHILD", "1")
            .env("MYVID_HW_MEMORY_PROFILE", "1")
            .stdin(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    assert_eq!(std::env::var("MYVID_HWDEC").as_deref(), Ok("software"));
    assert_eq!(std::env::var("MYVID_ISOLATED_TEST").as_deref(), Ok("1"));
    let fixture = Fixtures::new();
    let path = fixture.0.join("long-gop.mp4");
    fixture.ffmpeg([
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=30",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=660:sample_rate=48000",
        "-t",
        "18",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-threads",
        "1",
        "-g",
        "300",
        "-sc_threshold",
        "0",
        "-c:a",
        "aac",
        path.to_str().unwrap(),
    ]);
    let player = Player::new();
    player.command("set", "hwdec", "no");
    player.open(path.to_str().unwrap());
    player.wait("video and audio to start", |state| {
        count(state, "decoded-video-frames") > 0 && count(state, "played-audio-frames") > 0
    });
    struct Renderer(*mut crate::native_bridge::PlaybackRenderer);
    impl Drop for Renderer {
        fn drop(&mut self) {
            unsafe { my_video_renderer_drop(self.0) };
        }
    }
    let renderer = Renderer(my_video_renderer_new(player.0, false));
    assert!(!renderer.0.is_null());
    let next_video = || {
        let mut frame = std::mem::MaybeUninit::<PlaybackFrameInfo>::zeroed();
        let status = unsafe { my_video_next(renderer.0, frame.as_mut_ptr()) };
        assert!(status >= 0);
        (status == 1).then(|| {
            let frame = unsafe { frame.assume_init() };
            assert_eq!(frame.software, 1);
            frame.pts
        })
    };
    player.command("set", "pause", "yes");
    player.wait("paused state", |state| prop(state, "pause") == "yes");
    let seek_started = Instant::now();
    for i in 0..64 {
        player.command(
            "seek",
            if i % 2 == 0 { "15.5" } else { "4.5" },
            "absolute+exact",
        );
    }
    player.command("seek", "11.25", "absolute+exact");

    let seek_deadline = seek_started + Duration::from_millis(850);
    let landed = loop {
        if let Some(pts) = next_video().filter(|pts| (11.22..11.50).contains(pts)) {
            break pts;
        }
        assert!(
            Instant::now() < seek_deadline,
            "no matching video frame after burst: {}",
            player.snapshot()
        );
        thread::sleep(Duration::from_millis(3));
    };
    let seek_latency = seek_started.elapsed();
    let landed_state = player.wait("the exact seek completion snapshot", |state| {
        // Seek outcome is live; wait for the worker snapshot's matching
        // paused position before using its demux count as the baseline.
        prop(state, "seek-outcome") == "presented"
            && prop(state, "pause") == "yes"
            && count(state, "seek-count") > 0
            && prop(state, "time-pos")
                .parse::<f64>()
                .is_ok_and(|pts| (pts - landed).abs() < 0.0001)
            && prop(state, "seek-frame-pts")
                .parse::<f64>()
                .is_ok_and(|pts| (pts - landed).abs() < 0.0001)
    });
    player.command("set", "pause", "no");
    let resume_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if next_video().is_some_and(|pts| pts > landed + 0.12) {
            break;
        }
        assert!(
            Instant::now() < resume_deadline,
            "video stopped advancing after seek: {}",
            player.snapshot()
        );
        thread::sleep(Duration::from_millis(4));
    }
    let resumed = player.wait("the resumed playback snapshot", |state| {
        prop(state, "pause") == "no"
            && prop(state, "time-pos")
                .parse::<f64>()
                .is_ok_and(|pts| pts > landed + 0.08)
    });
    assert_eq!(
        count(&resumed, "seek-count"),
        count(&landed_state, "seek-count"),
        "resuming a ready paused target must not repeat its demux seek"
    );
    eprintln!(
        "burst seek landed on actual video PTS {landed:.3}s in {:.1}ms ({} admitted demux seeks)",
        seek_latency.as_secs_f64() * 1_000.0,
        count(&landed_state, "seek-count")
    );
    player.command("set", "pause", "yes");
    player.wait("paused for approximate drag", |state| prop(state, "pause") == "yes");
    let preview_start = Instant::now();
    player.command("seek", "13.500000000", "absolute+preview");
    let preview = player.wait("a keyframe preview", |state| prop(state, "seek-outcome") == "preview");
    let preview_ticket = count(&preview, "seek-ticket");
    let preview_epoch = count(&preview, "seek-frame-epoch");
    let keyframe = next_video().expect("preview must deliver an actual frame");
    assert!((9.95..10.05).contains(&keyframe), "real keyframe PTS {keyframe}");
    assert!(preview_epoch > 0);
    if std::env::var("MYVID_TEST_PRESENT_QUEUE").as_deref() == Ok("1")
        && std::env::var("MYVID_HW_MEMORY_PROFILE").as_deref() == Ok("1")
    {
        assert_eq!(count(&preview, "video-present-queue-limit"), 1);
        assert!(count(&preview, "video-present-queued") <= 1);
    }
    assert!((13.49..13.55).contains(&prop(&preview, "seek-target").parse().unwrap()));
    assert_eq!(prop(&preview, "pause"), "yes");

    player.command("seek", "14.400000000", "absolute+exact");
    let exact = player.wait("a separate accurate release", |state| {
        prop(state, "seek-outcome") == "presented" && count(state, "seek-ticket") > preview_ticket
    });
    let release_frame = next_video().expect("exact release must deliver an actual frame");
    assert!((14.39..14.46).contains(&release_frame), "real exact frame PTS {release_frame}");
    assert!(count(&exact, "seek-frame-epoch") > preview_epoch);
    assert_eq!(count(&exact, "seek-count"), count(&preview, "seek-count"),
        "same indexed GOP release shifted 0.9s should reuse the existing decoder");
    eprintln!("drag preview at {keyframe:.3}s, exact release at {release_frame:.3}s, both in {:.1}ms",
        preview_start.elapsed().as_secs_f64() * 1_000.0);

    // Cross a different indexed keyframe: seek again rather than needlessly
    // decoding the whole previous GOP to get to the immediate new cut.
    player.command("seek", "55", "absolute-percent+preview");
    let earlier = player.wait("preview before a keyframe boundary", |state| {
        prop(state, "seek-outcome") == "preview" && count(state, "seek-ticket") > preview_ticket
    });
    assert!(next_video().is_some_and(|pts| pts.abs() < 0.030));
    player.command("seek", "58", "absolute-percent+exact");
    let next_gop = player.wait("an exact frame on the next indexed GOP", |state| {
        prop(state, "seek-outcome") == "presented" && count(state, "seek-ticket") > count(&earlier, "seek-ticket")
    });
    assert!(next_video().is_some_and(|pts| (10.44..10.49).contains(&pts)));
    assert_eq!(count(&next_gop, "seek-count"), count(&earlier, "seek-count") + 1);

    // Supersede an in-flight exact seek only after the native demuxer
    // admitted its first target. Both targets are inside the same long GOP.
    let baseline_count = count(&next_gop, "seek-count");
    let baseline_reuse = count(&next_gop, "seek-forward-reused");
    player.command("seek", "9.60", "absolute+exact");
    let admitted_deadline = Instant::now() + Duration::from_secs(1);
    loop {
        let now = player.snapshot();
        assert_eq!(prop(&now, "seek-outcome"), "working", "missed pending seek: {now}");
        if count(&now, "seek-count") > baseline_count {
            break;
        }
        assert!(Instant::now() < admitted_deadline);
        thread::sleep(Duration::from_micros(100));
    }
    let retargeted = Instant::now();
    player.command("seek", "9.74", "absolute+exact");
    let forward = player.wait("superseding exact forward target", |state| {
        prop(state, "seek-outcome") == "presented"
            && prop(state, "time-pos").parse::<f64>().is_ok_and(|p| (9.765..9.790).contains(&p))
    });
    let pts = next_video().expect("retargeted seek must deliver a native frame");
    assert!((9.74..9.79).contains(&pts));
    assert_eq!(count(&forward, "seek-count"), baseline_count + 1);
    assert_eq!(count(&forward, "seek-forward-reused"), baseline_reuse + 1);
    eprintln!("same indexed GOP shifted release decoded {release_frame:.3}s without re-seek; next indexed GOP sought, in-flight final decoded {pts:.3}s after {:.1}ms", retargeted.elapsed().as_secs_f64() * 1000.0);

}

/// A range origin which deliberately stops the first nonzero GET reached by
/// a seek after responding to its headers. Subsequent requests are served.
struct SeekRangeHttp {
    url: String,
    requests: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    arm: std::sync::Arc<std::sync::atomic::AtomicBool>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    blocked: mpsc::Receiver<usize>,
    closed: mpsc::Receiver<bool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl SeekRangeHttp {
    fn new(bytes: Vec<u8>, min_held_offset: usize) -> Self {
        use std::sync::{atomic::AtomicBool, Arc};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/faststart.mp4", listener.local_addr().unwrap());
        let arm = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let claimed = Arc::new(AtomicBool::new(false));
        let requests=Arc::new(std::sync::atomic::AtomicUsize::new(0));let worker_requests=requests.clone();
        let (blocked_send, blocked) = mpsc::channel();
        let (closed_send, closed) = mpsc::channel();
        let (worker_arm, worker_stop) = (arm.clone(), stop.clone());
        let data = Arc::new(bytes);
        let worker = thread::spawn(move || {
            thread::scope(|s| {
                while !worker_stop.load(Ordering::Acquire) {
                    let stream = match listener.accept() {
                        Ok((stream, _)) => stream,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                            continue;
                        }
                        Err(_) => break,
                    };
                    worker_requests.fetch_add(1,Ordering::AcqRel);
                    let data = data.clone();
                    let arm = worker_arm.clone();
                    let claimed = claimed.clone();
                    let blocked_send = blocked_send.clone();
                    let closed_send = closed_send.clone();
                    s.spawn(move || {
                        let _ = Self::serve(
                            stream,
                            &data,
                            &arm,
                            &claimed,
                            min_held_offset,
                            blocked_send,
                            closed_send,
                        );
                    });
                }
            });
        });
        Self {
            url,requests,
            arm,
            stop,
            blocked,
            closed,
            worker: Some(worker),
        }
    }

    fn serve(
        mut stream: std::net::TcpStream,
        bytes: &[u8],
        arm: &std::sync::atomic::AtomicBool,
        claimed: &std::sync::atomic::AtomicBool,
        min_held_offset: usize,
        blocked: mpsc::Sender<usize>,
        closed: mpsc::Sender<bool>,
    ) -> std::io::Result<()> {
        stream.set_read_timeout(Some(Duration::from_secs(3)))?;
        stream.set_write_timeout(Some(Duration::from_secs(3)))?;
        let mut header = Vec::new();
        let mut chunk = [0; 2048];
        while !header.ends_with(b"\r\n\r\n") && header.len() < 16_384 {
            let n = stream.read(&mut chunk)?;
            if n == 0 {
                return Ok(());
            }
            header.extend_from_slice(&chunk[..n]);
        }
        let request = String::from_utf8_lossy(&header);
        let head = request.starts_with("HEAD ");
        if !head && !request.starts_with("GET ") {
            return Ok(());
        }
        let range = request.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if !name.eq_ignore_ascii_case("range") {
                return None;
            }
            let (start, end) = value.trim().strip_prefix("bytes=")?.split_once('-')?;
            Some((start.parse::<usize>().ok()?, end.parse::<usize>().ok()))
        });
        let (start, end) = range.map_or((0, bytes.len() - 1), |(start, end)| {
            (start, end.unwrap_or(bytes.len() - 1).min(bytes.len() - 1))
        });
        if start > end || end >= bytes.len() {
            write!(stream,"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",bytes.len())?;
            return Ok(());
        }
        write!(stream,"HTTP/1.1 {}\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nETag: \"mid-seek-fixture\"\r\nConnection: close\r\n",
            if range.is_some(){"206 Partial Content"}else{"200 OK"},end-start+1)?;
        if range.is_some() {
            write!(
                stream,
                "Content-Range: bytes {start}-{end}/{}\r\n",
                bytes.len()
            )?;
        }
        write!(stream, "\r\n")?;
        if head {
            return Ok(());
        }
        if start >= min_held_offset
            && arm.load(Ordering::Acquire)
            && !claimed.swap(true, Ordering::AcqRel)
        {
            let _ = blocked.send(start);
            let ended = match stream.read(&mut chunk) {
                Ok(0) => true,
                Err(e) => e.kind() == std::io::ErrorKind::ConnectionReset,
                Ok(_) => false,
            };
            let _ = closed.send(ended);
            return Ok(());
        }
        stream.write_all(&bytes[start..=end])
    }
}

impl Drop for SeekRangeHttp {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.join().unwrap();
        }
    }
}

#[test]
#[ignore = "requires tests/controller.sh private muted audio and headless sandbox"]
fn latest_seek_interrupts_a_real_blocked_range_and_delivers_exact_frame() {
    use crate::native_bridge::{
        my_video_next, my_video_renderer_drop, my_video_renderer_new, PlaybackFrameInfo,
        PlaybackRenderer,
    };

    secure_test_audio();
    let fixture = Fixtures::new();
    let movie = fixture.0.join("faststart.mp4");
    fixture.ffmpeg([
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=640x360:rate=30",
        "-t",
        "60",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-threads",
        "1",
        "-g",
        "60",
        "-keyint_min",
        "60",
        "-sc_threshold",
        "0",
        "-crf",
        "18",
        "-movflags",
        "+faststart",
        movie.to_str().unwrap(),
    ]);
    let probe = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "packet=pts_time,pos,flags",
            "-of",
            "json",
            movie.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(probe.status.success());
    let index: Value = serde_json::from_slice(&probe.stdout).unwrap();
    let far_keyframe = index["packets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|pkt| {
            pkt["flags"].as_str().unwrap().contains('K')
                && pkt["pts_time"].as_str().unwrap().parse::<f64>().unwrap() == 56.0
        })
        .unwrap();
    let far_offset = far_keyframe["pos"]
        .as_str()
        .unwrap()
        .parse::<usize>()
        .unwrap();
    const MIB: usize = 1024 * 1024;
    assert!(
        far_offset > 15 * MIB,
        "far keyframe must be beyond RAM preload: {far_offset}"
    );
    let min_held_offset = far_offset - MIB / 2;
    let origin = SeekRangeHttp::new(std::fs::read(movie).unwrap(), min_held_offset);
    let player = Player::new();
    player.open(&origin.url);
    player.wait("a real network frame before arming the blocked seek", |s| {
        s["playlist"][0]["title"].as_str() == Some(origin.url.as_str())
            && prop(s, "cache-kind") == "ram"
            && prop(s, "path") != origin.url
            && count(s, "decoded-video-frames") > 0
    });
    player.command("set", "pause", "yes");
    let paused = player.wait("paused network timeline", |s| prop(s, "pause") == "yes");
    assert!(
        count(&paused, "cache-window-end-bytes") < min_held_offset as u64,
        "the held target must be a genuine miss outside the RAM window: {paused}"
    );
    struct Renderer(*mut PlaybackRenderer);
    impl Drop for Renderer {
        fn drop(&mut self) {
            unsafe { my_video_renderer_drop(self.0) };
        }
    }
    let renderer = Renderer(my_video_renderer_new(player.0, false));
    assert!(!renderer.0.is_null());
    let mode = CString::new("absolute+exact").unwrap();
    let seek = |amount: &str| {
        let amount = CString::new(amount).unwrap();
        super::my_seek(player.0, amount.as_ptr(), mode.as_ptr())
    };
    origin.arm.store(true, Ordering::Release);
    let first = seek("56.2");
    assert_ne!(first, 0);
    let blocked_offset = origin.blocked.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(blocked_offset >= min_held_offset);
    let started = Instant::now();
    let last = seek("2.25");
    assert!(last > first);
    let deadline = started + Duration::from_millis(1600);
    let landed = loop {
        let s = player.snapshot();
        if count(&s, "seek-ticket") == last && prop(&s, "seek-outcome") == "presented" {
            break s;
        }
        assert!(
            Instant::now() < deadline,
            "latest seek waited on superseded I/O: {s}"
        );
        thread::sleep(Duration::from_millis(5));
    };
    let pts = prop(&landed, "seek-frame-pts").parse::<f64>().unwrap();
    assert!(
        pts >= 2.25 - 0.0001 && pts <= 2.25 + 1.0 / 30.0 + 0.0001,
        "{landed}"
    );
    let expected_epoch = count(&landed, "seek-frame-epoch");
    assert!(expected_epoch > 0);
    assert_eq!(prop(&landed, "pause"), "yes");
    let mut frame = std::mem::MaybeUninit::<PlaybackFrameInfo>::zeroed();
    assert_eq!(unsafe { my_video_next(renderer.0, frame.as_mut_ptr()) }, 1);
    let frame = unsafe { frame.assume_init() };
    assert_eq!(frame.software, 1);
    assert_eq!(frame.epoch, expected_epoch);
    assert!((frame.pts - pts).abs() < 0.0001);
    assert!(
        origin.closed.recv_timeout(Duration::from_secs(1)).unwrap(),
        "superseded HTTP response remained open before player shutdown"
    );
    eprintln!(
        "Superseded blocked origin range at byte {blocked_offset}, ticket {first}; {last} delivered actual exact PTS {pts:.3} in {:.1} ms",
        started.elapsed().as_secs_f64() * 1000.0
    );
    // The first range was cancelled before any target body was delivered.
    // Revisit it, then seek inside the retained bytes. Both must publish
    // an actual frame, rather than merely acknowledge a transport response.
    for (kind, target) in [("cold", 56.2_f64), ("warm", 56.53_f64)] {
        let began = Instant::now();
        let ticket = seek(&target.to_string());
        let landed = player.wait("exact network seek", |s| {
            count(s, "seek-ticket") == ticket && prop(s, "seek-outcome") == "presented"
        });
        let pts = prop(&landed, "seek-frame-pts").parse::<f64>().unwrap();
        assert!(pts >= target - 0.0001 && pts <= target + 1.0 / 30.0 + 0.0001, "{landed}");
        let mut frame = std::mem::MaybeUninit::<PlaybackFrameInfo>::zeroed();
        assert_eq!(unsafe { my_video_next(renderer.0, frame.as_mut_ptr()) }, 1);
        let frame = unsafe { frame.assume_init() };
        assert!((frame.pts - pts).abs() < 0.0001);
        eprintln!("Actual {kind} network exact seek {target:.3} → {pts:.3}: {:.1} ms",
            began.elapsed().as_secs_f64() * 1000.0);
    }
}

#[test]
#[ignore = "requires the private software-only controller fixture"]
fn isolated_corrupt_video_packet_does_not_freeze_playback() {
    use crate::native_bridge::{
        my_video_next, my_video_renderer_drop, my_video_renderer_new, PlaybackFrameInfo,
        PlaybackRenderer,
    };
    use std::io::{Seek, SeekFrom};

    if std::env::var_os("MYVID_CORRUPT_FRAME_CHILD").is_none() {
        secure_test_audio();
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "controller_tests::isolated_corrupt_video_packet_does_not_freeze_playback",
                "--ignored",
                "--nocapture",
            ])
            .env_remove("MYVID_HEADLESS_TEST")
            .env("MYVID_HWDEC", "software")
            .env("MYVID_CORRUPT_FRAME_CHILD", "1")
            .stdin(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    assert_eq!(std::env::var("MYVID_HWDEC").as_deref(), Ok("software"));
    assert_eq!(std::env::var("MYVID_ISOLATED_TEST").as_deref(), Ok("1"));
    let fixture = Fixtures::new();
    let path = fixture.0.join("one-invalid-packet.mp4");
    fixture.ffmpeg([
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=24",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000",
        "-t",
        "4",
        "-threads",
        "1",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-g",
        "24",
        "-c:a",
        "aac",
        path.to_str().unwrap(),
    ]);
    let probe = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "packet=pos,size,flags",
            "-of",
            "json",
            path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(probe.status.success());
    let index: Value = serde_json::from_slice(&probe.stdout).unwrap();
    let packet = &index["packets"][13];
    assert!(!packet["flags"].as_str().unwrap().contains('K'));
    let offset = packet["pos"].as_str().unwrap().parse::<u64>().unwrap();
    let bytes = packet["size"].as_str().unwrap().parse::<usize>().unwrap();
    assert!(bytes > 8 && bytes < 16_384);
    // Keep the container, the next keyframe and every audio packet intact.
    // FFmpeg must reject this sample's invalid H.264 NAL size, not EOF/seek.
    let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.seek(SeekFrom::Start(offset)).unwrap();
    file.write_all(&vec![0xff; bytes]).unwrap();
    drop(file);

    let player = Player::new();
    player.command("set", "hwdec", "no");
    player.open(path.to_str().unwrap());
    struct Renderer(*mut PlaybackRenderer);
    impl Drop for Renderer {
        fn drop(&mut self) {
            unsafe { my_video_renderer_drop(self.0) };
        }
    }
    let renderer = Renderer(my_video_renderer_new(player.0, false));
    assert!(!renderer.0.is_null());
    let take_pts = || {
        let mut info = std::mem::MaybeUninit::<PlaybackFrameInfo>::zeroed();
        let status = unsafe { my_video_next(renderer.0, info.as_mut_ptr()) };
        assert!(status >= 0, "software frame preparation failed");
        (status == 1).then(|| {
            let frame = unsafe { info.assume_init() };
            assert_eq!(frame.software, 1);
            frame.pts
        })
    };

    let recovered = player.wait(
        "actual video frame from clean GOP after corruption",
        |state| {
            prop(state, "pause") == "no"
                && count(state, "played-audio-frames") > 55_000
                && take_pts().is_some_and(|pts| (1.25..1.75).contains(&pts))
        },
    );
    assert_eq!(prop(&recovered, "hwdec-current"), "software");
    assert_eq!(count(&recovered, "corrupt-video-errors"), 1);
    player.command("set", "pause", "yes");
    player.wait("pause after corrupt packet recovery", |state| {
        prop(state, "pause") == "yes"
    });
    player.command("seek", "2.625", "absolute+exact");
    let sought = player.wait(
        "actual exact software frame on paused post-corruption seek",
        |state| {
            prop(state, "pause") == "yes"
                && prop(state, "seek-outcome") == "presented"
                && take_pts().is_some_and(|pts| (pts - 2.625).abs() < 0.001)
        },
    );
    assert_eq!(count(&sought, "corrupt-video-errors"), 1);
    player.command("set", "pause", "no");
    player.wait("real video advancing after resume", |state| {
        prop(state, "pause") == "no" && take_pts().is_some_and(|pts| pts > 2.75)
    });
    let eof = player.wait("EOF after recovered and resumed audio/video", |state| {
        // Continue consuming the visible queue as Qt does.
        let _ = take_pts();
        prop(state, "playback-eof") == "yes" && count(state, "played-audio-frames") > 105_000
    });
    assert_eq!(count(&eof, "corrupt-video-errors"), 1);
}

#[test]
#[ignore = "requires tests/controller.sh private muted audio and headless sandbox"]
fn stopped_private_audio_server_cannot_block_seek_stop_or_drop() {
    secure_test_audio();
    let pid = std::env::var("MYVID_PRIVATE_PULSE_PID").unwrap().parse::<u32>().unwrap();
    let private_runtime = std::env::var("PIPEWIRE_RUNTIME_DIR").unwrap();
    let env = std::fs::read(format!("/proc/{pid}/environ")).unwrap();
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).unwrap();
    assert!(matches!(exe.file_name().unwrap().to_str().unwrap(), "pipewire" | "pipewire-pulse"));
    let cmd = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap();
    assert!(cmd.split(|b| *b == 0).next().unwrap().ends_with(b"pipewire-pulse"));
    assert!(env.split(|b| *b == 0).any(|b| b == format!("PIPEWIRE_RUNTIME_DIR={private_runtime}").as_bytes()));
    let f = Fixtures::new();
    let path = f.clip("probe.mp4", "160x90");
    let player = Player::new();
    player.open(path.to_str().unwrap());
    player.wait("private audio started", |s| count(s, "played-audio-frames") > 4800);
    let kill = move |signal: &str| assert!(Command::new("kill").args([signal, &pid.to_string()]).status().unwrap().success());
    kill("-STOP");
    let resume_later = || thread::spawn(move || {
        thread::sleep(Duration::from_millis(700));
        kill("-CONT");
    });
    let guard = resume_later();
    let start = Instant::now();
    player.command("set", "pause", "yes");
    while prop(&player.snapshot(), "pause") != "yes" && start.elapsed() < Duration::from_millis(200) {
        thread::sleep(Duration::from_millis(2));
    }
    let paused = prop(&player.snapshot(), "pause") == "yes";
    player.command("seek", "0.40", "absolute+exact");
    let pts = loop {
        let state = player.snapshot();
        if prop(&state, "seek-outcome") == "presented" {
            break prop(&state, "seek-frame-pts").parse::<f64>().ok();
        }
        if start.elapsed() >= Duration::from_millis(350) {
            break None;
        }
        thread::sleep(Duration::from_millis(2));
    };
    assert!(paused, "private daemon stall blocked playback pause");
    assert!(pts.is_some_and(|t| (0.40..0.45).contains(&t)), "no exact seek output while Pulse stalled: {pts:?}");
    player.command("set", "pause", "no");
    guard.join().unwrap();
    let after_continue = count(&player.snapshot(), "played-audio-frames");
    player.wait("new PCM written after the same private daemon continues", |state| {
        count(state, "played-audio-frames") > after_continue + 1600
            && prop(state, "pause") == "no"
    });
    kill("-STOP");
    let guard = resume_later();
    player.command("stop", "", "");
    let stop_started = Instant::now();
    drop(player);
    let stop_and_drop = stop_started.elapsed();
    guard.join().unwrap();
    assert!(stop_and_drop < Duration::from_millis(150), "Stop/drop waited on daemon: {stop_and_drop:?}");
    eprintln!("private daemon stalled; paused, exact seek PTS {pts:?}, joined Stop/drop in {stop_and_drop:?}");
}

#[test]
#[ignore = "requires tests/controller.sh with private muted audio and clock diagnostics"]
fn realtime_audio_resume_rate_and_clock_stay_bounded() {
    if std::env::var_os("MYVID_AUDIO_CLOCK_DIAGNOSTICS").is_none() {
        return;
    }
    secure_test_audio();
    let f = Fixtures::new();
    let path = f.0.join("clock.mp4");
    f.ffmpeg(["-f","lavfi","-i","testsrc2=size=160x90:rate=24",
              "-f","lavfi","-i","sine=frequency=440:sample_rate=48000","-t","9",
              "-c:v","libx264","-preset","ultrafast","-threads","1","-c:a","aac",
              path.to_str().unwrap()]);
    let player = Player::new();
    player.open(path.to_str().unwrap());
    player.command("set", "volume", "99");
    let playing = player.wait("actual audio clock samples", |s| count(s, "audio-clock-samples") >= 5);
    assert_eq!(count(&playing, "volume"), 5);
    player.command("set", "pause", "yes");
    let paused = player.wait("audio pause", |s| prop(s, "pause") == "yes");
    thread::sleep(Duration::from_millis(120));
    assert_eq!(count(&paused, "played-audio-frames"), count(&player.snapshot(), "played-audio-frames"));
    player.command("set", "speed", "1.5");
    player.command("set", "pause", "no");
    let resumed = player.wait("audio resumed at 1.5x with same volume bound", |s| {
        prop(s,"pause") == "no" && prop(s,"speed") == "1.5" && count(s,"audio-clock-samples") >= 11
            && count(s,"played-audio-frames") > count(&paused,"played-audio-frames") + 16_000
    });
    let number = |key| prop(&resumed,key).parse::<f64>().unwrap();
    let (lo, hi) = (number("audio-clock-min-drift-ms"),number("audio-clock-max-drift-ms"));
    assert!(lo >= -175.0 && hi <= 175.0, "audio clock drift range {lo:.1}..{hi:.1}ms");
    eprintln!("private muted output 1x and 1.5x, clock drift {lo:.1}..{hi:.1}ms over {} samples, written frames {}",
        count(&resumed,"audio-clock-samples"),count(&resumed,"played-audio-frames"));
}

#[test]
#[ignore = "requires the private software-only controller fixture"]
fn hidden_full_video_queue_reaches_eof_and_restore_accepts_an_exact_frame() {
    use super::{my_video_expect, my_video_presented};
    use crate::native_bridge::{
        my_video_next, my_video_renderer_drop, my_video_renderer_new, PlaybackFrameInfo,
        PlaybackRenderer,
    };

    if std::env::var_os("MYVID_HIDDEN_TAIL_CHILD").is_none() {
        secure_test_audio();
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "controller_tests::hidden_full_video_queue_reaches_eof_and_restore_accepts_an_exact_frame",
                "--ignored",
                "--nocapture",
            ])
            .env_remove("MYVID_HEADLESS_TEST")
            .env_remove("MYVID_TEST_PRESENT_QUEUE")
            .env("MYVID_HWDEC", "software")
            .env("MYVID_HW_MEMORY_PROFILE", "1")
            .env("MYVID_HIDDEN_TAIL_CHILD", "1")
            .stdin(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    assert_eq!(std::env::var("MYVID_HWDEC").as_deref(), Ok("software"));
    assert_eq!(std::env::var("MYVID_ISOLATED_TEST").as_deref(), Ok("1"));
    let fixture = Fixtures::new();
    let path = fixture.clip("hidden-tail.mp4", "320x180");
    let player = Player::new();
    player.command("set", "hwdec", "no");
    my_video_expect(player.0, false);
    player.open(path.to_str().unwrap());
    player.wait(
        "the withdrawn renderer to retain just its latest due frame",
        |state| {
            count(state, "video-present-queued") == 1
                && count(state, "video-present-queue-limit") == 1
                && count(state, "dequeued-video-frames") == 0
        },
    );
    let eof = player.wait(
        "hidden playback EOF without consuming the video queue",
        |state| prop(state, "playback-eof") == "yes",
    );
    assert_eq!(count(&eof, "dequeued-video-frames"), 0);
    assert_eq!(count(&eof,"video-present-queued"),1);
    assert_eq!(count(&eof,"dropped-video-frames"),0);
    assert_eq!(prop(&eof, "time-pos"), prop(&eof, "duration"));

    struct Renderer(*mut PlaybackRenderer);
    impl Drop for Renderer {
        fn drop(&mut self) {
            unsafe { my_video_renderer_drop(self.0) };
        }
    }
    let renderer = Renderer(my_video_renderer_new(player.0, false));
    assert!(!renderer.0.is_null());
    let accept = || {
        let mut info = std::mem::MaybeUninit::<PlaybackFrameInfo>::zeroed();
        let status = unsafe { my_video_next(renderer.0, info.as_mut_ptr()) };
        assert!(status >= 0, "software frame preparation failed");
        (status == 1)
            .then(|| {
                let frame = unsafe { info.assume_init() };
                assert_eq!(frame.software, 1);
                (frame.pts, frame.epoch)
            })
            .filter(|(_, epoch)| my_video_presented(player.0, *epoch))
    };
    let previous_serial = serial(&eof);
    my_video_expect(player.0, true);
    player.wait(
        "last decoded PTS retained when showing the ended source",
        |_| accept().is_some_and(|(pts, _)| pts >= 1.45),
    );
    player.open(path.to_str().unwrap());
    player.wait(
        "software frames after showing the same source again",
        |state| serial(state) > previous_serial && accept().is_some_and(|(pts, _)| pts > 0.12),
    );
    player.command("set", "pause", "yes");
    player.wait("visible paused state", |state| {
        prop(state, "pause") == "yes"
    });
    player.command("seek", "1.3333333333", "absolute+exact");
    let exact = player.wait("paused exact frame near visible EOF", |state| {
        prop(state, "pause") == "yes"
            && prop(state, "seek-outcome") == "presented"
            && accept().is_some_and(|(pts, epoch)| {
                (pts - 1.3333333333).abs() < 0.001 && epoch == count(state, "seek-frame-epoch")
            })
    });
    assert_eq!(prop(&exact, "playback-eof"), "no");
    thread::sleep(Duration::from_millis(220));
    let held = player.snapshot();
    assert_eq!(prop(&held, "pause"), "yes");
    assert_eq!(prop(&held, "time-pos"), prop(&exact, "time-pos"));
    assert_eq!(prop(&held, "playback-eof"), "no");
}

#[test]
#[ignore = "requires tests/controller.sh private muted audio and headless sandbox"]
fn snapshot_delta_round_trips_live_playlist_clear_and_reopen() {
    secure_test_audio();
    let fixtures = Fixtures::new();
    let first = fixtures.clip("snapshot-first.mp4", "64x48");
    let second = fixtures.clip("snapshot-second.mp4", "96x64");
    let subtitle = fixtures.0.join("append-sub.srt");
    std::fs::write(&subtitle, "1\n00:00:00,000 --> 00:00:01,000\nfixture\n").unwrap();
    let player = Player::new();
    let read = |known: [u64; 2]| {
        let raw = super::my_snapshot_delta(player.0, known[0], known[1]);
        assert!(!raw.is_null());
        let value = serde_json::from_slice::<Value>(unsafe { CStr::from_ptr(raw) }.to_bytes());
        my_free(raw);
        value.unwrap()
    };
    let tokens = |v: &Value| [
        v["tracks_revision"].as_u64().unwrap(),
        v["playlist_revision"].as_u64().unwrap(),
    ];
    let initial = read([0, 0]);
    assert_eq!(initial["tracks"], serde_json::json!([]));
    assert_eq!(initial["playlist"], serde_json::json!([]));
    player.open(first.to_str().unwrap());
    let full = player.wait("first snapshot", |s| s["tracks"].as_array().unwrap().len() == 2);
    let loaded = read(tokens(&initial));
    assert_eq!(loaded["tracks"], full["tracks"]);
    assert_eq!(loaded["playlist"], full["playlist"]);
    let no_change = read(tokens(&loaded));
    assert!(no_change.get("tracks").is_none());
    assert!(no_change.get("playlist").is_none());
    player.command("sub-add", subtitle.to_str().unwrap(), "auto");
    player.wait("new external track", |s| s["tracks"].as_array().unwrap().len() == 3);
    let external = read(tokens(&loaded));
    assert_eq!(external["tracks"][2]["external"], true);
    assert!(external.get("playlist").is_none());
    player.command("stop", "", "");
    player.wait("stopped tracks empty", |s| s["tracks"].as_array().unwrap().is_empty());
    let stopped = read(tokens(&external));
    assert_eq!(stopped["tracks"], serde_json::json!([]));
    assert!(stopped.get("playlist").is_none());
    player.open(second.to_str().unwrap());
    let full = player.wait("reopened source", |s| {
        s["playlist"][0]["filename"] == second.to_str().unwrap()
            && s["tracks"].as_array().unwrap().len() == 2
    });
    let reopened = read(tokens(&stopped));
    assert_eq!(reopened["tracks"], full["tracks"]);
    assert_eq!(reopened["playlist"], full["playlist"]);
}

#[path = "network_origin.rs"]
mod network_origin;

struct HeldZip {
    url: String,
    release: Option<mpsc::Sender<()>>,
    worker: Option<thread::JoinHandle<()>>,
}
impl HeldZip {
    // A valid fast-start MP4 followed by a free box gives a large known ZIP
    // member but a small deterministic playable prefix. Files and threads
    // are private; no persistent app cache, hardware decoder or desktop.
    fn new(fixtures: &Fixtures, clip: &Path, corrupt: bool) -> Self {
        let source = fixtures.0.join("stored.zip");
        let result = Command::new("python")
            .args([
                "-c",
                r#"
import struct, sys, zipfile
clip=open(sys.argv[1],'rb').read()
free=10*1024*1024
with zipfile.ZipFile(sys.argv[2],'w',compression=zipfile.ZIP_STORED) as z:
    with z.open('preview.mp4','w') as member:
        member.write(clip+struct.pack('>I4s',free,b'free'))
        rest=free-8
        while rest:
            chunk=min(rest,64*1024);member.write(bytes(chunk));rest-=chunk
"#,
            ])
            .arg(clip)
            .arg(&source)
            .status()
            .unwrap();
        assert!(result.success());
        let mut zip = std::fs::read(source).unwrap();
        let split = clip.metadata().unwrap().len() as usize + (64 << 10);
        if corrupt {
            let last = zip.len() - 256;
            zip[last] ^= 1;
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/preview.zip", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let (release, ready) = mpsc::channel();
        let worker = thread::spawn(move || {
            let deadline = Instant::now() + TIMEOUT;
            let mut origin = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(10))
                    }
                    _ => return,
                }
            };
            origin
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            origin
                .set_write_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut request = Vec::new();
            while request.len() < 16384 && !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                if origin.read_exact(&mut byte).is_err() {
                    return;
                }
                request.push(byte[0]);
            }
            assert!(request.starts_with(b"GET /preview.zip HTTP/"));
            write!(
                origin,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                zip.len()
            )
            .unwrap();
            if origin.write_all(&zip[..split]).is_ok()
                && ready.recv_timeout(TIMEOUT + Duration::from_secs(3)).is_ok()
            {
                let _ = origin.write_all(&zip[split..]);
            }
        });
        Self {
            url,
            release: Some(release),
            worker: Some(worker),
        }
    }
    fn finish(&mut self) {
        if let Some(sender) = self.release.take() {
            let _ = sender.send(());
        }
    }
}
impl Drop for HeldZip {
    fn drop(&mut self) {
        self.release.take();
        if let Some(worker) = self.worker.take() {
            worker.join().unwrap();
        }
    }
}
fn zip_preview_fixture(fixtures: &Fixtures) -> PathBuf {
    let file = fixtures.0.join("source.mp4");
    fixtures.ffmpeg([
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=160x90:rate=24",
        "-t",
        "2",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-threads",
        "1",
        "-movflags",
        "+faststart",
        file.to_str().unwrap(),
    ]);
    file
}

#[test]
#[ignore = "requires private muted audio and headless sandbox"]
fn checked_zip_preview_decodes_before_origin_finishes_and_promotes_without_reopen() {
    secure_test_audio();
    let files = Fixtures::new();
    let clip = zip_preview_fixture(&files);
    let mut origin = HeldZip::new(&files, &clip, false);
    let player = Player::new();
    player.open(&origin.url);
    let provisional = player.wait("real decoded ZIP preview while origin is withheld", |s| {
        s["playlist"][0]["provisional"] == true
            && prop(s, "archive-crc-pending") == "yes"
            && count(s, "decoded-video-frames") > 2
    });
    let path = prop(&provisional, "path").to_owned();
    assert!(path.starts_with("http://127.0.0.1:"));
    origin.finish();
    let verified = player.wait("confirmed preview without changing row source", |s| {
        s["playlist"][0]["filename"] == path && s["playlist"][0]["provisional"].is_null()
            && prop(s, "archive-crc-pending").is_empty()
    });
    assert_eq!(serial(&provisional), serial(&verified));
    let with_cache = player.wait("ZIP-specific cache diagnostic", |s| {
        prop(s, "cache-kind") == "zip-temp"
    });
    assert!(prop(&with_cache, "cache-source-valid-bytes").is_empty());
}

#[test]
#[ignore = "requires private muted audio and headless sandbox"]
fn bad_zip_crc_revokes_only_the_exact_preview_then_plays_next_item() {
    secure_test_audio();
    let files = Fixtures::new();
    let clip = zip_preview_fixture(&files);
    let mut origin = HeldZip::new(&files, &clip, true);
    let player = Player::new();
    player.open(&format!(
        "{}
{}",
        origin.url,
        clip.display()
    ));
    let provisional = player.wait("real decoded ZIP preview before bad final CRC", |s| {
        s["playlist"][0]["provisional"] == true
            && prop(s, "archive-crc-pending") == "yes"
            && count(s, "decoded-video-frames") > 2
    });
    let old = prop(&provisional, "path").to_owned();
    origin.finish();
    let recovered = player.wait("next valid local row replaces corrupt preview", |s| {
        prop(s, "path") == clip.to_str().unwrap() && count(s, "decoded-video-frames") > 0
    });
    let rows = recovered["playlist"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["filename"], clip.to_str().unwrap());
    assert!(rows.iter().all(|row| row["filename"] != old));
    assert!(prop(&recovered, "archive-crc-pending").is_empty());
}

#[test]
#[ignore = "requires private muted audio and headless sandbox"]
fn replacing_held_zip_preview_cancels_its_epoch_and_cleans_temp_member() {
    secure_test_audio();
    let files = Fixtures::new();
    let clip = zip_preview_fixture(&files);
    let mut origin = HeldZip::new(&files, &clip, false);
    let player = Player::new();
    player.open(&origin.url);
    let provisional = player.wait("real held preview", |s| {
        s["playlist"][0]["provisional"] == true
            && prop(s, "archive-crc-pending") == "yes"
            && count(s, "decoded-video-frames") > 2
    });
    let old = prop(&provisional, "path").to_owned();
    let cache = super::cache_root();
    assert!(cache.read_dir().unwrap().any(|entry| entry.is_ok()));
    player.open(clip.to_str().unwrap());
    let local = player.wait("replacement local frames", |s| {
        prop(s, "path") == clip.to_str().unwrap() && count(s, "decoded-video-frames") > 0
    });
    origin.finish(); // The superseded ZIP can no longer promote even if the origin sends its tail.
    let deadline = Instant::now() + TIMEOUT;
    loop {
        assert!(
            Instant::now() < deadline,
            "superseded preview temp directory leaked"
        );
        if cache.read_dir().unwrap().next().is_none() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let current = player.snapshot();
    assert_eq!(serial(&current), serial(&local));
    assert_eq!(current["playlist"].as_array().unwrap().len(), 1);
    assert_ne!(current["playlist"][0]["filename"], old);
    assert!(prop(&current, "archive-crc-pending").is_empty());
}

#[test]
#[ignore = "requires tests/controller.sh private muted audio and headless sandbox"]
fn parked_actor_wakes_for_control_open_seek_stop_and_reopen() {
    use crate::native_bridge::{
        my_video_next, my_video_renderer_drop, my_video_renderer_new, PlaybackFrameInfo,
        PlaybackRenderer,
    };

    secure_test_audio();
    let fixture = Fixtures::new();
    let first = fixture.clip("from-idle.mp4", "160x90");
    let second = fixture.clip("reopened.mp4", "192x108");
    let player = Player::new();
    let idle = player.wait("initial empty snapshot", |state| {
        prop(state, "idle-active") == "yes" && state["tracks"].as_array().is_some_and(Vec::is_empty)
    });
    assert!(idle["playlist"].as_array().is_some_and(Vec::is_empty));
    thread::sleep(Duration::from_millis(100));
    player.command("set", "volume", "3");
    player.wait("idle command wakes the backend", |state| {
        prop(state, "idle-active") == "yes" && prop(state, "volume") == "3"
    });
    player.open(first.to_str().unwrap());
    let opened = player.wait("open directly from a parked worker", |state| {
        prop(state, "path") == first.to_str().unwrap()
            && count(state, "decoded-video-frames") > 0
            && count(state, "played-audio-frames") > 0
    });
    let serial_one = serial(&opened);
    assert_eq!(count(&opened, "video-params/w"), 160);
    player.command("set", "pause", "yes");
    player.wait("pause before seek", |state| prop(state, "pause") == "yes");
    player.command("seek", "0.75", "absolute+exact");
    let seek = player.wait("exact seek admitted after waking", |state| {
        prop(state, "seek-outcome") == "presented" && count(state, "seek-frame-epoch") != 0
    });
    struct Renderer(*mut PlaybackRenderer);
    impl Drop for Renderer {
        fn drop(&mut self) {
            unsafe { my_video_renderer_drop(self.0) };
        }
    }
    let renderer = Renderer(my_video_renderer_new(player.0, false));
    assert!(!renderer.0.is_null());
    let mut frame = std::mem::MaybeUninit::<PlaybackFrameInfo>::zeroed();
    assert_eq!(unsafe { my_video_next(renderer.0, frame.as_mut_ptr()) }, 1);
    let frame = unsafe { frame.assume_init() };
    assert_eq!(frame.epoch, count(&seek, "seek-frame-epoch"));
    assert!(frame.software == 1 && (frame.pts - 0.75).abs() < 0.001);
    player.command("stop", "", "");
    let stopped = player.wait("final idle metadata is published before parking", |state| {
        prop(state, "idle-active") == "yes"
            && prop(state, "path").is_empty()
            && state["tracks"].as_array().is_some_and(Vec::is_empty)
    });
    assert_eq!(prop(&stopped, "time-pos"), "0");
    assert_eq!(stopped["playlist"][0]["filename"], first.to_str().unwrap());
    thread::sleep(Duration::from_millis(100));
    player.open(second.to_str().unwrap());
    let reopened = player.wait("reopen wakes parked worker with newer metadata", |state| {
        serial(state) > serial_one
            && prop(state, "path") == second.to_str().unwrap()
            && count(state, "video-params/w") == 192
    });
    assert_eq!(
        reopened["playlist"][0]["filename"],
        second.to_str().unwrap()
    );
    drop(renderer);
    drop(player);
}

#[path = "hls_audio.rs"]
mod hls_audio;

#[test]
#[ignore = "requires private muted audio and headless sandbox"]
fn delayed_subtitle_cannot_attach_to_reopened_same_media() {
    secure_test_audio();
    let fixtures = Fixtures::new();
    let clip = fixtures.clip("same.mp4", "320x180");
    let sub = fixtures.0.join("downloaded.srt");
    std::fs::write(
        &sub,
        "1\n00:00:00,000 --> 00:00:10,000\nfixture downloaded subtitle\n",
    )
    .unwrap();
    let player = Player::new();
    player.open(clip.to_str().unwrap());
    let first = player.wait("first media generation", |s| {
        serial(s) > 0 && count(s, "track-list/count") >= 2
    });
    player.command("set", "pause", "yes");
    player.wait("paused first media", |s| prop(s, "pause") == "yes");
    player.open(clip.to_str().unwrap());
    let second = player.wait("same media re-opened as new generation", |s| {
        serial(s) > serial(&first)
    });
    let path = CString::new(sub.to_str().unwrap()).unwrap();
    assert_eq!(
        crate::my_sub_attach(player.0, path.as_ptr(), serial(&first)),
        -1
    );
    assert_eq!(
        crate::my_sub_attach(player.0, path.as_ptr(), serial(&second)),
        0
    );
    let attached = player.wait("new generation selected subtitle", |s| {
        s["tracks"].as_array().is_some_and(|tracks| {
            tracks
                .iter()
                .any(|t| t["external"] == true && t["type"] == "sub")
        }) && prop(s, "sid") != "no"
    });
    assert_eq!(serial(&attached), serial(&second));
    assert_eq!(
        attached["tracks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["external"] == true && t["type"] == "sub")
            .count(),
        1
    );
}

#[test]
#[ignore = "requires tests/controller.sh private muted audio and headless sandbox"]
fn english_tracks_and_explicit_disabled_choices_survive_playlist_revisit() {
    secure_test_audio();
    let fixtures = Fixtures::new();
    let foreign = fixtures.0.join("foreign.srt");
    let forced = fixtures.0.join("forced.srt");
    let full = fixtures.0.join("full.srt");
    for (path, text) in [(&foreign,"foreign caption"),(&forced,"forced English"),(&full,"full English caption")] {
        std::fs::write(path, format!("1\n00:00:00,000 --> 00:00:07,000\n{text}\n")).unwrap();
    }
    let first=fixtures.0.join("multi.mkv");
    fixtures.ffmpeg([
        "-f","lavfi","-i","testsrc2=size=160x90:rate=12",
        "-f","lavfi","-i","sine=frequency=440:sample_rate=48000",
        "-i",foreign.to_str().unwrap(),"-i",forced.to_str().unwrap(),"-i",full.to_str().unwrap(),
        "-map","0:v","-map","1:a","-map","1:a","-map","2:s","-map","3:s","-map","4:s",
        "-t","7","-c:v","libx264","-preset","ultrafast","-threads","1","-c:a","aac","-c:s","srt",
        "-metadata:s:a:0","language=jpn","-metadata:s:a:1","language=eng",
        "-metadata:s:s:0","language=jpn","-metadata:s:s:1","language=eng","-metadata:s:s:2","language=en-US",
        "-disposition:a:0","default","-disposition:a:1","0",
        "-disposition:s:0","default","-disposition:s:1","forced","-disposition:s:2","0",
        first.to_str().unwrap(),
    ]);
    let second=fixtures.0.join("second.mkv");std::fs::copy(&first,&second).unwrap();
    let player=Player::new();player.open(first.to_str().unwrap());
    let selected=player.wait("full English instead of foreign default/forced",|s|prop(s,"sub-text").contains("full English caption"));
    let aid=count(&selected,"aid");let sid=count(&selected,"sid");
    let track=|id,kind:&str|selected["tracks"].as_array().unwrap().iter().find(|t|t["id"].as_u64()==Some(id)&&t["type"]==kind).unwrap();
    assert_eq!(track(aid,"audio")["lang"],"eng");
    assert!(matches!(track(sid,"sub")["lang"].as_str(),Some("en-US"|"eng"|"en")));
    let foreign_sub=selected["tracks"].as_array().unwrap().iter().find(|t|t["type"]=="sub"&&t["lang"]=="jpn").unwrap()["id"].as_u64().unwrap().to_string();
    let foreign_audio=selected["tracks"].as_array().unwrap().iter().find(|t|t["type"]=="audio"&&t["lang"]=="jpn").unwrap()["id"].as_u64().unwrap().to_string();
    player.command("set","pause","yes");player.command("set","sid",&foreign_sub);player.command("set","aid",&foreign_audio);
    player.wait("explicit foreign choices",|s|prop(s,"sid")==foreign_sub&&prop(s,"aid")==foreign_audio);
    player.enqueue(second.to_str().unwrap());player.wait("two files queued",|s|count(s,"playlist-count")==2);
    player.command("playlist-next","","");
    player.wait("next file automatic English",|s|prop(s,"path")==second.to_str().unwrap()&&count(s,"sid")==sid&&count(s,"aid")==aid);
    player.command("playlist-prev","","");
    player.wait("previous explicit choices restored",|s|prop(s,"path")==first.to_str().unwrap()&&prop(s,"sid")==foreign_sub&&prop(s,"aid")==foreign_audio);
    player.command("set","sid","no");player.wait("explicit subtitles Off",|s|prop(s,"sid")=="no");
    player.command("playlist-next","","");player.wait("next automatic subtitles",|s|prop(s,"path")==second.to_str().unwrap()&&count(s,"sid")==sid);
    player.command("playlist-prev","","");player.wait("previous subtitles still Off",|s|prop(s,"path")==first.to_str().unwrap()&&prop(s,"sid")=="no");
    player.command("set","sub-visibility","no");player.command("playlist-next","","");
    player.wait("global subtitle visibility disabled prevents automatic caption",|s|prop(s,"path")==second.to_str().unwrap()&&prop(s,"sid")=="no"&&prop(s,"sub-visibility")=="no");
    player.command("sub-add",full.to_str().unwrap(),"select");
    let explicit=player.wait("explicit external selection remains available while automatic disabled",|s|prop(s,"sub-visibility")=="yes"&&s["tracks"].as_array().is_some_and(|tracks|tracks.iter().any(|t|t["external"]==true&&t["type"]=="sub"&&t["id"].as_u64()==Some(count(s,"sid")))));
    assert!(count(&explicit,"sid")>0);
}

// Dedicated profiling run only: actual production actor publishes active
// software video/audio snapshots; a packed reader polls at GUI cadence.
// Scope measurements to publication (not FFmpeg, origin, reader or test).
#[test]
#[ignore]
fn active_snapshot_producer_allocations() {
    if std::env::var_os("MYVID_TEST_SNAPSHOT_PRODUCER").is_none() { return; }
    secure_test_audio();
    assert_eq!(std::env::var("MYVID_HWDEC").as_deref(), Ok("software"));
    let fixtures = Fixtures::new();
    let file = fixtures.0.join("producer.mp4");
    fixtures.ffmpeg(["-f","lavfi","-i","testsrc2=size=320x180:rate=24",
        "-f","lavfi","-i","sine=frequency=440:sample_rate=48000","-t","7",
        "-c:v","libx264","-preset","ultrafast","-threads","1","-c:a","aac",
        "-movflags","+faststart",file.to_str().unwrap()]);
    let origin = SeekRangeHttp::new(std::fs::read(&file).unwrap(), usize::MAX);
    let local = file.to_str().unwrap();
    let sources = if std::env::var_os("MYVID_TEST_PRODUCER_REMOTE_FIRST").is_some() {
        [(origin.url.as_str(), true), (local,false)]
    } else { [(local,false), (origin.url.as_str(),true)] };
    for (source, remote) in sources {
        let player = Player::new();
        let mut reader = crate::ui_snapshot::ProducerReader::default();
        player.open(source);
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut ram_seen = false;
        loop {
            let (position, decoded, pcm, eof, ram) = reader.sample(player.0);
            ram_seen |= ram;
            if eof {
                assert!(position >= 6.8 && decoded >= 160 && pcm > 300_000,
                    "active playback not qualified: position={position} decoded={decoded} pcm={pcm}");
                assert_eq!(ram_seen, remote);
                eprintln!("PRODUCER_PLAYBACK source={} position={position} decoded={decoded} pcm={pcm}", if remote {"ram"}else{"local"});
                break;
            }
            assert!(Instant::now() < deadline, "producer playback timeout: {position}, {decoded}, {pcm}");
            thread::sleep(Duration::from_millis(50));
        }
        drop(player); // joins actor; report emitted before stop
    }
    assert_eq!(origin.requests.load(Ordering::Acquire),1);
}

#[test]
#[ignore = "requires tests/controller.sh private muted audio and headless sandbox"]
fn reused_snapshot_properties_follow_local_remote_and_audio_only_sources() {
    secure_test_audio();
    let fixtures=Fixtures::new();
    let video=fixtures.0.join("tagged.mp4");
    let audio=fixtures.0.join("tagged-audio.m4a");
    let subs=fixtures.0.join("captions.srt");
    fixtures.ffmpeg(["-f","lavfi","-i","testsrc2=size=160x90:rate=24",
        "-f","lavfi","-i","sine=frequency=440:sample_rate=48000","-t","4",
        "-c:v","libx264","-preset","ultrafast","-threads","1","-c:a","aac",
        "-metadata","title=Named video","-movflags","+faststart",video.to_str().unwrap()]);
    fixtures.ffmpeg(["-f","lavfi","-i","sine=frequency=440:sample_rate=48000","-t","4",
        "-c:a","aac","-metadata","title=Named audio",audio.to_str().unwrap()]);
    std::fs::write(&subs,"1\n00:00:00,000 --> 00:00:03,500\nproducer subtitle sentinel\n").unwrap();
    let origin=SeekRangeHttp::new(std::fs::read(&video).unwrap(),usize::MAX);
    let player=Player::new();
    player.open(video.to_str().unwrap());
    let local=player.wait("loaded tagged video",|s|prop(s,"media-title")=="Named video"&&prop(s,"audio-codec")=="aac");
    assert_eq!(prop(&local,"video-fps"),"24");
    assert!(local["properties"].get("cache-kind").is_none());
    player.command("sub-add",subs.to_str().unwrap(),"select");
    let selected=player.wait("subtitle selected",|s|prop(s,"sub-text").contains("producer subtitle sentinel"));
    assert_ne!(prop(&selected,"sid"),"no");
    player.command("set","pause","yes");
    player.wait("paused selected subtitle",|s|prop(s,"pause")=="yes"&&prop(s,"sub-text").contains("producer subtitle sentinel"));
    // Caption visibility and track are source-specific; old slot data must disappear.
    player.command("set","sub-visibility","no");
    player.wait("subtitle hidden",|s|prop(s,"sub-text").is_empty()&&prop(s,"sub-visibility")=="no");
    player.command("set","sub-visibility","yes");
    player.wait("subtitle restored",|s|prop(s,"sub-text").contains("producer subtitle sentinel"));
    player.open(&origin.url);
    let remote=player.wait("new RAM source",|s|serial(s)>serial(&selected)&&prop(s,"cache-kind")=="ram"&&prop(s,"cache-source-length-bytes").parse::<u64>().is_ok());
    assert_eq!(prop(&remote,"video-fps"),"24");
    assert_eq!(prop(&remote,"sid"),"no");
    assert!(prop(&remote,"sub-text").is_empty());
    player.open(audio.to_str().unwrap());
    let audio_only=player.wait("new tagged audio-only source",|s|serial(s)>serial(&remote)&&prop(s,"media-title")=="Named audio");
    assert_eq!(prop(&audio_only,"vid"),"no");
    assert_eq!(prop(&audio_only,"sid"),"no");
    for key in ["cache-kind","cache-source-length-bytes","cache-window-start-bytes","cache-retained-ahead-bytes","video-fps","video-frame-snap-fps","hwdec-current","video-params/w","corrupt-video-errors"] {
        assert!(audio_only["properties"].get(key).is_none(),"stale {key}: {audio_only}");
    }
    player.command("stop","","");
    let stopped=player.wait("idle after source retirement",|s|prop(s,"idle-active")=="yes"&&prop(s,"ui-dormant")=="yes");
    assert!(stopped["properties"].get("duration").is_none());
    assert!(stopped["properties"].get("audio-codec").is_none());
    player.open(video.to_str().unwrap());
    let reopened=player.wait("reopened video",|s|serial(s)>serial(&audio_only)&&prop(s,"media-title")=="Named video");
    assert_eq!(prop(&reopened,"video-fps"),"24");
    assert!(reopened["properties"].get("cache-kind").is_none());
    assert!(reopened["properties"].get("ui-dormant").is_none());
}

#[test]
#[ignore = "requires tests/controller.sh private muted audio and headless sandbox"]
fn genuine_hidden_actor_preserves_audio_and_holds_video_only_clock() {
    const TEST:&str="controller_tests::genuine_hidden_actor_preserves_audio_and_holds_video_only_clock";
    if std::env::var_os("MYVID_TEST_HIDDEN_ACTOR_CHILD").is_none(){
        secure_test_audio();
        let out=Command::new(std::env::current_exe().unwrap())
            .args(["--exact",TEST,"--ignored","--nocapture"])
            .env_remove("MYVID_HEADLESS_TEST").env("MYVID_TEST_HIDDEN_ACTOR_CHILD","1")
            .env("MYVID_HW_MEMORY_PROFILE","1").env("MYVID_HWDEC","software").output().unwrap();
        eprint!("{}",String::from_utf8_lossy(&out.stdout));eprint!("{}",String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success(),"hidden actor subprocess failed");
        return;
    }
    assert_eq!(std::env::var("MYVID_ISOLATED_TEST").as_deref(),Ok("1"));
    assert_eq!(std::env::var("PULSE_SINK").as_deref(),Ok("myvid_null"));
    assert!(std::env::var_os("MYVID_HEADLESS_TEST").is_none());
    use crate::native_bridge::{my_video_renderer_new,my_video_renderer_drop,my_video_suspend,my_video_next,PlaybackRenderer,PlaybackFrameInfo};
    struct Render(*mut PlaybackRenderer);
    impl Drop for Render{fn drop(&mut self){unsafe{my_video_renderer_drop(self.0)}}}
    impl Render{
        fn take(&self,p:&Player)->Option<f64>{
            let mut info=std::mem::MaybeUninit::<PlaybackFrameInfo>::zeroed();
            let r=unsafe{my_video_next(self.0,info.as_mut_ptr())};
            assert!(r>=0);
            if r==1{let i=unsafe{info.assume_init()};assert_eq!(i.software,1);
                assert!(crate::my_video_presented(p.0,i.epoch));Some(i.pts)}
            else{None}
        }
    }
    let fixtures=Fixtures::new();
    let av=fixtures.0.join("hidden-av.mp4");let only=fixtures.0.join("hidden-video.mp4");
    fixtures.ffmpeg(["-f","lavfi","-i","testsrc2=size=160x90:rate=24","-f","lavfi","-i","sine=frequency=440:sample_rate=48000","-t","6","-c:v","libx264","-preset","ultrafast","-threads","1","-c:a","aac",av.to_str().unwrap()]);
    fixtures.ffmpeg(["-f","lavfi","-i","testsrc2=size=160x90:rate=24","-t","5","-c:v","libx264","-preset","ultrafast","-threads","1","-an",only.to_str().unwrap()]);
    let player=Player::new();
    let render=Render(my_video_renderer_new(player.0,false));
    assert!(!render.0.is_null());
    let pos=|s:&Value|prop(s,"time-pos").parse::<f64>().unwrap_or(0.);
    let visible_wait=|ready:&dyn Fn(&Value)->bool|{
        let deadline=Instant::now()+TIMEOUT;
        loop{render.take(&player);let s=player.snapshot();if ready(&s){return s}
            assert!(Instant::now()<deadline,"visible wait: {s}");thread::sleep(Duration::from_millis(8));}
    };
    let hide=||{crate::my_video_expect(player.0,false);unsafe{my_video_suspend(render.0)};};
    crate::my_video_expect(player.0,true);
    player.open(av.to_str().unwrap());
    visible_wait(&|s|count(s,"played-audio-frames")>8_000&&count(s,"dequeued-video-frames")>5);
    hide();
    let hidden=player.wait("hidden audio advances",|s|count(s,"video-present-queued")==1&&pos(s)>0.3);
    assert_eq!(prop(&hidden,"video-hidden-hold"),"no");
    thread::sleep(Duration::from_millis(550));
    let advanced=player.snapshot();
    assert!(pos(&advanced)>pos(&hidden)+0.25);
    assert!(count(&advanced,"played-audio-frames")>count(&hidden,"played-audio-frames")+8_000);
    assert_eq!(count(&advanced,"dropped-video-frames"),count(&hidden,"dropped-video-frames"));
    assert_eq!(count(&advanced,"video-present-queued"),1);
    player.command("seek","5.4","absolute+exact");
    player.wait("hidden exact seek",|s|prop(s,"seek-outcome")=="presented"&&pos(s)>=5.4);
    let eof=player.wait("hidden real audio EOF",|s|prop(s,"playback-eof")=="yes");
    assert_eq!(count(&eof,"video-present-queued"),1);
    crate::my_video_expect(player.0,true);
    let pts=render.take(&player).expect("hidden EOF final frame");
    assert!(pts>=5.8&&pts<=6.0);
    hide();
    player.open(only.to_str().unwrap());
    let held=player.wait("video-only unexposed hold",|s|prop(s,"path")==only.to_str().unwrap()&&prop(s,"video-hidden-hold")=="yes"&&prop(s,"ui-dormant")=="yes");
    assert_eq!(prop(&held,"pause"),"no");
    thread::sleep(Duration::from_millis(450));
    let still=player.snapshot();assert_eq!(pos(&still),pos(&held));
    assert_eq!(count(&still,"decoded-video-frames"),count(&held,"decoded-video-frames"));
    player.command("seek","2.25","absolute+exact");
    let seek=player.wait("hidden video-only exact seek",|s|prop(s,"seek-outcome")=="presented"&&prop(s,"video-hidden-hold")=="yes");
    assert!((pos(&seek)-2.25).abs()<0.05);assert_eq!(count(&seek,"video-present-queued"),1);
    crate::my_video_expect(player.0,true);
    let resumed=visible_wait(&|s|pos(s)>2.55&&prop(s,"video-hidden-hold")=="no");
    assert_eq!(prop(&resumed,"pause"),"no");
    hide();
    player.wait("new internal hold",|s|prop(s,"video-hidden-hold")=="yes");
    player.command("set","pause","yes");
    let paused=player.wait("explicit hidden pause",|s|prop(s,"pause")=="yes"&&prop(s,"video-hidden-hold")=="no");
    crate::my_video_expect(player.0,true);
    render.take(&player);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(pos(&player.snapshot()),pos(&paused));
    assert_eq!(prop(&player.snapshot(),"pause"),"yes");
    eprintln!("HIDDEN_ACTOR PASS audio clock/PCM/EOF, one parked frame, video-only hold, hidden seek and explicit pause");
}

#[test]
#[ignore = "requires tests/controller.sh private muted audio and software presentation"]
fn live_rate_changes_preserve_decoder_epoch_pcm_and_frame_cadence() {
    const TEST:&str="controller_tests::live_rate_changes_preserve_decoder_epoch_pcm_and_frame_cadence";
    if std::env::var_os("MYVID_RATE_CONTINUITY_CHILD").is_none(){
        secure_test_audio();
        let out=Command::new(std::env::current_exe().unwrap())
            .args(["--exact",TEST,"--ignored","--nocapture"])
            .env_remove("MYVID_HEADLESS_TEST").env("MYVID_RATE_CONTINUITY_CHILD","1")
            .env("MYVID_AUDIO_CLOCK_DIAGNOSTICS","1").env("MYVID_HWDEC","software").output().unwrap();
        eprint!("{}",String::from_utf8_lossy(&out.stdout));eprint!("{}",String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success(),"live rate continuity subprocess failed");return;
    }
    assert_eq!(std::env::var("MYVID_ISOLATED_TEST").as_deref(),Ok("1"));
    assert_eq!(std::env::var("PULSE_SINK").as_deref(),Ok("myvid_null"));
    use crate::native_bridge::{my_video_renderer_new,my_video_renderer_drop,my_video_next,PlaybackRenderer,PlaybackFrameInfo};
    struct Render(*mut PlaybackRenderer);
    impl Drop for Render{fn drop(&mut self){unsafe{my_video_renderer_drop(self.0)}}}
    impl Render {
        fn take(&self,p:&Player)->Option<(f64,u64)>{
            let mut info=std::mem::MaybeUninit::<PlaybackFrameInfo>::zeroed();
            let r=unsafe{my_video_next(self.0,info.as_mut_ptr())};
            // The real renderer uses a nonblocking queue. Retry only busy;
            // the software fixture must never silently accept any other status.
            if r == -2 {return None;}
            assert!(matches!(r,0|1),"unexpected software renderer status: {r}");
            if r==1{let i=unsafe{info.assume_init()};assert_eq!(i.software,1);
                assert!(crate::my_video_presented(p.0,i.epoch));Some((i.pts,i.epoch))}
            else{None}
        }
    }
    let fixtures=Fixtures::new();
    for (fps,network) in [(24,false),(60,false),(24,true)] {
        let path=fixtures.0.join(format!("rate-{fps}-{}.mp4",if network{"network-main10"}else{"local"}));
        if network {
            fixtures.ffmpeg(["-f","lavfi","-i",&format!("testsrc2=size=160x90:rate={fps}"),
                "-f","lavfi","-i","sine=frequency=440:sample_rate=48000","-t","12",
                "-pix_fmt","yuv420p10le","-c:v","libx265","-preset","ultrafast","-threads","1",
                "-x265-params","pools=1:frame-threads=1:log-level=error","-c:a","aac","-movflags","+faststart",path.to_str().unwrap()]);
        } else {
            fixtures.ffmpeg(["-f","lavfi","-i",&format!("testsrc2=size=160x90:rate={fps}"),
                "-f","lavfi","-i","sine=frequency=440:sample_rate=48000","-t","12",
                "-c:v","libx264","-preset","ultrafast","-threads","1","-c:a","aac",path.to_str().unwrap()]);
        }
        // Healthy progressive HTTP origin, not an artificial stall: rate
        // changes themselves must not cause a network/demux seek.
        let origin=network.then(||SeekRangeHttp::new(std::fs::read(&path).unwrap(),usize::MAX));
        let source=origin.as_ref().map_or(path.to_str().unwrap(),|http|http.url.as_str());
        let player=Player::new();let render=Render(my_video_renderer_new(player.0,false));
        assert!(!render.0.is_null());
        crate::my_video_expect(player.0,true);player.open(source);
        let mut frames=Vec::<(f64,u64)>::new();
        let pump=|frames:&mut Vec<(f64,u64)>|{if let Some(f)=render.take(&player){frames.push(f);}};
        let wait=|frames:&mut Vec<(f64,u64)>,ready:&dyn Fn(&Value)->bool|{
            let deadline=Instant::now()+TIMEOUT;
            loop {pump(frames);let state=player.snapshot();if ready(&state){return state;}
                assert!(Instant::now()<deadline,"rate wait: {state}");thread::sleep(Duration::from_millis(2));}
        };
        let base=wait(&mut frames,&|s|count(s,"played-audio-frames")>16_000&&count(s,"dequeued-video-frames")>8);
        let epoch=frames.last().unwrap().1;let first=frames.len()-1;
        let seeks=count(&base,"seek-count");let invalidated=count(&base,"invalidated-video-frames");
        let dropped=count(&base,"dropped-video-frames");let sink=count(&base,"audio-sink-creations");
        assert_eq!(sink,1);
        let underflow=prop(&base,"audio-underflow-index").to_owned();
        let discarded=count(&base,"decoded-audio-frames").saturating_sub(count(&base,"played-audio-frames"));
        let mut played=count(&base,"played-audio-frames");let mut last_write=Instant::now();
        let mut max_gap=Duration::ZERO;
        let mut device_samples=count(&base,"audio-device-played-samples");
        assert!(device_samples>0,"Pulse device position not available: {base}");
        let device_start=device_samples;let mut last_device=Instant::now();let mut max_device_gap=Duration::ZERO;
        // Normal changes, a rapid slider burst within one filter startup,
        // both faster and slower than 1x, then return to normal.
        let start=Instant::now();let high=if fps==24{"2.2"}else{"2"};
        let schedule=[
            (0,"1.5"),(300,"0.8"),(600,high),(900,"0.5"),(1200,"1.2"),
            (1220,"1.8"),(1240,"0.6"),(1260,"1.4"),(1500,"1"),(1800,"1.25"),(2100,"1")
        ];
        let mut i=0;let mut sample=Instant::now();
        let mut pending:Option<(f64,Instant)>=None;
        let mut max_rate_delay=Duration::ZERO;let mut max_device_boundary_ms=0.0f64;
        let mut observed_boundaries=0u32;
        while start.elapsed()<Duration::from_millis(2550){
            pump(&mut frames);
            while i<schedule.len()&&start.elapsed()>=Duration::from_millis(schedule[i].0){
                player.command("set","speed",schedule[i].1);
                pending=Some((schedule[i].1.parse().unwrap(),Instant::now()));i+=1;
            }
            if sample.elapsed()>=Duration::from_millis(10){
                let s=player.snapshot();let n=count(&s,"played-audio-frames");
                assert_eq!(count(&s,"seek-count"),seeks,"rate triggered a demux seek: {s}");
                assert_eq!(count(&s,"invalidated-video-frames"),invalidated,"rate invalidated decoded output: {s}");
                assert_eq!(count(&s,"dropped-video-frames"),dropped,"rate lost a due frame: {s}");
                assert_eq!(count(&s,"audio-sink-creations"),sink,"rate replaced Pulse stream: {s}");
                assert_eq!(prop(&s,"pause"),"no");
                assert!(n>=played);
                if n>played{max_gap=max_gap.max(last_write.elapsed());played=n;last_write=Instant::now();}
                assert!(last_write.elapsed()<Duration::from_millis(160),"rate stopped accepting PCM: {s}");
                let device=count(&s,"audio-device-played-samples");
                assert!(device>=device_samples,"device clock regressed: {s}");
                if device>device_samples{max_device_gap=max_device_gap.max(last_device.elapsed());last_device=Instant::now();device_samples=device;}
                assert!(last_device.elapsed()<Duration::from_millis(160),"Pulse device stopped playing: {s}");
                if let Some((rate,when))=pending {
                    if prop(&s,"effective-speed").parse::<f64>().is_ok_and(|v|(v-rate).abs()<1e-8)
                        && prop(&s,"speed").parse::<f64>().is_ok_and(|v|(v-rate).abs()<1e-8)
                        && prop(&s,"audio-rate-boundary-speed").parse::<f64>().is_ok_and(|v|(v-rate).abs()<1e-8)
                    {
                        let boundary=count(&s,"audio-rate-boundary-sample");
                        let offset_ms=(device as i128-boundary as i128) as f64/48.0;
                        max_device_boundary_ms=max_device_boundary_ms.max(offset_ms.abs());
                        max_rate_delay=max_rate_delay.max(when.elapsed());
                        observed_boundaries+=1;pending=None;
                    }
                }
                sample=Instant::now();
            }
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(i,schedule.len());
        let settled=wait(&mut frames,&|s|prop(s,"speed")=="1"&&prop(s,"effective-speed")=="1"&&count(s,"audio-rate-boundaries")==0);
        assert_eq!(count(&settled,"seek-count"),seeks);
        assert_eq!(count(&settled,"audio-sink-creations"),sink);
        assert_eq!(count(&settled,"rebuffer-events"),count(&base,"rebuffer-events"),"healthy origin starved during rate change");
        assert!(observed_boundaries>=5&&pending.is_none(),"final requested rate did not reach audible boundary");
        assert!(max_rate_delay<Duration::from_millis(300),"rate transition delay {max_rate_delay:?}");
        assert!(max_device_boundary_ms<175.0,"device/media boundary offset {max_device_boundary_ms}ms");
        assert_eq!(count(&settled,"decoded-audio-frames").saturating_sub(count(&settled,"played-audio-frames")),discarded,
            "rate discarded generated PCM: {settled}");
        if !underflow.is_empty(){
            assert_eq!(prop(&settled,"audio-underflow-index"),underflow,"private Pulse reported a new underflow");
        }
        assert!(max_gap<Duration::from_millis(160),"rate starved PCM writes: {max_gap:?}");
        assert!(frames.len()>first+fps as usize);
        for pair in frames[first..].windows(2){
            assert_eq!(pair[0].1,epoch);assert_eq!(pair[1].1,epoch);
            assert!(((pair[1].0-pair[0].0)-1.0/fps as f64).abs()<0.001,"missing/duplicated frame at rate transition: {pair:?}");
        }
        assert!(device_samples-device_start>96_000,"Pulse did not actually play approximately 2.5s of samples");
        eprintln!("RATE_CONTINUITY {fps}fps network={network} {} exact adjacent frames, max PCM-write gap {max_gap:?}, device played {} samples max observed device-clock gap {max_device_gap:?}, sink={sink}, underflow={underflow}, {observed_boundaries} audible boundaries max request delay {max_rate_delay:?} device-vs-media offset {max_device_boundary_ms:.1}ms, seek/invalidated/dropped unchanged",frames.len()-first,device_samples-device_start);

        // Explicit pause freezes the clock and PCM. A rate update while
        // paused is deferred through the old audible tail on resume.
        player.command("set","pause","yes");
        let paused=wait(&mut frames,&|s|prop(s,"pause")=="yes");
        player.command("set","speed","1.5");
        let changed=wait(&mut frames,&|s|prop(s,"speed")=="1.5");
        thread::sleep(Duration::from_millis(100));
        let still=player.snapshot();
        assert_eq!(prop(&still,"time-pos"),prop(&paused,"time-pos"));
        assert_eq!(count(&still,"played-audio-frames"),count(&changed,"played-audio-frames"));
        assert_eq!(count(&still,"seek-count"),seeks);
        player.command("set","pause","no");
        let resumed=wait(&mut frames,&|s|prop(s,"pause")=="no"&&prop(s,"effective-speed")=="1.5"&&count(s,"played-audio-frames")>count(&still,"played-audio-frames")+3000);
        assert_eq!(count(&resumed,"seek-count"),seeks);
        assert_eq!(count(&resumed,"audio-sink-creations"),sink);
        // An explicit seek supersedes pending rate boundaries. The newest
        // requested speed applies to that fresh media generation, not the
        // previous PCM's cut. Only the explicit seek may change the epoch.
        player.command("set","speed","0.8");
        player.command("seek","5.0","absolute+exact");
        player.command("set","speed","1.25");
        let sought=wait(&mut frames,&|s|count(s,"seek-count")>seeks&&prop(s,"seek-outcome")=="presented"&&prop(s,"speed")=="1.25");
        assert_eq!(count(&sought,"seek-count"),seeks+1);
        assert_ne!(count(&sought,"seek-frame-epoch"),epoch);
        let final_state=wait(&mut frames,&|s|prop(s,"effective-speed")=="1.25"&&count(s,"played-audio-frames")>count(&sought,"played-audio-frames")+3000);
        assert_eq!(count(&final_state,"seek-count"),seeks+1);
    }
}

// Regression: actual remote actor with bounded synthetic packet-read latency. Run in the
// same private software-renderer sandbox as live_rate_changes... .
#[test]
#[ignore = "requires tests/controller.sh private muted audio and software presentation"]
fn repeated_short_remote_vod_reads_rebuffer_without_late_drop() {
    const TEST:&str="controller_tests::repeated_short_remote_vod_reads_rebuffer_without_late_drop";
    if std::env::var_os("MYVID_TEST_SHORT_VOD_READ_CHILD").is_none(){
        secure_test_audio();
        let out=Command::new(std::env::current_exe().unwrap())
            .args(["--exact",TEST,"--ignored","--nocapture"])
            .env_remove("MYVID_HEADLESS_TEST").env_remove("MYVID_TEST_SHORT_VOD_READ_ARMED")
            .env("MYVID_TEST_SHORT_VOD_READ_CHILD","1").env("MYVID_HWDEC","software")
            .env("MYVID_AUDIO_CLOCK_DIAGNOSTICS","1").output().unwrap();
        eprint!("{}",String::from_utf8_lossy(&out.stdout));eprint!("{}",String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success(),"short-read correction subprocess failed");
        let trace=String::from_utf8_lossy(&out.stderr);
        let mut run=0;let mut longest=0;let mut total=0.0;
        for line in trace.lines().filter(|s|s.starts_with("SHORT_VOD_READ ")) {
            let field=|key:&str|line.split_ascii_whitespace().find_map(|x|x.strip_prefix(key)).unwrap().parse::<f64>().unwrap();
            let ms=field("ms=");let lost=field("lost_ms=");
            if (35.0..=45.0).contains(&ms)&&lost>5.0 {run+=1;longest=longest.max(run);total+=lost;}
            else {run=0;}
        }
        assert!(longest>=20&&total>=300.0,"inconclusive pacing: longest qualifying run {longest}, uncovered wall {total:.1}ms");
        eprintln!("SHORT_VOD_QUALIFICATION longest_subthreshold_run={longest} uncovered_wall_ms={total:.1}");
        return;
    }
    assert_eq!(std::env::var("MYVID_ISOLATED_TEST").as_deref(),Ok("1"));
    use crate::native_bridge::{my_video_renderer_new,my_video_renderer_drop,my_video_next,PlaybackRenderer,PlaybackFrameInfo};
    struct Render(*mut PlaybackRenderer);
    impl Drop for Render{fn drop(&mut self){unsafe{my_video_renderer_drop(self.0)}}}
    impl Render {
        fn take(&self,p:&Player)->Option<f64>{
            let mut info=std::mem::MaybeUninit::<PlaybackFrameInfo>::zeroed();
            let r=unsafe{my_video_next(self.0,info.as_mut_ptr())};
            // The real renderer uses a nonblocking queue. Retry only busy;
            // the software fixture must never silently accept any other status.
            if r == -2 {return None;}
            assert!(matches!(r,0|1),"unexpected software renderer status: {r}");
            if r==1{let i=unsafe{info.assume_init()};assert_eq!(i.software,1);
                assert!(crate::my_video_presented(p.0,i.epoch));Some(i.pts)}
            else{None}
        }
    }
    let fixtures=Fixtures::new();
    let path=fixtures.0.join("short-read-60fps.mp4");
    fixtures.ffmpeg(["-f","lavfi","-i","testsrc2=size=160x90:rate=60","-t","8",
        "-an","-c:v","libx264","-preset","ultrafast","-threads","1","-bf","0",
        "-g","60","-movflags","+faststart",path.to_str().unwrap()]);
    for slow in [false,true] {
        let origin=SeekRangeHttp::new(std::fs::read(&path).unwrap(),usize::MAX);
        let player=Player::new();let render=Render(my_video_renderer_new(player.0,false));
        assert!(!render.0.is_null());
        crate::my_video_expect(player.0,true);player.open(&origin.url);
        let mut last_pts=0.0;
        let wait=|last_pts:&mut f64,ready:&dyn Fn(&Value)->bool|{
            let deadline=Instant::now()+TIMEOUT;
            loop {
                if let Some(pts)=render.take(&player){*last_pts=pts;}
                let state=player.snapshot();if ready(&state){return state;}
                assert!(Instant::now()<deadline,"short VOD wait: {state}");
                thread::sleep(Duration::from_millis(2));
            }
        };
        let media_pos=|s:&Value|prop(s,"time-pos").parse::<f64>().unwrap();
        let base=wait(&mut last_pts,&|s|count(s,"dequeued-video-frames")>=12&&media_pos(s)>0.2);
        assert_eq!(prop(&base,"effective-speed").parse::<f64>().unwrap(),1.0);
        let pts0=last_pts;
        let start=Instant::now();
        if slow{std::env::set_var("MYVID_TEST_SHORT_VOD_READ_ARMED","1");}
        let end=wait(&mut last_pts,&|s|count(s,"video-packets")>=count(&base,"video-packets")+30);
        std::env::remove_var("MYVID_TEST_SHORT_VOD_READ_ARMED");
        let wall=start.elapsed().as_secs_f64();
        let media=media_pos(&end)-media_pos(&base);
        let packet_delta=count(&end,"video-packets")-count(&base,"video-packets");
        let late=count(&end,"late-video-frames")-count(&base,"late-video-frames");
        let overwrites=count(&end,"fifo-overwrite-video-frames")-count(&base,"fifo-overwrite-video-frames");
        let rebuffers=count(&end,"rebuffer-events")-count(&base,"rebuffer-events");
        eprintln!("SHORT_VOD_CORRECTED slow={slow} packets={packet_delta} wall={wall:.3} media={media:.3} presented_delta={:.3} late={late} fifo_overwrite={overwrites} rebuffer={rebuffers} rate={} cache={} requests={}",
            last_pts-pts0,prop(&end,"effective-speed"),prop(&end,"cache-kind"),origin.requests.load(Ordering::Acquire));
        assert_eq!(count(&end,"seek-count"),count(&base,"seek-count"));
        assert_eq!(prop(&end,"pause"),"no");
        assert!(packet_delta>=30);
        if slow{
            assert!(wall>1.0,"too little paced read work");
            assert_eq!(late,0,"paced VOD discarded due frames");
            assert_eq!(overwrites,0,"paced VOD overwrote due frames");
            assert!(rebuffers>0,"accumulated read starvation was not accounted");
            assert!(wall-media>0.3,"clock did not suspend uncovered read time");
            let presented=last_pts-pts0;
            assert!(presented>=packet_delta as f64/60.0-0.10,
                "presented horizon did not follow actual packet supply: {presented}");
            assert!((media-presented).abs()<0.12,
                "clock diverged from presented timeline: clock={media} presented={presented}");
        }else{
            assert_eq!(late,0);assert_eq!(overwrites,0);assert_eq!(rebuffers,0);
            // Healthy same-origin rate/seek negative controls. Existing
            // live_rate_changes... also covers exact per-frame/PCM continuity.
            player.command("set","speed","1.5");
            let rate=wait(&mut last_pts,&|s|prop(s,"effective-speed")=="1.5"&&media_pos(s)>media_pos(&end)+0.35);
            assert_eq!(count(&rate,"rebuffer-events"),count(&end,"rebuffer-events"));
            assert_eq!(count(&rate,"late-video-frames"),count(&end,"late-video-frames"));
            player.command("set","pause","yes");
            wait(&mut last_pts,&|s|prop(s,"pause")=="yes");
            player.command("seek","3.0","absolute+exact");
            let seek=wait(&mut last_pts,&|s|count(s,"seek-count")>count(&rate,"seek-count")&&prop(s,"seek-outcome")=="presented");
            assert!((media_pos(&seek)-3.0).abs()<0.05);
            assert_eq!(count(&seek,"rebuffer-events"),count(&rate,"rebuffer-events"));
        }
        drop(render);drop(player);
    }
}
