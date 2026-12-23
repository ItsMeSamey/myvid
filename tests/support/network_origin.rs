use super::{count, prop, secure_test_audio, Fixtures, Player, TIMEOUT};
use crate::{
    my_video_expect, my_video_presented,
    native_bridge::{
        my_video_next, my_video_renderer_drop, my_video_renderer_new, PlaybackFrameInfo,
        PlaybackRenderer,
    },
};
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

/// Loopback HTTP with a reproducible body stall after valid fast-start MP4
/// metadata and an initial playable prefix, never a HEAD/open stall.
struct Origin {
    url: String,
    blocked: Arc<AtomicBool>,
    released: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    gets: Arc<AtomicUsize>,
    deny_new_gets: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Origin {
    fn new(bytes: Vec<u8>, cutoff: usize) -> Self {
        Self::with_validator(bytes,cutoff,true)
    }
    fn with_validator(bytes: Vec<u8>, cutoff: usize, verified:bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/stall.mp4", listener.local_addr().unwrap());
        let blocked = Arc::new(AtomicBool::new(false));
        let released = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let gets = Arc::new(AtomicUsize::new(0));
        let deny_new_gets = Arc::new(AtomicBool::new(false));
        let worker = {
            let (blocked, released, stop, gets) = (
                blocked.clone(),
                released.clone(),
                stop.clone(),
                gets.clone(),
            );
            let bytes = Arc::new(bytes);
            let deny_new_gets = deny_new_gets.clone();
            thread::spawn(move || {
                thread::scope(|scope| {
                    while !stop.load(Ordering::Acquire) {
                        let stream = match listener.accept() {
                            Ok((stream, _)) => stream,
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                thread::sleep(Duration::from_millis(4));
                                continue;
                            }
                            Err(_) => break,
                        };
                        let (blocked, released, stop, gets, bytes) = (
                            blocked.clone(),
                            released.clone(),
                            stop.clone(),
                            gets.clone(),
                            bytes.clone(),
                        );
                        let deny_new_gets = deny_new_gets.clone();
                        scope.spawn(move || {
                            let _ = Self::serve(
                                stream,
                                &bytes,
                                cutoff,
                                &blocked,
                                &released,
                                &stop,
                                &gets,
                                &deny_new_gets,
                                verified,
                            );
                        });
                    }
                });
            })
        };
        Self {
            url,
            blocked,
            released,
            stop,
            gets,
            deny_new_gets,
            worker: Some(worker),
        }
    }

    fn serve(
        mut socket: TcpStream,
        bytes: &[u8],
        cutoff: usize,
        blocked: &AtomicBool,
        released: &AtomicBool,
        stop: &AtomicBool,
        gets: &AtomicUsize,
        deny_new_gets: &AtomicBool,
        verified:bool,
    ) -> std::io::Result<()> {
        socket.set_read_timeout(Some(Duration::from_secs(2)))?;
        socket.set_write_timeout(Some(Duration::from_secs(2)))?;
        let mut reader = BufReader::new(&mut socket);
        let mut first = String::new();
        reader.read_line(&mut first)?;
        let mut range = None;
        for _ in 0..64 {
            let mut line = String::new();
            if reader.read_line(&mut line)? == 0 || line.trim().is_empty() {
                break;
            }
            if let Some((name, value)) = line.trim().split_once(':') {
                if name.eq_ignore_ascii_case("range") {
                    range = value
                        .trim()
                        .strip_prefix("bytes=")
                        .and_then(|v| v.split_once('-'))
                        .and_then(|(a, b)| {
                            Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()))
                        });
                }
            }
        }
        drop(reader);
        let head = first.starts_with("HEAD ");
        if !head && !first.starts_with("GET ") {
            return Ok(());
        }
        if !head {
            gets.fetch_add(1, Ordering::Relaxed);
            if deny_new_gets.load(Ordering::Acquire) {
                write!(socket, "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
                return Ok(());
            }
        }
        let (start, end) = range.map_or((0, bytes.len() - 1), |(a, b)| {
            (a, b.unwrap_or(bytes.len() - 1).min(bytes.len() - 1))
        });
        if start > end {
            write!(socket, "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", bytes.len())?;
            return Ok(());
        }
        write!(socket, "HTTP/1.1 {}\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n",
               if range.is_some() {"206 Partial Content"} else {"200 OK"}, end-start+1)?;
        if verified{socket.write_all(b"ETag: \"network-pause-fixture\"\r\n")?;}
        if range.is_some() {
            write!(
                socket,
                "Content-Range: bytes {start}-{end}/{}\r\n",
                bytes.len()
            )?;
        }
        write!(socket, "\r\n")?;
        if head {
            return Ok(());
        }
        let ready_end = cutoff.max(start).min(end + 1);
        socket.write_all(&bytes[start..ready_end])?;
        if ready_end <= end && !released.load(Ordering::Acquire) {
            blocked.store(true, Ordering::Release);
            while !released.load(Ordering::Acquire) && !stop.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(5));
            }
        }
        if ready_end <= end && !stop.load(Ordering::Acquire) {
            socket.write_all(&bytes[ready_end..=end])?;
        }
        Ok(())
    }
}
impl Drop for Origin {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.join().unwrap();
        }
    }
}

