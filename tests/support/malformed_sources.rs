use super::*;

fn displayed_status(player: &Player) -> String {
    let value = super::super::my_poll(player.0);
    assert!(!value.is_null());
    let status = unsafe { CStr::from_ptr(value) }
        .to_string_lossy()
        .into_owned();
    my_free(value);
    status
}

#[test]
#[ignore = "requires tests/controller.sh private muted audio and headless sandbox"]
fn malformed_subtitle_cue_does_not_stop_movie_or_hide_later_caption() {
    secure_test_audio();
    let f = Fixtures::new();
    let clip = f.clip("damaged_caption.mp4", "160x90");
    std::fs::write(
        clip.with_extension("srt"),
        b"1\n00:00:00,050 --> 00:00:00,400\ninvalid \xff caption\n\n2\n00:00:00,500 --> 00:00:01,350\nA valid later subtitle\n",
    ).unwrap();
    let player = Player::new();
    player.open(clip.to_str().unwrap());
    let running = player.wait("later valid subtitle while movie runs", |s| {
        let status = displayed_status(&player);
        assert!(
            !status.starts_with("Playback failed"),
            "damaged optional caption stopped movie: {s}"
        );
        prop(s, "sub-text").contains("A valid later subtitle")
            && prop(s, "pause") == "no"
            && count(s, "played-audio-frames") > 3000
            && count(s, "decoded-video-frames") > 10
    });
    assert!(!prop(&running, "sub-text").contains("invalid"));
    assert_eq!(count(&running, "discarded-caption-packets"), 1);
    player.wait("normal playback EOF after malformed subtitle", |s| {
        prop(s, "playback-eof") == "yes"
    });
}

#[test]
#[ignore = "requires tests/controller.sh private muted audio and headless sandbox"]
fn repeated_invalid_open_reports_error_then_actual_media_recovers() {
    secure_test_audio();
    let f = Fixtures::new();
    let valid = f.clip("healthy_after_error.mp4", "160x90");
    let empty = f.0.join("empty.mp4");
    std::fs::write(&empty, []).unwrap();
    let truncated = f.0.join("incomplete_header.mp4");
    let data = std::fs::read(&valid).unwrap();
    std::fs::write(&truncated, &data[..17]).unwrap();
    let player = Player::new();
    for invalid in [&empty, &truncated, &empty] {
        player.open(invalid.to_str().unwrap());
        let rejected = player.wait("actual demux-open error", |s| {
            displayed_status(&player).starts_with("Cannot open media:")
                && prop(s, "idle-active") == "yes"
                && s["playlist"][0]["filename"].as_str() == invalid.to_str()
        });
        assert!(rejected["tracks"]
            .as_array()
            .is_some_and(|tracks| tracks.is_empty()));
        player.command("stop", "", "");
    }
    player.open(valid.to_str().unwrap());
    let playing = player.wait("real A/V after repeated failed opens", |s| {
        prop(s, "hwdec-current") == "software"
            && prop(s, "pause") == "no"
            && count(s, "decoded-video-frames") > 5
            && count(s, "played-audio-frames") > 3000
    });
    assert!(displayed_status(&player).is_empty(), "{playing}");
    player.command("set", "pause", "yes");
    player.wait("paused healthy successor", |s| prop(s, "pause") == "yes");
    player.command("seek", "0.80", "absolute+exact");
    let landed = player.wait("exact healthy successor frame", |s| {
        prop(s, "seek-outcome") == "presented"
    });
    assert!(prop(&landed, "seek-frame-pts")
        .parse::<f64>()
        .is_ok_and(|t| (0.80..0.85).contains(&t)));
    player.command("set", "pause", "no");
    player.wait("healthy successor reaches real EOF", |s| {
        prop(s, "playback-eof") == "yes"
    });
}

