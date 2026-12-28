//! A selected unresolved source has its own bounded notice producer.
//! It must never wait in the original adapter's archive/preview work queue.
use super::{adapter_notices, bookmarks, transport, ArchiveEntries, TempLease};
use crate::playback::ResolutionRequest;
use serde_json::Value;
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
        Arc, Mutex,
    },
};

const ARCHIVE_BYTES: u64 = 16 * 1024 * 1024 * 1024;

pub(crate) struct ResolutionWorker {
    pub(crate) request: ResolutionRequest,
    pub(crate) notices: Receiver<String>,
    cancel: Arc<AtomicBool>,
    // The actor takes the actual admitted stream only after validating the
    // request generation. Dropping a stale worker closes its one-shot GET.
    stream: Arc<Mutex<Option<transport::Progressive>>>,
    lease: Arc<TempLease>,
}

impl ResolutionWorker {
    pub(crate) fn start(request: ResolutionRequest, lease: Arc<TempLease>) -> Result<Self, String> {
        let (tx, notices) = mpsc::sync_channel(adapter_notices::BATCH);
        let cancel = Arc::new(AtomicBool::new(false));
        let stream = Arc::new(Mutex::new(None));
        let active = stream.clone();
        let stopped = cancel.clone();
        let directory = lease.clone();
        let origin = request.source.clone();
        let epoch = request.epoch;
        std::thread::Builder::new().name("myvid-resolve-selected".into()).spawn(move || {
            let send = |notice: Value| adapter_notices::send(&tx, &stopped, notice.to_string());
            let direct = |path: &str, direct: bool| {
                send(serde_json::json!({"url":path,"name":&*origin,"origin":&*origin,"direct":direct}))
            };
            let entries = std::cell::RefCell::new(ArchiveEntries {
                origin: origin.to_string(),
                root_key: bookmarks::source_key(&origin),
                ..Default::default()
            });
            let result = (|| -> Result<(), String> {
                if stopped.load(Ordering::Acquire) {
                    return Err("Selected source was cancelled".into());
                }
                let remote = origin.starts_with("http://") || origin.starts_with("https://");
                if remote {
                    if transport::remote_hint(&origin) == transport::RemoteKind::Adaptive {
                        return direct(&origin, true);
                    }
                    match transport::sniff_remote(origin.to_string(), &stopped, ARCHIVE_BYTES)? {
                        transport::SniffedRemote::Media(stream) => {
                            let path = stream.url.clone();
                            let adaptive = stream.admitted_hls();
                            {
                                let mut slot = active.lock().unwrap();
                                if stopped.load(Ordering::Acquire) {
                                    return Err("Selected source was cancelled".into());
                                }
                                *slot = Some(stream);
                            }
                            direct(&path, adaptive)
                        }
                        transport::SniffedRemote::Archive(archive) => {
                            // Preserve the production first-playable ZIP
                            // preview, including its CRC fence and bounded
                            // demand. Other members (especially RAR) publish
                            // only after verified extraction.
                            archive.extract_with_preview(&directory.0, &stopped, directory.clone(),
                                |name, path| entries.borrow_mut().publish(name, path, &tx, &stopped),
                                |event| {
                                    use transport::ZipPreviewEvent::*;
                                    match event {
                                        Started { name, stream } => {
                                            let path = stream.url.clone();
                                            {
                                                let mut slot = active.lock().unwrap();
                                                if stopped.load(Ordering::Acquire) || slot.is_some() {
                                                    return Err("Selected preview was cancelled or duplicated".into());
                                                }
                                                // Keep the exact endpoint alive before announcing the row;
                                                // opening FFmpeg can synchronously consume its prefix.
                                                *slot = Some(stream);
                                            }
                                            entries.borrow_mut().publish_identity(name, Path::new(&path),
                                                &tx, &stopped, Some(epoch))
                                        }
                                        Verified { url, .. } =>
                                            send(serde_json::json!({"zip-verified":url,"epoch":epoch})),
                                        Revoked { url } =>
                                            send(serde_json::json!({"zip-revoked":url,"epoch":epoch})),
                                    }
                                })?;
                            if entries.borrow().media_ordinal == 0 {
                                return Err("Archive contains no playable media".into());
                            }
                            Ok(())
                        }
                    }
                } else if transport::local_archive(Path::new(&*origin)) {
                    transport::extract_local_streaming(Path::new(&*origin), &directory.0, 0,
                        &stopped, ARCHIVE_BYTES, |name, path| {
                            entries.borrow_mut().publish(name, path, &tx, &stopped)
                        })?;
                    if entries.borrow().media_ordinal == 0 {
                        return Err("Archive contains no playable media".into());
                    }
                    Ok(())
                } else {
                    direct(&origin, false)
                }
            })();
            if !stopped.load(Ordering::Acquire) {
                // A partial failure still has a terminal notice after all
                // already verified members. The actor owns their lifetime.
                let error = result.err();
                let _ = send(serde_json::json!({"resolution-complete":true,"error":error}));
            }
        }).map_err(|error| error.to_string())?;
        Ok(Self { request, notices, cancel, stream, lease })
    }

    pub(crate) fn take_stream_for(&self, path: &str) -> Option<transport::Progressive> {
        let mut slot = self.stream.lock().unwrap();
        // A later ZIP preview may already be in this slot while the actor
        // receives an earlier verified local member. Never transfer the
        // wrong endpoint with that earlier row.
        if slot.as_ref().is_some_and(|stream| stream.url == path) { slot.take() }
        else { None }
    }

    pub(crate) fn lease(&self) -> Arc<TempLease> {
        self.lease.clone()
    }

    pub(crate) fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl Drop for ResolutionWorker {
    fn drop(&mut self) {
        // The cancellation-aware bounded sender cannot strand a worker
        // when its receiver or selection is retired. Untransferred streams
        // are dropped when the final worker/actor slot owner exits.
        self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playback::Playback;
    use std::time::Duration;

    #[test]
    fn selected_local_source_has_own_notice_channel_and_lease() {
        let mut player = Playback::new(Default::default(), Default::default(), Default::default(),
            Default::default(), Default::default(), Default::default(), Default::default());
        // Nothing is opened by simply adding a placeholder.
        player.add_deferred("/nonexistent-synthetic-selected-file.mkv", false);
        let request = player.current_resolution().unwrap().clone();
        let directory = std::env::temp_dir().join(format!("myvid-resolver-test-{}", std::process::id()));
        let lease = Arc::new(TempLease(directory));
        let worker = ResolutionWorker::start(request.clone(), lease.clone()).unwrap();
        assert_eq!(worker.request, request);
        let notice: Value = serde_json::from_str(&worker.notices.recv_timeout(Duration::from_secs(3)).unwrap()).unwrap();
        assert_eq!(notice["url"], "/nonexistent-synthetic-selected-file.mkv");
        assert_eq!(notice["direct"], false);
        assert!(worker.take_stream_for("/nonexistent-synthetic-selected-file.mkv").is_none());
        assert!(Arc::ptr_eq(&worker.lease(), &lease));
        let done: Value = serde_json::from_str(&worker.notices.recv_timeout(Duration::from_secs(3)).unwrap()).unwrap();
        assert_eq!(done["resolution-complete"], true);
        assert!(done["error"].is_null());
        player.stop();
        worker.cancel();
        assert!(player.current_resolution().is_none());
    }
}