struct Renderer(*mut PlaybackRenderer);
impl Renderer {
    fn take(&self, player: &Player) -> Option<f64> {
        let mut frame = std::mem::MaybeUninit::<PlaybackFrameInfo>::zeroed();
        let status = unsafe { my_video_next(self.0, frame.as_mut_ptr()) };
        assert!(status >= 0, "CPU frame conversion must not fail");
        (status == 1)
            .then(|| {
                let frame = unsafe { frame.assume_init() };
                assert_eq!(frame.software, 1);
                (frame.pts, frame.epoch)
            })
            .filter(|(_, epoch)| my_video_presented(player.0, *epoch))
            .map(|(pts, _)| pts)
    }
}
impl Drop for Renderer {
    fn drop(&mut self) {
        unsafe { my_video_renderer_drop(self.0) }
    }
}

#[test]
#[ignore = "requires the private software-only controller fixture"]
fn pause_resume_during_origin_stall() {
    if std::env::var_os("MYVID_NETWORK_FRAME_CHILD").is_none() {
        secure_test_audio();
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "controller_tests::network_origin::pause_resume_during_origin_stall",
                "--ignored",
                "--nocapture",
            ])
            .env_remove("MYVID_HEADLESS_TEST")
            .env("MYVID_HWDEC", "software")
            .env("MYVID_NETWORK_FRAME_CHILD", "1")
            .stdin(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    assert_eq!(std::env::var("MYVID_HWDEC").as_deref(), Ok("software"));
    assert_eq!(std::env::var("MYVID_ISOLATED_TEST").as_deref(), Ok("1"));
    let (bytes, cutoff) = network_fixture();
    let origin = Origin::new(bytes, cutoff);
    let player = Player::new();
    player.command("set", "hwdec", "no");
    let renderer = Renderer(my_video_renderer_new(player.0, false));
    assert!(!renderer.0.is_null());
    my_video_expect(player.0, true);
    player.open(&origin.url);
    let mut last = 0.0f64;
    let mut progress = Instant::now();
    let until = progress + TIMEOUT + Duration::from_secs(2);
    loop {
        if let Some(pts) = renderer.take(&player) {
            last = last.max(pts);
            progress = Instant::now();
        }
        if last >= 2.65
            && origin.blocked.load(Ordering::Acquire)
            && progress.elapsed() >= Duration::from_millis(180)
        {
            break;
        }
        assert!(
            Instant::now() < until,
            "fixture never played to its held origin gate, last={last}, blocked={}, state={}",
            origin.blocked.load(Ordering::Acquire),
            player.snapshot()
        );
        thread::sleep(Duration::from_millis(6));
    }

    let requested = Instant::now();
    player.command("set", "pause", "yes");
    let paused = loop {
        let state = player.snapshot();
        if prop(&state, "pause") == "yes" {
            break state;
        }
        assert!(
            requested.elapsed() < Duration::from_millis(900),
            "pause actor was starved by the held network body, last real PTS={last}: {state}"
        );
        thread::sleep(Duration::from_millis(6));
    };
    let pause_latency = requested.elapsed();
    assert!(
        count(&paused, "network-pause-interrupts") >= 1,
        "no in-flight libav interrupt: {paused}"
    );
    let paused_position = prop(&paused, "time-pos").parse::<f64>().unwrap();
    assert!(
        (last - 0.35..last + 0.24).contains(&paused_position),
        "pause must use the stall clock {last}, {paused}"
    );
    thread::sleep(Duration::from_millis(420));
    let still_paused = player.snapshot();
    assert_eq!(prop(&still_paused, "pause"), "yes");
    assert_eq!(prop(&still_paused, "time-pos"), prop(&paused, "time-pos"));
    assert!(!origin.released.load(Ordering::Acquire));
    assert!(count(&still_paused, "played-audio-frames") > 40_000);
    origin.released.store(true, Ordering::Release);
    player.command("set", "pause", "no");

    let mut first_after = None;
    let start = Instant::now();
    let advancing = loop {
        if let Some(pts) = renderer
            .take(&player)
            .filter(|pts| *pts >= paused_position - 0.04)
        {
            let first = *first_after.get_or_insert(pts);
            assert!(
                first <= paused_position + 0.24,
                "resume jumped over buffered timeline: {first} vs {paused_position}"
            );
            if pts > paused_position + 0.27 {
                break pts;
            }
        }
        assert!(
            start.elapsed() < TIMEOUT,
            "video never advanced after opening the origin: {}",
            player.snapshot()
        );
        thread::sleep(Duration::from_millis(6));
    };
    assert_eq!(prop(&player.snapshot(), "hwdec-current"), "software");
    eprintln!("Origin stalled at {cutoff} bytes with {last:.3}s rendered; pause={paused_position:.3}s in {:.1}ms; resume first={:.3}s, advancing={advancing:.3}s; HTTP GETs={}",
              pause_latency.as_secs_f64() * 1000.0, first_after.unwrap(), origin.gets.load(Ordering::Relaxed));

    player.wait("responsive origin playing past the stalled segment", |_| {
        renderer.take(&player).is_some_and(|pts| pts >= 3.65)
    });
    let before = player.snapshot();
    player.command("set", "pause", "yes");
    let normal = player.wait("ordinary pause while origin remains responsive", |state| {
        prop(state, "pause") == "yes"
    });
    let normal_position = prop(&normal, "time-pos").parse::<f64>().unwrap();
    assert_eq!(count(&normal, "seek-count"), count(&before, "seek-count"));
    assert_eq!(
        count(&normal, "network-pause-interrupts"),
        count(&before, "network-pause-interrupts")
    );
    player.command("set", "pause", "no");
    let mut fresh = 0;
    let resume_started = Instant::now();
    while fresh < 5 {
        if renderer
            .take(&player)
            .is_some_and(|pts| pts > normal_position + 0.025)
        {
            fresh += 1;
        }
        assert!(
            resume_started.elapsed() < TIMEOUT,
            "ordinary resume did not produce five new video frames: {}",
            player.snapshot()
        );
        thread::sleep(Duration::from_millis(6));
    }
    let resumed = player.snapshot();
    assert_eq!(prop(&resumed, "pause"), "no");
    assert_eq!(count(&resumed, "seek-count"), count(&before, "seek-count"));
    assert_eq!(
        count(&resumed, "network-pause-interrupts"),
        count(&before, "network-pause-interrupts")
    );
    eprintln!("Responsive-origin pause/resume delivered {fresh} fresh CPU frames without extra seek or AVIO interruption");
    let rapid_start = Instant::now();
    let before_rapid = resumed;
    let before_position = prop(&before_rapid, "time-pos").parse::<f64>().unwrap();
    for _ in 0..32 {
        player.command("set", "pause", "yes");
        player.command("set", "pause", "no");
    }
    let latest_pts = std::cell::Cell::new(0.0);
    let rapid = player.wait("latest Play after rapid Pause/Play supersession", |state| {
        // Keep driving the actual production renderer, not just the clock.
        if let Some(pts) = renderer.take(&player) {
            latest_pts.set(pts);
        }
        prop(state, "pause") == "no" && latest_pts.get() > before_position + 0.13
    });
    assert!(
        rapid_start.elapsed() < Duration::from_secs(1),
        "rapid pause/play stalled"
    );
    assert_eq!(
        count(&rapid, "seek-count"),
        count(&before_rapid, "seek-count")
    );
    assert_eq!(
        count(&rapid, "network-pause-interrupts"),
        count(&before_rapid, "network-pause-interrupts")
    );
    eprintln!("32 rapid Pause/Play pairs left newest Play active at actual PTS {:.3}s without another seek", latest_pts.get());
}

