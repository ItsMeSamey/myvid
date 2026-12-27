//! Resolve the saved video track before constructing its decoder.
pub(super) fn open_initial_video<T>(
    choice: Option<&str>,
    audio_available: bool,
    is_video: impl Fn(usize) -> bool,
    best: impl FnOnce() -> Option<usize>,
    mut open: impl FnMut(usize) -> Option<T>,
) -> Option<T> {
    // An audio decoder can carry the loaded row without initializing a
    // graphics device. Preserve the existing video-only Off behavior:
    // admit that row through its usable video, then apply Off as before.
    if choice == Some("no") && audio_available {
        return None;
    }
    // Same one-based stream ID and media type checks as track selection.
    let preferred = choice
        .and_then(|id| id.parse::<usize>().ok())
        .and_then(|id| id.checked_sub(1))
        .filter(|&index| is_video(index));
    if let Some(index) = preferred {
        if let Some(video) = open(index) {
            return Some(video);
        }
    }
    // An unsuccessful preferred decoder can fall back to the best
    // different stream. Opening the identical failed decoder again is
    // not a different fallback and would repeat its device allocation.
    best().filter(|&index| Some(index) != preferred).and_then(open)
}

pub(super) fn needs_post_open_restore(choice: &str, selected: Option<&str>) -> bool {
    // Only a video-only row admitted through its default video needs
    // this post-open Off transition. The numeric choice was handled.
    choice == "no" && selected != Some("no")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attempts(
        choice: Option<&str>, audio: bool, default: Option<usize>,
        video_streams: &[usize], failed: &[usize],
    ) -> (Option<usize>, Vec<usize>, usize) {
        let mut opened = Vec::new();
        let mut best_calls = 0;
        let selected = open_initial_video(
            choice, audio,
            |index| video_streams.contains(&index),
            || { best_calls += 1; default },
            |index| { opened.push(index); (!failed.contains(&index)).then_some(index) },
        );
        (selected, opened, best_calls)
    }

    #[test]
    fn remembered_video_constructed_once_without_default_or_restore() {
        assert_eq!(attempts(Some("3"), true, Some(0), &[0,2], &[]),
            (Some(2), vec![2], 0));
        assert_eq!(attempts(Some("1"), false, Some(0), &[0,2], &[]),
            (Some(0), vec![0], 0));
        assert!(!needs_post_open_restore("3", Some("3")));
        assert!(!needs_post_open_restore("3", Some("1")));
    }

    #[test]
    fn absent_invalid_or_nonvideo_choice_uses_default_once() {
        for choice in [None, Some("0"), Some("bad"), Some("2"), Some("999")] {
            assert_eq!(attempts(choice, true, Some(0), &[0,2], &[]),
                (Some(0), vec![0], 1));
        }
        assert_eq!(attempts(Some("2"), true, None, &[0,2], &[]),
            (None, vec![], 1));
        assert!(!needs_post_open_restore("2", Some("1")));
    }

    #[test]
    fn disabled_video_skips_construction_with_audio_but_preserves_video_only_off() {
        assert_eq!(attempts(Some("no"), true, Some(0), &[0], &[]),
            (None, vec![], 0));
        assert!(!needs_post_open_restore("no", Some("no")));
        assert_eq!(attempts(Some("no"), false, Some(0), &[0], &[]),
            (Some(0), vec![0], 1));
        assert!(needs_post_open_restore("no", Some("1")));
        // Keep the existing admission failure when neither track can open.
        assert_eq!(attempts(Some("no"), false, Some(0), &[0], &[0]),
            (None, vec![0], 1));
    }

    #[test]
    fn failed_preferred_tries_only_distinct_default_once() {
        assert_eq!(attempts(Some("3"), true, Some(0), &[0,2], &[2]),
            (Some(0), vec![2,0], 1));
        assert_eq!(attempts(Some("3"), false, Some(2), &[0,2], &[2]),
            (None, vec![2], 1));
        assert_eq!(attempts(Some("3"), true, None, &[0,2], &[2]),
            (None, vec![2], 1));
        assert_eq!(attempts(Some("3"), false, Some(0), &[0,2], &[0,2]),
            (None, vec![2,0], 1));
        assert!(!needs_post_open_restore("3", Some("1")));
        assert!(!needs_post_open_restore("3", Some("no")));
    }
}
