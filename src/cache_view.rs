use crate::transport::{is_adaptive_manifest, CacheStats, Progressive};
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

#[derive(Default)]
pub struct CacheView {
    at: Option<Instant>,
    source: Option<(u64, u64)>,
    view: View,
}

#[derive(Default)]
enum View {
    #[default]
    None,
    Direct,
    Adaptive,
    ExtractedZip,
    Ram(Option<CacheStats>),
}

impl CacheView {
    pub fn update(
        &mut self,
        epoch: u64,
        serial: u64,
        path: &str,
        streams: Option<&Mutex<Vec<Progressive>>>,
        out: &mut HashMap<String, String>,
    ) {
        let source = (epoch, serial);
        if self.source != Some(source) {
            self.source = Some(source);
            self.at = None;
            self.view = View::None;
        }
        if path.is_empty() {
            self.at = None;
            self.view = View::None;
        } else if self
            .at
            .is_none_or(|at| at.elapsed() >= Duration::from_millis(250))
        {
            self.at = Some(Instant::now());
            let http = path.starts_with("http://") || path.starts_with("https://");
            if let Some(streams) = streams {
                if let Ok(streams) = streams.try_lock() {
                    self.view = if let Some(stream) = streams.iter().find(|s| s.url == path) {
                        if stream.extracted_zip() {
                            View::ExtractedZip
                        } else {
                            View::Ram(stream.cache_stats())
                        }
                    } else if http && is_adaptive_manifest(path) {
                        View::Adaptive
                    } else if http {
                        View::Direct
                    } else {
                        View::None
                    };
                }
            } else {
                self.view = if http && is_adaptive_manifest(path) {
                    View::Adaptive
                } else if http {
                    View::Direct
                } else {
                    View::None
                };
            }
        }
        self.view.write(out);
    }
}

impl View {
    fn write(&self, out: &mut HashMap<String, String>) {
        let label = match self {
            Self::None => return,
            Self::Direct => "direct",
            Self::Adaptive => "adaptive",
            Self::ExtractedZip => "zip-temp",
            Self::Ram(_) => "ram",
        };
        out.insert("cache-kind".into(), label.into());
        let Self::Ram(Some(s)) = self else { return };
        for (key, bytes) in [
            ("cache-global-allocated-bytes", s.allocated_bytes),
            ("cache-global-limit-bytes", s.limit_bytes),
            ("cache-global-reserve-bytes", s.reserve_bytes),
            ("cache-global-reserve-limit-bytes", s.reserve_limit_bytes),
            ("cache-source-allocated-bytes", s.source_allocated_bytes),
            ("cache-source-valid-bytes", s.source_valid_bytes),
            ("cache-cursor-bytes", s.cursor),
        ] {
            out.insert(key.into(), bytes.to_string());
        }
        if let Some(length) = s.source_length {
            out.insert("cache-source-length-bytes".into(), length.to_string());
        }
        out.insert(
            "cache-range-verified".into(),
            if s.range_verified { "yes" } else { "no" }.into(),
        );
        out.insert(
            "cache-strong-validator".into(),
            if s.strong_validator { "yes" } else { "no" }.into(),
        );
        if let Some((lo, hi)) = s
            .interval
            .filter(|(lo, hi)| *lo <= s.cursor && s.cursor <= *hi)
        {
            out.insert("cache-window-start-bytes".into(), lo.to_string());
            out.insert("cache-window-end-bytes".into(), hi.to_string());
            out.insert(
                "cache-retained-backward-bytes".into(),
                (s.cursor - lo).to_string(),
            );
            out.insert(
                "cache-retained-ahead-bytes".into(),
                (hi - s.cursor).to_string(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_are_not_time_and_window_is_exact() {
        let mut out = HashMap::new();
        View::Ram(Some(CacheStats {
            allocated_bytes: 256,
            limit_bytes: 1024,
            reserve_bytes: 0,
            reserve_limit_bytes: 128,
            source_allocated_bytes: 128,
            source_valid_bytes: 70,
            cursor: 75,
            interval: Some((50, 100)),
            source_length: Some(200),
            range_verified: true,
            strong_validator: true,
        }))
        .write(&mut out);
        assert_eq!(out["cache-source-valid-bytes"], "70");
        assert_eq!(out["cache-retained-backward-bytes"], "25");
        assert_eq!(out["cache-retained-ahead-bytes"], "25");
        assert_eq!(out["cache-source-length-bytes"], "200");
        assert_eq!(out["cache-range-verified"], "yes");
        assert_eq!(out["cache-strong-validator"], "yes");
        assert!(!out.contains_key("demuxer-cache-time"));
        out.clear();
        View::Ram(Some(CacheStats {
            allocated_bytes: 256,
            limit_bytes: 1024,
            reserve_bytes: 0,
            reserve_limit_bytes: 128,
            source_allocated_bytes: 128,
            source_valid_bytes: 70,
            cursor: 75,
            interval: Some((80, 100)),
            source_length: None,
            range_verified: false,
            strong_validator: false,
        }))
        .write(&mut out);
        assert!(!out.contains_key("cache-retained-backward-bytes"));
        assert!(!out.contains_key("cache-source-length-bytes"));
    }

    #[test]
    fn transitions_do_not_reuse_old_source_telemetry() {
        let mut view = CacheView::default();
        let mut out = HashMap::new();
        view.update(1, 1, "https://example.invalid/video.m3u8", None, &mut out);
        assert_eq!(out["cache-kind"], "adaptive");
        view.view = View::Ram(None);
        out.clear();
        view.update(2, 1, "https://example.invalid/video.mp4", None, &mut out);
        assert_eq!(out["cache-kind"], "direct");
        out.clear();
        view.update(2, 2, "/test/video.mp4", None, &mut out);
        assert!(out.is_empty());
    }
}