fn network_fixture() -> (Vec<u8>, usize) {
    let fixture = Fixtures::new();
    let path = fixture.0.join("network-pause.mp4");
    fixture.ffmpeg([
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=640x360:rate=30",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000",
        "-t",
        "9",
        "-threads",
        "1",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-crf",
        "18",
        "-g",
        "30",
        "-c:a",
        "aac",
        "-movflags",
        "+faststart",
        path.to_str().unwrap(),
    ]);
    let probe = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "packet=pts_time,pos",
            "-of",
            "json",
            path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(probe.status.success());
    let meta: Value = serde_json::from_slice(&probe.stdout).unwrap();
    let packet = meta["packets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|packet| packet["pts_time"].as_str().unwrap().parse::<f64>().unwrap() >= 3.0)
        .unwrap();
    let cutoff = packet["pos"].as_str().unwrap().parse::<usize>().unwrap();
    let bytes = std::fs::read(&path).unwrap();
    assert!(cutoff > 200_000 && cutoff < bytes.len());
    (bytes, cutoff)
}

#[test]
#[ignore = "requires the private software-only controller fixture with HTTP RAM cache"]
fn backward_seek_uses_delivered_ram_without_origin_get() {
    if std::env::var_os("MYVID_NET_CACHE_CHILD").is_none() {
        secure_test_audio();
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "controller_tests::network_origin::backward_seek_uses_delivered_ram_without_origin_get",
                   "--ignored", "--nocapture"])
            .env_remove("MYVID_HEADLESS_TEST")
            .env("MYVID_HWDEC", "software")
            .env("MYVID_NET_CACHE_CHILD", "1")
            .stdin(Stdio::null()).status().unwrap();
        assert!(status.success());
        return;
    }
    assert_eq!(std::env::var("MYVID_HWDEC").as_deref(), Ok("software"));
    assert_eq!(std::env::var("MYVID_ISOLATED_TEST").as_deref(), Ok("1"));
    let (bytes, cutoff) = network_fixture();
    let origin = Origin::new(bytes, cutoff);
    origin.released.store(true, Ordering::Release);
    let player = Player::new();
    player.command("set", "hwdec", "no");
    let renderer = Renderer(my_video_renderer_new(player.0, false));
    assert!(!renderer.0.is_null());
    my_video_expect(player.0, true);
    player.open(&origin.url);
    player.wait(
        "genuine network video delivered past the cache test window",
        |_| renderer.take(&player).is_some_and(|pts| pts > 3.30),
    );
    player.command("set", "pause", "yes");
    player.wait("pause before backwards cache test", |state| {
        prop(state, "pause") == "yes"
    });

    let before = origin.gets.load(Ordering::Acquire);
    assert!(before > 0);
    origin.deny_new_gets.store(true, Ordering::Release);
    let requested = Instant::now();
    player.command("seek", "1.25", "absolute+exact");
    let result = player.wait(
        "cached exact backward frame after origin stops serving requests",
        |state| {
            prop(state, "pause") == "yes"
                && prop(state, "seek-outcome") == "presented"
                && renderer
                    .take(&player)
                    .is_some_and(|pts| (1.245..1.285).contains(&pts))
        },
    );
    assert_eq!(
        origin.gets.load(Ordering::Acquire),
        before,
        "a cached backward seek requested the origin"
    );
    let pts = prop(&result, "seek-frame-pts").parse::<f64>().unwrap();
    assert!((1.245..1.285).contains(&pts));
    eprintln!("Previously delivered RAM seek landed at exact CPU PTS {pts:.3}s in {:.1}ms with zero new origin requests",
              requested.elapsed().as_secs_f64() * 1000.0);
}