// Mutate only a known container codec identifier. Payload and timing stay
// valid, and the tests independently verify that FFmpeg demuxed the stream.
fn change_first_codec_id(path: &Path, original: &[u8], invalid: &[u8], occurrences: usize) {
    assert_eq!(original.len(), invalid.len());
    let mut data = std::fs::read(path).unwrap();
    assert_eq!(data.windows(original.len()).filter(|w| *w == original).count(), occurrences);
    let at = data.windows(original.len()).position(|w| w == original).unwrap();
    data[at..at + original.len()].copy_from_slice(invalid);
    std::fs::write(path, data).unwrap();
}

#[test]
#[ignore = "requires tests/controller.sh private muted audio and headless sandbox"]
fn demuxed_unsupported_decoder_reports_track_cause_not_missing_stream() {
    use ffmpeg_next as ffmpeg;
    secure_test_audio();
    ffmpeg::init().unwrap();
    let f = Fixtures::new();
    let audio = f.0.join("unsupported.wav");
    // A valid RIFF/WAVE stream with an unregistered non-PCM format tag.
    let size = 3200u32;
    let mut wav = Vec::new();
    wav.extend(b"RIFF"); wav.extend((36 + size).to_le_bytes());
    wav.extend(b"WAVEfmt "); wav.extend(16u32.to_le_bytes());
    wav.extend(0xa123u16.to_le_bytes()); wav.extend(1u16.to_le_bytes());
    wav.extend(8000u32.to_le_bytes()); wav.extend(16000u32.to_le_bytes());
    wav.extend(2u16.to_le_bytes()); wav.extend(16u16.to_le_bytes());
    wav.extend(b"data"); wav.extend(size.to_le_bytes());
    wav.resize(wav.len() + size as usize, 0);
    std::fs::write(&audio, wav).unwrap();
    let video = f.0.join("unsupported.mkv");
    f.ffmpeg(["-f", "lavfi", "-i", "testsrc2=size=64x48:rate=24", "-t", "0.5",
        "-c:v", "libx264", "-preset", "ultrafast", "-threads", "1", video.to_str().unwrap()]);
    change_first_codec_id(&video, b"V_MPEG4/ISO/AVC", b"V_FAKE4/ISO/AVC", 1);
    let mut receipts = Vec::new();
    for (path, kind, name) in [(&audio, ffmpeg::media::Type::Audio, "audio"),
                               (&video, ffmpeg::media::Type::Video, "video")] {
        let input = ffmpeg::format::input(path).expect("fixture demux must succeed");
        let stream = input.streams().find(|s| s.parameters().medium() == kind)
            .expect("actual eligible track must exist");
        let id = stream.parameters().id();
        let cause = if kind == ffmpeg::media::Type::Audio {
            ffmpeg::codec::context::Context::from_parameters(stream.parameters()).unwrap()
                .decoder().audio().err().expect("actual decoder must fail")
        } else {
            crate::native::open_decoder_for_rate(stream.parameters(), "software", 24.0)
                .err().expect("actual decoder must fail")
        };
        let expected = format!("Cannot open media: {name} stream {} ({}) decoder: {cause}",
            stream.index() + 1, id.name());
        drop(input);
        // Each independently admitted source has a fresh controller. Await its
        // actual terminal error, not the expected text: the baseline must log
        // both wrong decoder statuses instead of timing out on its first one.
        let player = Player::new();
        player.open(path.to_str().unwrap());
        player.wait("actual decoder admission error", |s| {
            prop(s, "idle-active") == "yes"
                && s["playlist"][0]["filename"].as_str() == path.to_str()
                && displayed_status(&player).starts_with("Cannot open media:")
        });
        let actual = displayed_status(&player);
        eprintln!("decoder admission {name}: expected={expected:?} actual={actual:?}");
        receipts.push((name, expected, actual));
    }
    // A real subtitle-only source is not a failed audio/video decoder.
    let text = f.0.join("only.srt");
    let captions = f.0.join("only.mkv");
    std::fs::write(&text, b"1\n00:00:00,000 --> 00:00:01,000\nfixture\n").unwrap();
    f.ffmpeg(["-i", text.to_str().unwrap(), "-c:s", "srt", captions.to_str().unwrap()]);
    let input = ffmpeg::format::input(&captions).unwrap();
    assert!(input.streams().all(|s| !matches!(s.parameters().medium(),
        ffmpeg::media::Type::Audio | ffmpeg::media::Type::Video)));
    drop(input);
    let player = Player::new();
    player.open(captions.to_str().unwrap());
    let expected = format!("Cannot open media: {}", ffmpeg::Error::StreamNotFound);
    player.wait("actual source has no playable AV tracks", |s| {
        prop(s, "idle-active") == "yes"
            && s["playlist"][0]["filename"].as_str() == captions.to_str()
            && displayed_status(&player).starts_with("Cannot open media:")
    });
    let actual = displayed_status(&player);
    eprintln!("decoder admission no AV: expected={expected:?} actual={actual:?}");
    receipts.push(("no AV", expected, actual));
    assert!(receipts.iter().all(|(_, expected, actual)| expected == actual),
        "actual independent decoder admission receipts: {receipts:?}");
}

