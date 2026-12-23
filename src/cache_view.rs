use crate::transport::{is_adaptive_manifest, CacheStats, Progressive};
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

#[derive(Default)]
pub struct CacheView {
    next_sample: Option<Instant>,
    source: Option<(u64, u64)>,
    path: String,
    ram_id: Option<u64>,
    stale: bool,
    health:Option<&'static str>,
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
    fn classify(&mut self, view: View) {
        self.view = view;
        self.ram_id = None;
        self.stale = false;
        self.health=None;
    }

    fn reset_source(&mut self, epoch: u64, serial: u64, path: &str) {
        let source = (epoch, serial);
        if self.source != Some(source) || self.path != path {
            self.source = Some(source);
            self.path.clear();
            self.path.push_str(path);
            self.next_sample = None;
            self.classify(View::None);
        }
    }

    fn mark_missed(&mut self) {
        // Only a coherent sample for the same stream/path can be retained.
        // The absence of a try_lock sample is not an empty cache.
        self.stale = matches!(self.view, View::Ram(Some(_)));
    }

    fn record_ram(&mut self, id: u64, stats: Option<CacheStats>) -> bool {
        if self.ram_id != Some(id) {
            self.classify(View::Ram(None));
            self.ram_id = Some(id);
        }
        if let Some(stats) = stats {
            self.view = View::Ram(Some(stats));
            self.stale = false;
            true
        } else {
            self.mark_missed();
            false
        }
    }

    pub fn update(
        &mut self,
        epoch: u64,
        serial: u64,
        path: &str,
        streams: Option<&Mutex<Vec<Progressive>>>,
        out: &mut HashMap<String, String>,
    ) {
        self.reset_source(epoch, serial, path);
        let now = Instant::now();
        if path.is_empty() {
            self.next_sample = None;
            self.classify(View::None);
        } else if self.next_sample.is_none_or(|at| now >= at) {
            let direct = || {
                if is_adaptive_manifest(path) && (path.starts_with("http://") || path.starts_with("https://")) {
                    View::Adaptive
                } else if path.starts_with("http://") || path.starts_with("https://") {
                    View::Direct
                } else { View::None }
            };
            let sampled = if let Some(streams) = streams {
                if let Ok(streams) = streams.try_lock() {
                    if let Some(stream) = streams.iter().find(|s| s.url == path) {
                        if stream.extracted_zip() {
                            self.classify(View::ExtractedZip);
                            true
                        } else {
                            let sampled=self.record_ram(stream.cache_identity(),stream.cache_stats());
                            if let Some(health)=stream.transfer_health(){self.health=Some(health);}
                            sampled
                        }
                    } else {
                        self.classify(direct());
                        true
                    }
                } else {
                    self.mark_missed();
                    false
                }
            } else {
                self.classify(direct());
                true
            };
            // Existing actor snapshots retry a missed lock promptly, without
            // creating a separate timer or blocking a decoder/transport.
            self.next_sample = Some(now + Duration::from_millis(if sampled {250} else {50}));
        }
        self.view.write(out);
        if let Some(health)=self.health{out.insert("cache-health".into(),health.into());}
        if self.stale {
            out.insert("cache-sample-stale".into(), "yes".into());
        }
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
    fn misses_preserve_only_coherent_same_stream_sample() {
        let sample = CacheStats {
            allocated_bytes: 256, limit_bytes: 1024, reserve_bytes: 0, reserve_limit_bytes: 128,
            source_allocated_bytes: 128, source_valid_bytes: 70, cursor: 75,
            interval: Some((50,100)), source_length: Some(200),
            range_verified: true, strong_validator: true,
        };
        let mut cache=CacheView::default();
        cache.reset_source(1,1,"http://localhost/one");
        assert!(cache.record_ram(123,Some(sample)));
        assert!(!cache.record_ram(123,None));
        assert!(cache.stale);
        let mut out=HashMap::new();cache.view.write(&mut out);
        assert_eq!(out["cache-window-start-bytes"], "50");
        assert!(cache.record_ram(123,Some(sample)) && !cache.stale);
        assert!(!cache.record_ram(124,None) && !cache.stale);
        out.clear();cache.view.write(&mut out);
        assert!(!out.contains_key("cache-window-start-bytes"));
        cache.record_ram(124,Some(sample));
        cache.reset_source(1,1,"http://localhost/two");
        cache.mark_missed();
        assert!(!cache.stale);
        out.clear();cache.view.write(&mut out);assert!(out.is_empty());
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
