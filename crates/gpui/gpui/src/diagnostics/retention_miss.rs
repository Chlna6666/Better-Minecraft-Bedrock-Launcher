//! Frame-local retention rejection counts for benchmark diagnosis.
use std::{cell::Cell, fmt};

#[derive(Clone, Copy, Debug)]
#[repr(usize)]
pub(crate) enum Miss {
    RowAdmission,
    RowMissing,
    RowMouseGeometry,
    RowContentRevision,
    RowLayoutClaims,
    RowContext,
    RowRevision,
    RowNotification,
    RowState,
    RowTranslation,
    RowCoverage,
    RowPrepaint,
    RowPaint,
    RowHover,
    ViewIneligible,
    ViewMissing,
    ViewNoRebuild,
    ViewContext,
    ViewRecords,
    ViewLayoutClaims,
    ViewNoKey,
    ViewSplicePrepaint,
    ViewPrepaintRebuild,
}

const REASONS: &[Miss] = &[
    Miss::RowAdmission,
    Miss::RowMissing,
    Miss::RowMouseGeometry,
    Miss::RowContentRevision,
    Miss::RowLayoutClaims,
    Miss::RowContext,
    Miss::RowRevision,
    Miss::RowNotification,
    Miss::RowState,
    Miss::RowTranslation,
    Miss::RowCoverage,
    Miss::RowPrepaint,
    Miss::RowPaint,
    Miss::RowHover,
    Miss::ViewIneligible,
    Miss::ViewMissing,
    Miss::ViewNoRebuild,
    Miss::ViewContext,
    Miss::ViewRecords,
    Miss::ViewLayoutClaims,
    Miss::ViewNoKey,
    Miss::ViewSplicePrepaint,
    Miss::ViewPrepaintRebuild,
];
const COUNT: usize = REASONS.len();
type Counts = [u32; COUNT];

thread_local! {
    static CURRENT: Cell<Option<Counts>> = const { Cell::new(None) };
}

pub(crate) struct FrameScope(Option<Counts>);

impl FrameScope {
    pub(crate) fn begin() -> Self {
        Self::with_enabled(log::log_enabled!(target: "gpui::frame_tail", log::Level::Trace))
    }

    fn with_enabled(enabled: bool) -> Self {
        Self(CURRENT.with(|current| current.replace(enabled.then_some([0; COUNT]))))
    }
}

impl Drop for FrameScope {
    fn drop(&mut self) {
        CURRENT.with(|current| current.set(self.0.take()));
    }
}

pub(crate) fn record(reason: Miss) {
    CURRENT.with(|current| {
        if let Some(mut counts) = current.get() {
            let count = &mut counts[reason as usize];
            *count = count.saturating_add(1);
            current.set(Some(counts));
        }
    });
}

pub(crate) struct Snapshot(Counts);

impl fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut map = f.debug_map();
        for &reason in REASONS {
            let count = self.0[reason as usize];
            if count != 0 { map.entry(&reason, &count); }
        }
        map.finish()
    }
}

pub(crate) fn snapshot() -> Snapshot {
    Snapshot(CURRENT.with(|current| current.get()).unwrap_or([0; COUNT]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_counts_restore_nested_and_disabled_scopes() {
        let outer = FrameScope::with_enabled(true);
        record(Miss::RowMissing);
        record(Miss::RowMissing);
        {
            let _inner = FrameScope::with_enabled(true);
            record(Miss::ViewContext);
            assert_eq!(snapshot().0[Miss::RowMissing as usize], 0);
            assert_eq!(snapshot().0[Miss::ViewContext as usize], 1);
        }
        assert_eq!(snapshot().0[Miss::RowMissing as usize], 2);
        assert_eq!(snapshot().0[Miss::ViewContext as usize], 0);
        {
            let _disabled = FrameScope::with_enabled(false);
            record(Miss::RowMissing);
            assert_eq!(snapshot().0[Miss::RowMissing as usize], 0);
        }
        assert_eq!(snapshot().0[Miss::RowMissing as usize], 2);
        drop(outer);
        assert!(CURRENT.with(|current| current.get().is_none()));
    }
}
