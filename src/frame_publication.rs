//! Publish under the queue mutex; notify after unlocking, while the retired
//! value still belongs to the caller. No extra queue, allocation or timer.
use std::sync::MutexGuard;

pub(crate) fn publish_then_wake<T, R>(
    mut queue: MutexGuard<'_, T>,
    publish: impl FnOnce(&mut T) -> R,
    wake: impl FnOnce(),
) -> R {
    let retired = publish(&mut queue);
    drop(queue);
    wake();
    retired
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::VecDeque,
        io::{ErrorKind, Read, Write},
        os::unix::net::UnixStream,
        sync::{atomic::{AtomicUsize, Ordering}, Mutex},
    };

    struct Frame<'a> { id: u8, retired: &'a AtomicUsize }
    impl Drop for Frame<'_> {
        fn drop(&mut self) { self.retired.fetch_add(1, Ordering::Relaxed); }
    }

    #[test]
    fn published_frame_is_visible_before_wake_and_retirement() {
        let retired = AtomicUsize::new(0);
        let frame = |id| Frame { id, retired: &retired };
        let queue = Mutex::new(VecDeque::from([frame(1), frame(2)]));
        let (mut reader, mut writer) = UnixStream::pair().unwrap();
        reader.set_nonblocking(true).unwrap();
        writer.set_nonblocking(true).unwrap();
        let mut probe = [0];
        assert_eq!(reader.read(&mut probe).unwrap_err().kind(), ErrorKind::WouldBlock);
        let evicted = publish_then_wake(queue.lock().unwrap(), |q| {
            let old = q.pop_front().unwrap();
            q.push_back(frame(3));
            assert_eq!(retired.load(Ordering::Relaxed), 0);
            // No notification while the production helper owns the guard.
            assert_eq!(reader.read(&mut probe).unwrap_err().kind(), ErrorKind::WouldBlock);
            old
        }, || {
            let q = queue.try_lock().expect("wake preceded queue unlock");
            assert_eq!(q.len(), 2);
            assert_eq!(q[0].id, 2);
            assert_eq!(q[1].id, 3);
            assert_eq!(retired.load(Ordering::Relaxed), 0);
            drop(q);
            writer.write_all(&[1]).unwrap();
        });
        assert_eq!(reader.read(&mut probe).unwrap(), 1);
        assert_eq!(probe, [1]);
        assert_eq!(evicted.id, 1);
        assert_eq!(retired.load(Ordering::Relaxed), 0);
        drop(evicted);
        assert_eq!(retired.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn hidden_queue_update_is_silent_without_publication() {
        let queue = Mutex::new(Some(1u8));
        let (mut reader, _writer) = UnixStream::pair().unwrap();
        reader.set_nonblocking(true).unwrap();
        // Hidden parking is intentionally not a visible publication.
        *queue.lock().unwrap() = Some(2);
        let mut byte = [0];
        assert_eq!(reader.read(&mut byte).unwrap_err().kind(), ErrorKind::WouldBlock);
        assert_eq!(*queue.lock().unwrap(), Some(2));
    }
}
