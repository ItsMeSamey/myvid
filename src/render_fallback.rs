//! The decoder-row owner and CUDA-copy fallback flag share one atomic
//! receipt. A late GL/driver failure cannot disable direct upload for a
//! newly opened row even when it races the actor's reset.
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Default)]
pub(crate) struct RenderFallback(AtomicU64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Receipt(u64);

impl Receipt {
    pub(crate) fn native_allowed(self) -> bool {
        self.0 & 1 == 0
    }
}

// A shape-specific import failure is meaningful for this decoder row,
// not every queued source that happens to use the same raster. Keep the
// flag bit out of the comparison: CUDA-copy policy may change within a row.
pub(crate) struct RowRejection<T> {
    row: Receipt,
    key: T,
}

impl<T: PartialEq> RowRejection<T> {
    pub(crate) fn new(row: Receipt, key: T) -> Self {
        Self { row, key }
    }
    pub(crate) fn matches(&self, row: Receipt, key: &T) -> bool {
        (self.row.0 & !1) == (row.0 & !1) && self.key == *key
    }
}

impl RenderFallback {
    pub(crate) fn receipt(&self) -> Receipt {
        Receipt(self.0.load(Ordering::Acquire))
    }

    // The actor has already invalidated the previous presentation before
    // opening this row. Seeks within a row do not reset its driver policy.
    pub(crate) fn reset_row(&self) {
        self.0.try_update(Ordering::AcqRel, Ordering::Acquire, |old| {
            Some((old & !1).checked_add(2).expect("render fallback row generation exhausted"))
        }).expect("render fallback reset");
    }

    pub(crate) fn fail_native(&self, receipt: Receipt) -> bool {
        receipt.native_allowed() && self.0.compare_exchange(
            receipt.0, receipt.0 | 1, Ordering::AcqRel, Ordering::Acquire,
        ).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc,Barrier};

    #[test]
    fn same_row_failure_disables_native_until_new_row() {
        let gate=RenderFallback::default();
        let receipt=gate.receipt();
        assert!(receipt.native_allowed());
        assert!(gate.fail_native(receipt));
        assert!(!gate.receipt().native_allowed());
        assert!(!gate.fail_native(receipt));
        gate.reset_row();
        assert!(gate.receipt().native_allowed());
        assert!(!gate.fail_native(receipt));
        assert!(gate.receipt().native_allowed());
    }

    #[test]
    fn row_reset_between_old_receipt_and_error_cannot_poison_new_row() {
        let gate=Arc::new(RenderFallback::default());
        let barrier=Arc::new(Barrier::new(2));
        let worker={
            let (gate,barrier)=(gate.clone(),barrier.clone());
            std::thread::spawn(move||{
                let old=gate.receipt();
                barrier.wait(); // exact old upload receipt acquired
                barrier.wait(); // actor stopped old row and reset for new
                assert!(!gate.fail_native(old));
            })
        };
        barrier.wait();
        gate.reset_row();
        let new=gate.receipt();
        barrier.wait();
        worker.join().unwrap();
        assert_eq!(gate.receipt(),new);
        assert!(gate.fail_native(new));
        assert!(!gate.receipt().native_allowed());
    }

    #[test]
    fn import_rejection_stays_in_same_row_and_shape_even_after_cuda_flag_changes() {
        let gate=RenderFallback::default();
        let row=gate.receipt();
        let shape=(1920,1080,false);
        let failure=RowRejection::new(row,shape);
        assert!(failure.matches(gate.receipt(),&shape));
        assert!(!failure.matches(gate.receipt(),&(1920,1080,true)));
        assert!(gate.fail_native(row));
        // A release/recreate of texture storage has not opened another row.
        assert!(failure.matches(gate.receipt(),&shape));
        gate.reset_row();
        assert!(!failure.matches(gate.receipt(),&shape));
    }

    #[test]
    fn late_import_rejection_at_same_raster_cannot_poison_new_row() {
        let gate=RenderFallback::default();
        let old=gate.receipt();
        gate.reset_row();
        let new=gate.receipt();
        let shape=(1920,1080,true);
        // The failed import retired late, after the actor loaded the new
        // source. Its rejection remains bound to the captured old receipt.
        let old_failure=RowRejection::new(old,shape);
        assert!(!old_failure.matches(new,&shape));
        let new_failure=RowRejection::new(new,shape);
        assert!(new_failure.matches(gate.receipt(),&shape));
    }

    #[test]
    fn previous_failure_before_reset_never_carries_into_new_row() {
        let gate=RenderFallback::default();
        let old=gate.receipt();
        assert!(gate.fail_native(old));
        gate.reset_row();
        gate.reset_row(); // a failed or superseded open also advances owner
        let new=gate.receipt();
        assert!(new.native_allowed());
        assert_ne!(old,new);
        assert!(!gate.fail_native(old));
        assert_eq!(gate.receipt(),new);
    }
}
