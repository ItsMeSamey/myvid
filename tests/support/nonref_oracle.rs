//! An end-to-end software oracle for the same bounded FFmpeg NONREF path
//! used on CUDA. No display, GPU device or real audio session is needed.
use super::*;
use crate::native_bridge::{
    my_video_next, my_video_renderer_drop, my_video_renderer_new, PlaybackFrameInfo,
    PlaybackRenderer,
};

const RESULT: &str = "MYVID_NONREF_ORACLE ";
const TEST: &str = "controller_tests::nonref_oracle::nonref_exact_seek_pixels_and_resumed_motion";

struct Renderer(*mut PlaybackRenderer);
impl Renderer {
    fn new(player: &Player) -> Self {
        let ptr = my_video_renderer_new(player.0, false);
        assert!(!ptr.is_null());
        Self(ptr)
    }

    fn take(&self) -> Option<(f64, u64, String)> {
        let mut out = std::mem::MaybeUninit::<PlaybackFrameInfo>::zeroed();
        let status = unsafe { my_video_next(self.0, out.as_mut_ptr()) };
        assert!(status >= 0, "native software frame admission failed");
        (status == 1).then(|| {
            let frame = unsafe { out.assume_init() };
            assert_eq!(frame.software, 1);
            let hash = unsafe { &*self.0 }.visible_yuv_fingerprint().unwrap();
            (frame.pts, frame.epoch, format!("{hash:016x}"))
        })
    }
}
impl Drop for Renderer {
    fn drop(&mut self) {
        unsafe { my_video_renderer_drop(self.0) };
    }
}

fn exact_frame(player: &Player, renderer: &Renderer, target: f64) -> Value {
    let before = count(&player.snapshot(), "seek-ticket");
    player.command("seek", &target.to_string(), "absolute+exact");
    let snapshot = player.wait("new exact seek receipt", |s| {
        count(s, "seek-ticket") > before
            && prop(s, "seek-outcome") == "presented"
            && prop(s, "seek-target")
                .parse::<f64>()
                .is_ok_and(|p| (p - target).abs() < 1e-5)
    });
    let (pts, epoch, fingerprint) = renderer.take().expect("no exact native frame");
    assert_eq!(epoch, count(&snapshot, "seek-frame-epoch"));
    assert!((target - 1e-5..=target + 1.0 / 30.0 + 1e-5).contains(&pts));
    assert!((prop(&snapshot, "seek-frame-pts").parse::<f64>().unwrap() - pts).abs() < 1e-7);
    serde_json::json!([pts, fingerprint])
}

fn child(path: &str, enabled: bool) {
    assert!(std::env::var_os("MYVID_HEADLESS_TEST").is_none());
    assert_eq!(std::env::var("MYVID_ISOLATED_TEST").as_deref(), Ok("1"));
    assert_eq!(std::env::var("MYVID_HWDEC").as_deref(), Ok("software"));
    assert_eq!(std::env::var("PULSE_SINK").as_deref(), Ok("myvid_null"));
    let player = Player::new();
    player.open(path);
    let initialized = player.wait("actual video and private PCM", |s| {
        count(s, "decoded-video-frames") > 0 && count(s, "played-audio-frames") > 0
    });
    assert_eq!(count(&initialized, "video-decoder-workers"), 1);
    assert!(count(&initialized, "volume") <= 5);
    let renderer = Renderer::new(&player);
    player.command("set", "pause", "yes");
    player.wait("paused", |s| prop(s, "pause") == "yes");

    let exact: Vec<_> = [
        0.012, 5.80, 5.992, 6.020, 1.13, 11.63, 11.96, 7.25, 4.91, 9.4,
    ]
    .into_iter()
    .map(|target| exact_frame(&player, &renderer, target))
    .collect();
    let after_seeks = player.snapshot();
    let marked = count(&after_seeks, "seek-nonref-prefix-packets");
    assert_eq!(
        marked > 100,
        enabled,
        "wrong early NONREF coverage: {after_seeks}"
    );

    // Verify the normal decoder is restored through the first eight new
    // motion frames and that actual muted PCM resumes from the same cut.
    let audio_start = count(&after_seeks, "played-audio-frames");
    let mut recovered = Vec::new();
    let mut last = exact.last().unwrap()[0].as_f64().unwrap();
    player.command("set", "pause", "no");
    let deadline = Instant::now() + TIMEOUT;
    while recovered.len() < 8 {
        if let Some((pts, _, fingerprint)) = renderer.take() {
            assert!(
                (last + 0.01..last + 0.045).contains(&pts),
                "motion skipped: {last} -> {pts}"
            );
            recovered.push(serde_json::json!([pts, fingerprint]));
            last = pts;
        }
        assert!(
            Instant::now() < deadline,
            "native motion failed to resume: {}",
            player.snapshot()
        );
        thread::sleep(Duration::from_millis(2));
    }
    player.wait("new private PCM after resuming", |s| {
        count(s, "played-audio-frames") > audio_start + 1600
    });

    // An explicitly selected external timeline must keep normal decoding.
    player.command("set", "pause", "yes");
    player.wait("paused for external track", |s| prop(s, "pause") == "yes");
    let external = std::env::var_os("MYVID_NONREF_ORACLE_EXTERNAL")
        .map(Into::into).unwrap_or_else(|| Path::new(path).with_file_name("external.wav"));
    player.command("audio-add", external.to_str().unwrap(), "select");
    let external_selected = player.wait("external audio selected", |s| {
        prop(s, "aid")
            .parse::<usize>()
            .is_ok_and(|id| id >= 1_000_000)
    });
    let external_frame = exact_frame(&player, &renderer, 5.8);
    assert_eq!(external_frame, exact[1]);
    assert_eq!(
        count(&player.snapshot(), "seek-nonref-prefix-packets"),
        count(&external_selected, "seek-nonref-prefix-packets")
    );
    println!(
        "{RESULT}{}",
        serde_json::json!({"exact":exact,"motion":recovered,"prefix":marked})
    );
}

