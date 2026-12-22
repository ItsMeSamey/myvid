use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{SyncSender, TrySendError},
    },
    time::Duration,
};

pub(crate) const BATCH: usize = 16;

/// Run only on an adapter worker. A backed-up UI throttles that worker, but
/// superseding the adapter also stops it if the old receiver still exists.
pub(crate) fn send(
    tx: &SyncSender<String>,
    cancelled: &AtomicBool,
    mut message: String,
) -> Result<(), String> {
    while !cancelled.load(Ordering::Acquire) {
        match tx.try_send(message) {
            Ok(()) => return Ok(()),
            Err(TrySendError::Full(backlog)) => {
                message = backlog;
                std::thread::park_timeout(Duration::from_millis(5));
            }
            Err(TrySendError::Disconnected(_)) => break,
        }
    }
    Err("Archive was superseded".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn saturated_adapter_cancels_even_while_receiver_is_alive() {
        let (tx, rx) = mpsc::sync_channel(BATCH);
        let cancelled = AtomicBool::new(false);
        for i in 0..BATCH {
            send(&tx, &cancelled, i.to_string()).unwrap();
        }
        std::thread::scope(|scope| {
            let (entered_tx, entered_rx) = mpsc::channel();
            let (result_tx, result_rx) = mpsc::channel();
            let cancelled = &cancelled;
            scope.spawn(move || {
                entered_tx.send(()).unwrap();
                result_tx
                    .send(send(&tx, cancelled, "stale".into()))
                    .unwrap();
            });
            entered_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            assert!(result_rx.recv_timeout(Duration::from_millis(30)).is_err());
            cancelled.store(true, Ordering::Release);
            assert!(result_rx
                .recv_timeout(Duration::from_secs(1))
                .unwrap()
                .is_err());
        });
        assert_eq!(rx.try_iter().count(), BATCH);
    }

    #[test]
    fn dropped_receiver_releases_adapter() {
        let (tx, rx) = mpsc::sync_channel(BATCH);
        let cancelled = AtomicBool::new(false);
        drop(rx);
        assert!(send(&tx, &cancelled, "stale".into()).is_err());
    }
}
