use crate::transport::{is_adaptive_manifest, CacheStats, Progressive};
use crate::snapshot::PropertySink;
use crate::cache_time::Projection;
use crate::playback::Playback;
use std::{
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
    projection:Projection,
    seek_generation:Option<u64>,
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
        self.projection=Projection::default();
    }

    fn reset_source(&mut self, epoch: u64, serial: u64, path: &str) {
        let source = (epoch, serial);
        if self.source != Some(source) || self.path != path {
            self.source = Some(source);
            self.path.clear();
            self.path.push_str(path);
            self.next_sample = None;
            self.seek_generation=None;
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
        playback:Option<&Playback>,
        out: &mut impl PropertySink,
    ) {
        self.reset_source(epoch, serial, path);
        let generation=playback.map(Playback::cache_seek_generation);
        if self.seek_generation!=generation{
            self.seek_generation=generation;
            self.next_sample=None;
            self.mark_missed();
        }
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
                            let probe=playback.and_then(Playback::cache_probe);
                            let sample=stream.cache_stats_with_probe(probe.map(|p|p.bytes.0));
                            let sampled=self.record_ram(stream.cache_identity(),sample.map(|s|s.0));
                            if let Some((stats,media))=sample{
                                self.projection=playback.map_or_else(Projection::default,|p|
                                    p.cache_projection(probe,stats.interval,media,stats.source_length));
                            }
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
        if matches!(self.view,View::Ram(Some(_))){
            const START:[&str;8]=["cache-time-start-0","cache-time-start-1","cache-time-start-2","cache-time-start-3","cache-time-start-4","cache-time-start-5","cache-time-start-6","cache-time-start-7"];
            const END:[&str;8]=["cache-time-end-0","cache-time-end-1","cache-time-end-2","cache-time-end-3","cache-time-end-4","cache-time-end-5","cache-time-end-6","cache-time-end-7"];
            let ranges=self.projection.ranges();out.put("cache-time-count",ranges.len());
            if !ranges.is_empty(){out.put("cache-time-kind",if self.projection.complete{"complete"}else{"mapped"});}
            for(i,range)in ranges.iter().enumerate(){out.put(START[i],range.start);out.put(END[i],range.end);}
            if let Some((range,cached))=self.projection.current{
                out.put("cache-media-packet-start",range.start);out.put("cache-media-packet-end",range.end);
                out.put("cache-media-packet-retained",if cached{"yes"}else{"no"});
            }
        }
        if let Some(health)=self.health{out.put("cache-health", health);}
        if self.stale {
            out.put("cache-sample-stale", "yes");
        }
    }
}

impl View {
    fn write(&self, out: &mut impl PropertySink) {
        let label = match self {
            Self::None => return,
            Self::Direct => "direct",
            Self::Adaptive => "adaptive",
            Self::ExtractedZip => "zip-temp",
            Self::Ram(_) => "ram",
        };
        out.put("cache-kind", label);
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
            out.put(key, bytes);
        }
        if let Some(length) = s.source_length {
            out.put("cache-source-length-bytes", length);
        }
        out.put("cache-range-verified", if s.range_verified { "yes" } else { "no" });
        out.put("cache-strong-validator", if s.strong_validator { "yes" } else { "no" });
        if let Some((lo, hi)) = s
            .interval
            .filter(|(lo, hi)| *lo <= s.cursor && s.cursor <= *hi)
        {
            out.put("cache-window-start-bytes", lo);
            out.put("cache-window-end-bytes", hi);
            out.put("cache-retained-backward-bytes", s.cursor - lo);
            out.put("cache-retained-ahead-bytes", hi - s.cursor);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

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
        view.update(1, 1, "https://example.invalid/video.m3u8", None, None, &mut out);
        assert_eq!(out["cache-kind"], "adaptive");
        view.view = View::Ram(None);
        out.clear();
        view.update(2, 1, "https://example.invalid/video.mp4", None, None, &mut out);
        assert_eq!(out["cache-kind"], "direct");
        out.clear();
        view.update(2, 2, "/test/video.mp4", None, None, &mut out);
        assert!(out.is_empty());
    }
}