#[test]
#[ignore = "requires tests/controller.sh private muted audio sandbox"]
fn nonref_exact_seek_pixels_and_resumed_motion() {
    if let Ok(path) = std::env::var("MYVID_NONREF_ORACLE_FIXTURE") {
        return child(
            &path,
            std::env::var_os("MYVID_TEST_AVC_NONREF_CPU").is_some(),
        );
    }
    secure_test_audio();
    for codec in ["h264","hevc8","hevc10","hevc10-open"] {
        run_oracle(codec);
    }
}
fn run_oracle(codec:&str) {
    let fixture = Fixtures::new();
    let clip = fixture.0.join("reordered.mp4");
    let external = fixture.0.join("external.wav");
    let (encoder,params,pix)=match codec {
        "h264"=>("libx264","keyint=180:min-keyint=180:scenecut=0:open-gop=0:bframes=3:b-pyramid=normal","yuv420p"),
        "hevc8"=>("libx265","keyint=180:min-keyint=180:scenecut=0:open-gop=0:bframes=4:b-pyramid=1:pools=1:frame-threads=1:log-level=error","yuv420p"),
        "hevc10"=>("libx265","keyint=180:min-keyint=180:scenecut=0:open-gop=0:bframes=4:b-pyramid=1:pools=1:frame-threads=1:log-level=error","yuv420p10le"),
        "hevc10-open"=>("libx265","keyint=180:min-keyint=180:scenecut=0:open-gop=1:bframes=4:b-pyramid=1:pools=1:frame-threads=1:log-level=error","yuv420p10le"),
        _=>panic!("unsupported fixture codec")
    };
    fixture.ffmpeg([
        "-f","lavfi","-i","testsrc2=size=320x180:rate=30",
        "-f","lavfi","-i","sine=frequency=440:sample_rate=48000",
        "-t","12","-c:v",encoder,"-preset","veryfast","-threads","1",
        if codec=="h264"{"-x264-params"}else{"-x265-params"},params,
        "-pix_fmt",pix,"-tag:v",match codec{"h264"=>"avc1","hevc8"=>"hvc1",_=>"hev1"},"-c:a","aac",clip.to_str().unwrap(),
    ]);
    fixture.ffmpeg([
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=550:sample_rate=48000",
        "-t",
        "12",
        "-c:a",
        "pcm_s16le",
        external.to_str().unwrap(),
    ]);
    let reordered = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "packet=pts,dts",
            "-of",
            "csv=p=0",
            clip.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(reordered.status.success());
    assert!(
        String::from_utf8_lossy(&reordered.stdout)
            .lines()
            .filter_map(|line| line.split_once(','))
            .filter(|(pts, dts)| pts != dts)
            .count()
            > 100
    );
    let run = |enable, source: &str| {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", TEST, "--ignored", "--nocapture"])
            .env_remove("MYVID_HEADLESS_TEST")
            .env("MYVID_HWDEC", "software")
            .env("MYVID_HW_MEMORY_PROFILE", "1")
            .env("MYVID_NONREF_ORACLE_FIXTURE", source)
            .env("MYVID_NONREF_ORACLE_EXTERNAL", &external)
            .env_remove("MYVID_TEST_AVC_NONREF_CPU");
        if enable {
            cmd.env("MYVID_TEST_AVC_NONREF_CPU", "1");
        }
        let out = cmd.output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "{stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        // Single-threaded libtest may print "test ... " before the
        // receipt on the same line. Accept the marker, still require its
        // complete JSON payload and report all output if it is missing.
        let record = stdout.lines().find_map(|s| s.split_once(RESULT).map(|(_, record)| record))
            .unwrap_or_else(|| panic!("missing NONREF receipt:\n{stdout}\n{}", String::from_utf8_lossy(&out.stderr)));
        serde_json::from_str::<Value>(record).unwrap()
    };
    let base = run(false, clip.to_str().unwrap());
    let candidate = run(true, clip.to_str().unwrap());
    assert_eq!(base["exact"], candidate["exact"]);
    assert_eq!(base["motion"], candidate["motion"]);
    eprintln!("{codec}: identical visible YUV fingerprints and PTS at 10 exact seeks + 8 resumed frames; {} early packets submitted in NONREF",candidate["prefix"]);
    // Use identical bytes through an ordinary validator-backed HTTP path.
    // Each child has its own adapter/cache, and the origin stays stable.
    let origin = SeekRangeHttp::new(std::fs::read(&clip).unwrap(), usize::MAX);
    let remote_base = run(false, &origin.url);
    let remote_candidate = run(true, &origin.url);
    assert_eq!(base["exact"], remote_base["exact"]);
    assert_eq!(base["motion"], remote_base["motion"]);
    assert_eq!(remote_base["exact"], remote_candidate["exact"]);
    assert_eq!(remote_base["motion"], remote_candidate["motion"]);
    assert_eq!(origin.requests.load(Ordering::Acquire), 2, "each remote run needs just one GET");
    eprintln!("{codec} remote: identical 10 exact + 8 resumed fingerprints; {} early packets, 1 GET/run", remote_candidate["prefix"]);
}