#[test]
#[ignore = "requires private muted audio and CPU renderer"]
fn unverified_cold_seek_refuses_without_displacing_playback() {
    if std::env::var_os("MYVID_NET_CACHE_CHILD").is_none(){
        secure_test_audio();
        let status=Command::new(std::env::current_exe().unwrap())
            .args(["--exact","controller_tests::network_origin::unverified_cold_seek_refuses_without_displacing_playback","--ignored","--nocapture"])
            .env_remove("MYVID_HEADLESS_TEST").env("MYVID_HWDEC","software").env("MYVID_NET_CACHE_CHILD","1")
            .stdin(Stdio::null()).status().unwrap();
        assert!(status.success());return;
    }
    assert_eq!(std::env::var("MYVID_HWDEC").as_deref(),Ok("software"));
    assert_eq!(std::env::var("MYVID_ISOLATED_TEST").as_deref(),Ok("1"));
    let (bytes,cutoff)=network_fixture();
    assert!(bytes.len()-cutoff>512*1024);
    let origin=Origin::with_validator(bytes,cutoff,false);
    let player=Player::new();
    player.command("set","hwdec","no");
    let renderer=Renderer(my_video_renderer_new(player.0,false));
    assert!(!renderer.0.is_null());
    my_video_expect(player.0,true);
    player.open(&origin.url);
    player.wait("unverified origin has actual PCM/video before blocked tail",|s|
        renderer.take(&player).is_some_and(|pts|pts>0.5)&&
        count(s,"played-audio-frames")>4800&&origin.blocked.load(Ordering::Acquire));
    player.command("set","pause","yes");
    let paused=player.wait("paused original timeline",|s|prop(s,"pause")=="yes");
    let previous=prop(&paused,"time-pos").parse::<f64>().unwrap();
    let ticket=count(&paused,"seek-ticket");
    let start=Instant::now();
    player.command("seek","8","absolute+exact");
    let refused=player.wait("unbuffered unverified seek rejected with visible reason",|s|{
        let raw=crate::my_poll(player.0);
        let reason=!raw.is_null()&&unsafe{std::ffi::CStr::from_ptr(raw)}.to_string_lossy().contains("server does not verify byte ranges");
        if !raw.is_null(){crate::my_free(raw);}
        count(s,"seek-ticket")>ticket&&prop(s,"seek-outcome")=="failed"&&reason
    });
    assert!(start.elapsed()<Duration::from_secs(2),"cold refusal was not prompt");
    assert_eq!(count(&refused,"seek-count"),count(&paused,"seek-count"),"cold seek changed demux");
    assert!((prop(&refused,"time-pos").parse::<f64>().unwrap()-previous).abs()<0.1);
    assert_eq!(origin.gets.load(Ordering::Acquire),1);
    origin.released.store(true,Ordering::Release);
    player.command("set","pause","no");
    let advanced=player.wait("same original PCM/video resumes",|s|
        renderer.take(&player).is_some_and(|pts|pts>previous+0.25)&&
        count(s,"played-audio-frames")>count(&paused,"played-audio-frames")+4800);
    assert_eq!(count(&advanced,"seek-count"),count(&paused,"seek-count"));
    assert_eq!(origin.gets.load(Ordering::Acquire),1);
    player.command("set","pause","yes");
    let warm_paused=player.wait("paused restored presentation",|s|prop(s,"pause")=="yes");
    let warm_ticket=count(&warm_paused,"seek-ticket");
    player.command("seek","0.25","absolute+exact");
    let warm=player.wait("subsequent cached seek presented exact frame",|s|
        count(s,"seek-ticket")>warm_ticket&&prop(s,"seek-outcome")=="presented"&&
        renderer.take(&player).is_some_and(|pts|(0.249..0.285).contains(&pts)));
    let actual=prop(&warm,"seek-frame-pts").parse::<f64>().unwrap();
    assert!((0.249..0.285).contains(&actual));
    assert_eq!(origin.gets.load(Ordering::Acquire),1);
    player.command("set","pause","no");
    let deadline=Instant::now()+Duration::from_secs(12);
    loop{
        renderer.take(&player);
        let state=player.snapshot();
        if prop(&state,"playback-eof")=="yes"{break;}
        assert!(Instant::now()<deadline,"original finite media did not drain to EOF: {state}");
        thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(origin.gets.load(Ordering::Acquire),1);
    eprintln!("Unverified cold seek rejected promptly at {previous:.3}s; same one GET resumed and drained to EOF");
}

#[test]
#[ignore = "requires private muted audio and headless sandbox"]
fn unknown_length_chunked_transport_stream_pause_resume() {
    secure_test_audio();
    let fixture=Fixtures::new();
    let path=fixture.0.join("chunked.ts");
    fixture.ffmpeg(["-f","lavfi","-i","testsrc2=size=320x180:rate=24","-f","lavfi","-i","sine=frequency=440:sample_rate=48000","-t","12","-c:v","libx264","-preset","ultrafast","-threads","1","-g","24","-c:a","aac","-f","mpegts",path.to_str().unwrap()]);
    let bytes=Arc::new(std::fs::read(path).unwrap());
    let listener=TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url=format!("http://{}/unknown.ts",listener.local_addr().unwrap());
    let stop=Arc::new(AtomicBool::new(false));
    let gets=Arc::new(AtomicUsize::new(0));
    let worker={
        let (stop,gets)=(stop.clone(),gets.clone());
        thread::spawn(move||thread::scope(|scope|{
            while !stop.load(Ordering::Acquire){
                let (mut peer,_)=match listener.accept(){Ok(v)=>v,Err(e) if e.kind()==std::io::ErrorKind::WouldBlock=>{thread::sleep(Duration::from_millis(3));continue;},Err(_)=>break};
                let (bytes,stop,gets)=(bytes.clone(),stop.clone(),gets.clone());
                scope.spawn(move||{
                    let _=peer.set_read_timeout(Some(Duration::from_secs(1)));let _=peer.set_write_timeout(Some(Duration::from_secs(1)));
                    let mut reader=BufReader::new(&mut peer);let mut first=String::new();
                    if reader.read_line(&mut first).is_err(){return;}
                    loop{let mut line=String::new();if reader.read_line(&mut line).unwrap_or(0)==0||line.trim().is_empty(){break;}}
                    drop(reader);if !first.starts_with("GET ") {let _=peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nConnection: close\r\n\r\n");return;}
                    gets.fetch_add(1,Ordering::Relaxed);
                    if peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nTransfer-Encoding: chunked\r\nAccept-Ranges: none\r\nConnection: close\r\n\r\n").is_err(){return;}
                    for chunk in bytes.chunks(32768){
                        if stop.load(Ordering::Acquire)||write!(peer,"{:x}\r\n",chunk.len()).is_err()||peer.write_all(chunk).is_err()||peer.write_all(b"\r\n").is_err(){return;}
                        thread::sleep(Duration::from_millis(12));
                    }
                    let _=peer.write_all(b"0\r\n\r\n");
                });
            }
        }))
    };
    struct Guard(Arc<AtomicBool>,Option<thread::JoinHandle<()>>);
    impl Drop for Guard{fn drop(&mut self){self.0.store(true,Ordering::Release);self.1.take().unwrap().join().unwrap();}}
    let _guard=Guard(stop,Some(worker));
    let player=Player::new();player.open(&url);
    let ready=player.wait("unknown length TS makes real audio/video progress",|s| count(s,"decoded-video-frames")>=8&&count(s,"played-audio-frames")>=4800);
    assert_eq!(prop(&ready,"cache-kind"),"ram");
    player.command("set","pause","yes");
    let paused=player.wait("unknown TS pause",|s|prop(s,"pause")=="yes");
    let played=count(&paused,"played-audio-frames");
    thread::sleep(Duration::from_millis(550));
    assert_eq!(count(&player.snapshot(),"played-audio-frames"),played);
    player.command("set","pause","no");
    player.wait("unknown TS resumes without seek",|s|prop(s,"pause")=="no"&&count(s,"played-audio-frames")>played+4800&&count(s,"decoded-video-frames")>count(&paused,"decoded-video-frames"));
    assert_eq!(gets.load(Ordering::Relaxed),1,"forward-only origin must not be reopened while buffered");
    player.command("set","pause","yes");
    player.wait("unknown TS parked",|s|prop(s,"pause")=="yes");
}

/// A genuinely VBR source: six seconds of almost-free video, then noisy
/// lossless frames. A byte-fraction stripe ends well before current playback
/// even though the actual media packets are retained in the first GET.
#[test]
#[ignore = "requires private software controller and bounded isolated cache"]
fn vbr_cache_timeline_follows_media_packets(){
    if std::env::var_os("MYVID_VBR_MAP_CHILD").is_none(){
        secure_test_audio();
        let status=Command::new(std::env::current_exe().unwrap()).args([
            "--exact","controller_tests::network_origin::vbr_cache_timeline_follows_media_packets","--ignored","--nocapture"
        ]).env_remove("MYVID_HEADLESS_TEST").env("MYVID_HWDEC","software")
          .env("MYVID_COMPRESSED_CACHE_MIB","16").env("MYVID_VBR_MAP_CHILD","1")
          .stdin(Stdio::null()).status().unwrap();
        assert!(status.success());return
    }
    let fixture=Fixtures::new();
    let source=fixture.0.join("vbr-map.mp4");
    fixture.ffmpeg(["-f","lavfi","-i","color=c=gray:s=640x360:r=24:d=6",
        "-f","lavfi","-i","testsrc2=size=640x360:rate=24:duration=8,noise=alls=64:allf=t",
        "-filter_complex_threads","1","-filter_complex","[0:v][1:v]concat=n=2:v=1:a=0[v]",
        "-map","[v]","-c:v","libx264","-preset","ultrafast","-qp","0","-threads","1","-g","24",
        "-keyint_min","24","-sc_threshold","0","-movflags","+faststart",source.to_str().unwrap()]);
    let data=std::fs::read(&source).unwrap();
    let p=Command::new("ffprobe").args(["-v","error","-select_streams","v:0","-show_packets",
        "-show_entries","packet=pts_time,pos,size","-of","json",source.to_str().unwrap()]).output().unwrap();
    assert!(p.status.success());
    let probe:Value=serde_json::from_slice(&p.stdout).unwrap();
    let packets=probe["packets"].as_array().unwrap();
    let field=|p:&Value,k:&str|p[k].as_str().unwrap().parse::<f64>().unwrap();
    let cutoff=packets.iter().filter(|p|field(p,"pts_time")<6.75)
        .map(|p|(field(p,"pos")+field(p,"size"))as usize).max().unwrap();
    assert!(data.len()>16*1024*1024&&14.0*cutoff as f64/(data.len() as f64)<3.5,
        "fixture must expose byte/time mismatch and exceed cache: {} {cutoff}",data.len());
    let origin=Origin::new(data,cutoff);
    let player=Player::new();
    let renderer=Renderer(my_video_renderer_new(player.0,false));assert!(!renderer.0.is_null());
    my_video_expect(player.0,true);player.open(&origin.url);
    let ranges=|state:&Value|{
        let count=prop(state,"cache-time-count").parse::<usize>().unwrap_or(0).min(8);
        (0..count).filter_map(|i|{
            let a=prop(state,&format!("cache-time-start-{i}")).parse::<f64>().ok()?;
            let b=prop(state,&format!("cache-time-end-{i}")).parse::<f64>().ok()?;
            Some((a,b))
        }).collect::<Vec<_>>()
    };
    let contains=|rs:&[(f64,f64)],at:f64|rs.iter().any(|&(a,b)|a<=at&&at<=b);
    let last=std::cell::Cell::new(0.0f64);
    let playing=player.wait("VBR cache mapping while actual frames play",|s|{
        if let Some(pts)=renderer.take(&player){last.set(pts);}
        let at=prop(s,"time-pos").parse::<f64>().unwrap_or(0.);
        last.get()>3.5&&at>3.5&&at<5.5&&prop(s,"cache-time-kind")=="mapped"
            &&contains(&ranges(s),at)&&contains(&ranges(s),last.get())
            &&prop(s,"cache-sample-stale")!="yes"
            &&prop(s,"cache-media-packet-retained")=="yes"
    });
    let at=prop(&playing,"time-pos").parse::<f64>().unwrap();
    let old_end=prop(&playing,"duration").parse::<f64>().unwrap()
        *count(&playing,"cache-window-end-bytes") as f64/count(&playing,"cache-source-length-bytes") as f64;
    assert!(old_end<at,"legacy byte fraction should misclassify this frame: {old_end} vs {at}");
    eprintln!("VBR actual PTS={:.3} playhead={at:.3} mapped={:?}; old byte-fraction end={old_end:.3}",last.get(),ranges(&playing));
    player.command("set","pause","yes");
    let paused=player.wait("paused timestamp map",|s|{
        renderer.take(&player);
        prop(s,"pause")=="yes"&&contains(&ranges(s),prop(s,"time-pos").parse().unwrap_or(-1.))
    });
    let paused_at=prop(&paused,"time-pos").to_owned();
    thread::sleep(Duration::from_millis(320));assert_eq!(prop(&player.snapshot(),"time-pos"),paused_at);
    let gets=origin.gets.load(Ordering::Relaxed);
    player.command("seek","1.25","absolute+exact");
    let rewind=player.wait("warm backward timestamp map",|s|{
        if let Some(pts)=renderer.take(&player){last.set(pts);}
        prop(s,"seek-pending")!="yes"&&(last.get()-1.25).abs()<0.06&&contains(&ranges(s),last.get())
            &&prop(s,"cache-sample-stale")!="yes"
    });
    assert_eq!(origin.gets.load(Ordering::Relaxed),gets,"warm rewind must use retained bytes");
    assert!(contains(&ranges(&rewind),1.25));
    // A verified cold seek replaces the sampled byte neighborhood. Old
    // cached-time estimates must not remain at the former position.
    origin.released.store(true,Ordering::Release);
    player.command("seek","12.5","absolute+exact");
    let cold=player.wait("cold seek reprojects actual media packet",|s|{
        if let Some(pts)=renderer.take(&player){last.set(pts);}
        prop(s,"seek-pending")!="yes"&&(last.get()-12.5).abs()<0.10&&contains(&ranges(s),last.get())
            &&prop(s,"cache-sample-stale")!="yes"
            &&count(s,"cache-window-start-bytes")>cutoff as u64
    });
    assert!(!contains(&ranges(&cold),1.25),"old sampled cache time leaked: {}",cold);
    eprintln!("VBR cold PTS={:.3} mapped={:?}",last.get(),ranges(&cold));
}