#[test]
#[ignore = "requires tests/controller.sh private muted audio and headless sandbox"]
fn failed_preferred_decoder_preserves_healthy_default_fallback() {
    secure_test_audio();
    let f = Fixtures::new();
    let clips = f.0.join("fallback.mkv");
    f.ffmpeg(["-f", "lavfi", "-i", "anullsrc=r=8000:cl=mono",
        "-f", "lavfi", "-i", "anullsrc=r=8000:cl=mono", "-t", "1.0",
        "-map", "0:a", "-map", "1:a", "-metadata:s:a:0", "language=eng",
        "-metadata:s:a:1", "language=jpn", "-disposition:a:0", "0",
        "-disposition:a:1", "default", "-c:a", "pcm_s16le", clips.to_str().unwrap()]);
    change_first_codec_id(&clips, b"A_PCM/INT/LIT", b"A_INVALID/LIT", 2);
    let player = Player::new();
    player.open(clips.to_str().unwrap());
    let playing = player.wait("healthy second audio decoder selected", |s| {
        prop(s, "aid") == "2" && count(s, "played-audio-frames") > 1000
    });
    assert!(displayed_status(&player).is_empty(), "{playing}");
    player.wait("fallback real EOF", |s| prop(s, "playback-eof") == "yes");
}

