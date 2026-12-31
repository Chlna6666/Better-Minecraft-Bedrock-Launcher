//! Dependency-driven effects in retained GPUI views.
//!
//! Render-owned state can use gpui_hooks::UseEffectHook. Retained views that
//! run application-side subscriptions, IO or tasks outside render use this
//! same dependency/cleanup contract without coupling work to frame cadence.

pub(crate) struct DependencyEffect<K, R> {
    current: Option<(K, R)>,
}

impl<K, R> Default for DependencyEffect<K, R> {
    fn default() -> Self {
        Self { current: None }
    }
}

impl<K: Eq, R> DependencyEffect<K, R> {
    pub(crate) fn update(&mut self, dependency: K, install: impl FnOnce(&K) -> R) {
        if self.key() == Some(&dependency) {
            return;
        }
        // Clean the previous scope before installing its replacement.
        self.clear();
        let resource = install(&dependency);
        self.current = Some((dependency, resource));
    }

    pub(crate) fn key(&self) -> Option<&K> {
        self.current.as_ref().map(|(key, _)| key)
    }

    pub(crate) fn resource(&self) -> Option<&R> {
        self.current.as_ref().map(|(_, resource)| resource)
    }

    pub(crate) fn clear(&mut self) {
        self.current = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    struct Cleanup(Rc<Cell<usize>>);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    #[test]
    fn dependency_effect_reuses_scope_and_cleans_up_at_switch_and_drop() {
        let cleanup = Rc::new(Cell::new(0));
        let mut effect = DependencyEffect::default();
        effect.update("account-a", |_| Cleanup(cleanup.clone()));
        effect.update("account-a", |_| {
            panic!("unchanged dependency installed twice")
        });
        assert_eq!(cleanup.get(), 0);
        effect.update("account-b", |_| {
            assert_eq!(cleanup.get(), 1);
            Cleanup(cleanup.clone())
        });
        assert_eq!(effect.key(), Some(&"account-b"));
        effect.clear();
        assert_eq!(cleanup.get(), 2);
        assert!(effect.resource().is_none());
        effect.update("account-a", |_| Cleanup(cleanup.clone()));
        drop(effect);
        assert_eq!(cleanup.get(), 3);
    }
}
