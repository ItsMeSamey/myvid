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