#[test]
#[ignore = "requires tests/controller.sh private muted audio and headless sandbox"]
fn persistently_broken_external_captions_are_retired_without_stopping_av() {
    secure_test_audio();
    let f = Fixtures::new();
    let clip = f.clip("unusable_captions.mp4", "160x90");
    let mut notes = Vec::<u8>::new();
    for i in 0..16 {
        writeln!(
            notes,
            "{}\n00:00:00,{:03} --> 00:00:00,{:03}",
            i + 1,
            i * 60,
            i * 60 + 40
        )
        .unwrap();
        notes.extend_from_slice(b"bad \xff subtitle\n\n");
    }
    std::fs::write(clip.with_extension("srt"), notes).unwrap();
    let player = Player::new();
    let next = f.clip("clean_after_subtitles.mp4", "160x90");
    player.open(&format!("{}\n{}", clip.display(), next.display()));
    let ongoing = player.wait("main video/audio while the bad sidecar is retired", |s| {
        prop(s, "sid") == "no"
            && displayed_status(&player).starts_with("Subtitles unavailable:")
            && prop(s, "pause") == "no"
            && count(s, "decoded-video-frames") >= 8
            && count(s, "played-audio-frames") > 3000
    });
    assert_eq!(count(&ongoing, "discarded-caption-packets"), 8);
    assert!(prop(&ongoing, "sub-text").is_empty());
    let failed_id = ongoing["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["type"] == "sub" && t["external"] == true)
        .and_then(|t| t["id"].as_u64())
        .expect("failed track must still be listed");
    player.command("playlist-next", "", "");
    let other = player.wait("select the next playlist item", |s| {
        prop(s, "playlist-pos") == "1" && displayed_status(&player).is_empty()
    });
    player.command("playlist-prev", "", "");
    player.wait(
        "returning to the old item does not retry the rejected sidecar",
        |s| {
            serial(s) != serial(&other)
                && prop(s, "playlist-pos") == "0"
                && prop(s, "sid") == "no"
                && prop(s, "sub-text").is_empty()
                && displayed_status(&player).is_empty()
                && count(s, "discarded-caption-packets") == 0
        },
    );
    player.command("set", "sid", &failed_id.to_string());
    player.wait("the same external track is deliberately retryable", |s| {
        displayed_status(&player).starts_with("Subtitles unavailable:")
            && prop(s, "sid") == "no"
            && count(s, "discarded-caption-packets") == 8
    });
    let replacement = f.0.join("replacement.srt");
    std::fs::write(
        &replacement,
        b"1\n00:00:00,200 --> 00:00:01,400\nReplacement works\n",
    )
    .unwrap();
    player.command("sub-add", replacement.to_str().unwrap(), "select");
    player.wait(
        "a valid replacement clears only its subtitle warning",
        |s| displayed_status(&player).is_empty() && prop(s, "sub-text") == "Replacement works",
    );
    player.wait("playlist advances after recovering subtitles", |s| {
        prop(s, "playlist-pos") == "1" && displayed_status(&player).is_empty()
    });
    player.command("stop", "", "");
    player.wait("Stop does not retain a caption warning", |s| {
        prop(s, "idle-active") == "yes" && displayed_status(&player).is_empty()
    });
    player.open(next.to_str().unwrap());
    let fresh = player.wait("new source is unaffected by older caption state", |s| {
        s["playlist"][0]["filename"].as_str() == next.to_str()
            && prop(s, "pause") == "no"
            && count(s, "played-audio-frames") > 2000
            && displayed_status(&player).is_empty()
    });
    assert_eq!(count(&fresh, "discarded-caption-packets"), 0);
}

#[test]
#[ignore = "requires tests/controller.sh private muted audio and headless sandbox"]
fn malformed_embedded_cue_leaves_later_caption_and_primary_streams() {
    secure_test_audio();
    let f = Fixtures::new();
    let original = f.clip("healthy.mp4", "160x90");
    let raw = f.0.join("cues.srt");
    let embedded = f.0.join("embedded.mkv");
    std::fs::write(&raw,
        b"1\n00:00:00,050 --> 00:00:00,400\ninvalid \xff caption\n\n2\n00:00:00,500 --> 00:00:01,350\nA valid embedded subtitle\n").unwrap();
    f.ffmpeg([
        "-i",
        original.to_str().unwrap(),
        "-i",
        raw.to_str().unwrap(),
        "-map",
        "0:v",
        "-map",
        "0:a",
        "-map",
        "1:s",
        "-c",
        "copy",
        embedded.to_str().unwrap(),
    ]);
    let player = Player::new();
    player.open(embedded.to_str().unwrap());
    let running = player.wait("later valid embedded subtitle and healthy movie", |s| {
        let status = displayed_status(&player);
        assert!(!status.starts_with("Playback failed"), "{status}");
        prop(s, "sub-text").contains("A valid embedded subtitle")
            && prop(s, "pause") == "no"
            && count(s, "decoded-video-frames") > 10
            && count(s, "played-audio-frames") > 3000
    });
    assert_eq!(count(&running, "discarded-caption-packets"), 1);
    player.wait("normal embedded-caption movie EOF", |s| {
        prop(s, "playback-eof") == "yes"
    });
}
