//! Compact listener storage shared by elements and dispatch nodes.
use std::{ops::Deref, rc::Rc};

/// Optional interaction payload kept outside the element's arena record.
/// Adapted from longbridge/gpui-fast at fd15f82 (Apache-2.0, Zed Industries and Longbridge).
pub(crate) type Rare<T> = Option<Box<T>>;

/// One-pointer listener storage for committed dispatch nodes.
///
/// Adapt Fast's lazy listener representation to transactional frame replay:
/// a candidate frame and its committed source share the immutable payload
/// instead of moving listeners out of the source or cloning every callback.
/// Mutation uses copy-on-write; event dispatch takes an owned snapshot before
/// invoking callbacks that can reenter the window.
pub(crate) struct SharedListeners<T>(Option<Rc<Vec<T>>>);

impl<T> Default for SharedListeners<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<T> Clone for SharedListeners<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T: Clone> SharedListeners<T> {
    pub(crate) fn push(&mut self, listener: T) {
        Rc::make_mut(self.0.get_or_insert_with(Default::default)).push(listener);
    }
}

impl<T> Deref for SharedListeners<T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        self.0.as_deref().map_or(&[], Vec::as_slice)
    }
}

impl<'a, T> IntoIterator for &'a SharedListeners<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem;

    #[test]
    fn empty_dispatch_storage_is_one_pointer() {
        assert_eq!(mem::size_of::<SharedListeners<usize>>(), mem::size_of::<usize>());
        assert!(SharedListeners::<usize>::default().is_empty());
    }

    #[test]
    fn replay_shares_listener_storage_without_mutating_committed_frame() {
        let mut committed = SharedListeners::default();
        committed.push(1);
        let mut candidate = committed.clone();
        assert_eq!(candidate.as_ptr(), committed.as_ptr());
        candidate.push(2);
        assert_ne!(candidate.as_ptr(), committed.as_ptr());
        assert_eq!(&*committed, &[1]);
        assert_eq!(&*candidate, &[1, 2]);
    }
}
