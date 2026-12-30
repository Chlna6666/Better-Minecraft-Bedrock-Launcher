use super::*;

fn remove_window_reader(
    index: &mut FxHashMap<EntityId, FxHashMap<WindowId, WindowInvalidator>>,
    entity: EntityId,
    window: WindowId,
) {
    if let Some(readers) = index.get_mut(&entity) {
        readers.remove(&window);
        if readers.is_empty() {
            index.remove(&entity);
        }
    }
}

impl App {
    /// Arrange a callback to be invoked when the given entity calls `notify` on its respective context.
    pub fn observe<W>(
        &mut self,
        entity: &Entity<W>,
        mut on_notify: impl FnMut(Entity<W>, &mut App) + 'static,
    ) -> Subscription
    where
        W: 'static,
    {
        self.observe_internal(entity, move |e, cx| {
            on_notify(e, cx);
            true
        })
    }

    /// A partial row publication adds only the entities observed by its
    /// entering rows. Never reconcile the rest of the window from a
    /// speculative partial read log.
    pub(crate) fn register_boundary_entities(
        &mut self, window_handle: AnyWindowHandle, invalidator: WindowInvalidator,
        entities: &[EntityId],
    ) {
        let tracked = self.tracked_entities.entry(window_handle.id).or_default();
        for &entity in entities {
            if tracked.insert(entity) {
                self.window_invalidators_by_entity.entry(entity).or_default()
                    .insert(window_handle.id, invalidator.clone());
            }
        }
    }

    /// All remaining window owners have already been checked by the
    /// invalidator. Do not touch registrations belonging to other windows.
    pub(crate) fn unregister_boundary_entities(
        &mut self, window_handle: AnyWindowHandle, entities: &[EntityId],
    ) {
        if let Some(tracked) = self.tracked_entities.get_mut(&window_handle.id) {
            for entity in entities {
                if tracked.remove(entity) {
                    remove_window_reader(&mut self.window_invalidators_by_entity, *entity, window_handle.id);
                }
            }
        }
    }

    pub(crate) fn record_entities_accessed(
        &mut self,
        window_handle: AnyWindowHandle,
        invalidator: WindowInvalidator,
        entities: &FxHashSet<EntityId>,
    ) {
        let mut tracked_entities =
            std::mem::take(self.tracked_entities.entry(window_handle.id).or_default());
        // Stable frames keep the same entity dependencies. Reconcile only
        // added/removed edges instead of tearing down every reverse index
        // entry and cloning its WindowInvalidator again.
        tracked_entities.retain(|entity| {
            if entities.contains(entity) {
                return true;
            }
            remove_window_reader(&mut self.window_invalidators_by_entity, *entity, window_handle.id);
            false
        });
        for entity in entities.iter().copied() {
            if tracked_entities.insert(entity) {
                self.window_invalidators_by_entity
                    .entry(entity)
                    .or_default()
                    .insert(window_handle.id, invalidator.clone());
            }
        }
        self.tracked_entities
            .insert(window_handle.id, tracked_entities);
    }

    pub(crate) fn new_observer(&mut self, key: EntityId, value: Handler) -> Subscription {
        let (subscription, activate) = self.observers.insert_pending(key, value);
        self.defer(move |_| activate());
        subscription
    }

    // Each reverse edge owns an Rc to this window's invalidator. Removing the
    // window handle alone does not release its committed render dependencies.
    pub(super) fn release_window_readers(&mut self, window: WindowId) {
        if let Some(entities) = self.tracked_entities.remove(&window) {
            for entity in entities {
                remove_window_reader(&mut self.window_invalidators_by_entity, entity, window);
            }
        }
    }

    pub(crate) fn observe_internal<W>(
        &mut self,
        entity: &Entity<W>,
        mut on_notify: impl FnMut(Entity<W>, &mut App) -> bool + 'static,
    ) -> Subscription
    where
        W: 'static,
    {
        let entity_id = entity.entity_id();
        let handle = entity.downgrade();
        self.new_observer(
            entity_id,
            Box::new(move |cx| {
                if let Some(entity) = handle.upgrade() {
                    on_notify(entity, cx)
                } else {
                    false
                }
            }),
        )
    }

    /// Arrange for the given callback to be invoked whenever the given entity emits an event of a given type.
    /// The callback is provided a handle to the emitting entity and a reference to the emitted event.
    pub fn subscribe<T, Event>(
        &mut self,
        entity: &Entity<T>,
        mut on_event: impl FnMut(Entity<T>, &Event, &mut App) + 'static,
    ) -> Subscription
    where
        T: 'static + EventEmitter<Event>,
        Event: 'static,
    {
        self.subscribe_internal(entity, move |entity, event, cx| {
            on_event(entity, event, cx);
            true
        })
    }

    pub(crate) fn new_subscription(
        &mut self,
        key: EntityId,
        value: (TypeId, Listener),
    ) -> Subscription {
        let (subscription, activate) = self.event_listeners.insert_pending(key, value);
        self.defer(move |_| activate());
        subscription
    }

    pub(crate) fn subscribe_internal<T, Evt>(
        &mut self,
        entity: &Entity<T>,
        mut on_event: impl FnMut(Entity<T>, &Evt, &mut App) -> bool + 'static,
    ) -> Subscription
    where
        T: 'static + EventEmitter<Evt>,
        Evt: 'static,
    {
        let entity_id = entity.entity_id();
        let handle = entity.downgrade();
        self.new_subscription(
            entity_id,
            (
                TypeId::of::<Evt>(),
                Box::new(move |event, cx| {
                    let event: &Evt = event.downcast_ref().expect("invalid event type");
                    if let Some(entity) = handle.upgrade() {
                        on_event(entity, event, cx)
                    } else {
                        false
                    }
                }),
            ),
        )
    }

    pub(crate) fn new_entity_observer(
        &self,
        key: TypeId,
        value: NewEntityListener,
    ) -> Subscription {
        self.new_entity_observers.insert(key, value)
    }

    /// Arrange for the given function to be invoked whenever a view of the specified type is created.
    /// The function will be passed a mutable reference to the view along with an appropriate context.
    pub fn observe_new<T: 'static>(
        &self,
        on_new: impl 'static + Fn(&mut T, Option<&mut Window>, &mut Context<T>),
    ) -> Subscription {
        self.new_entity_observer(
            TypeId::of::<T>(),
            Box::new(
                move |any_entity: AnyEntity, window: &mut Option<&mut Window>, cx: &mut App| {
                    any_entity
                        .downcast::<T>()
                        .unwrap()
                        .update(cx, |entity_state, cx| {
                            on_new(entity_state, window.as_deref_mut(), cx)
                        })
                },
            ),
        )
    }

    /// Observe the release of a entity. The callback is invoked after the entity
    /// has no more strong references but before it has been dropped.
    pub fn observe_release<T>(
        &self,
        handle: &Entity<T>,
        on_release: impl FnOnce(&mut T, &mut App) + 'static,
    ) -> Subscription
    where
        T: 'static,
    {
        let (subscription, activate) = self.release_listeners.insert_pending(
            handle.entity_id(),
            Box::new(move |entity, cx| {
                let entity = entity.downcast_mut().expect("invalid entity type");
                on_release(entity, cx)
            }),
        );
        activate();
        subscription
    }

    /// Observe the release of a entity. The callback is invoked after the entity
    /// has no more strong references but before it has been dropped.
    pub fn observe_release_in<T>(
        &self,
        handle: &Entity<T>,
        window: &Window,
        on_release: impl FnOnce(&mut T, &mut Window, &mut App) + 'static,
    ) -> Subscription
    where
        T: 'static,
    {
        let window_handle = window.handle;
        self.observe_release(handle, move |entity, cx| {
            let _ = window_handle.update(cx, |_, window, cx| on_release(entity, window, cx));
        })
    }

    /// Tell GPUI that an entity has changed and observers of it should be notified.
    pub fn notify(&mut self, entity_id: EntityId) {
        let mut notify_observers = true;
        if let Some(window_invalidators) = self.window_invalidators_by_entity.get(&entity_id)
            && !window_invalidators.is_empty()
        {
            notify_observers = false;
            for invalidator in window_invalidators.values() {
                notify_observers |= invalidator.invalidate_dependency(entity_id);
            }
        }
        if notify_observers {
            self.push_effect(Effect::Notify { emitter: entity_id });
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{AppContext, TestAppContext};

    #[gpui::test]
    fn notify_invalidates_all_windows_and_dispatches_one_observer_effect(cx: &mut TestAppContext) {
        use crate::{WindowId, window::WindowInvalidator};
        use std::{cell::Cell, rc::Rc};

        let observed = Rc::new(Cell::new(0));
        let (entity, first, second, _subscription) = cx.update(|cx| {
            let entity = cx.new(|_| ());
            let first = WindowInvalidator::new();
            let second = WindowInvalidator::new();
            let reader_windows = cx.window_invalidators_by_entity.entry(entity.entity_id()).or_default();
            reader_windows.insert(WindowId::from(1), first.clone());
            reader_windows.insert(WindowId::from(2), second.clone());
            let observed = Rc::clone(&observed);
            let subscription = cx.observe(&entity, move |_, _| observed.set(observed.get() + 1));
            (entity, first, second, subscription)
        });
        cx.update(|cx| {
            cx.notify(entity.entity_id());
            cx.notify(entity.entity_id());
        });
        assert!(first.take_views().contains(&entity.entity_id()));
        assert!(second.take_views().contains(&entity.entity_id()));
        assert_eq!(observed.get(), 1);
    }

    #[gpui::test]
    fn read_log_deduplicates_each_owner_and_preserves_unscoped_reads(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let model = cx.new(|_| 1);
            let other = cx.new(|_| 2);
            let first = cx.new(|_| ());
            let second = cx.new(|_| ());
            cx.entities.begin_frame_dependencies();
            cx.entities.set_render_dependency_owner(Some(first.entity_id()));
            let _ = model.read(cx);
            let _ = model.read(cx);
            let _ = other.read(cx);
            cx.entities.set_render_dependency_owner(Some(second.entity_id()));
            let _ = model.read(cx);
            cx.entities.set_render_dependency_owner(None);
            let _ = other.read(cx);
            let dependencies = cx.entities.finish_frame_dependencies().0.into_sets();
            assert_eq!(dependencies[&Some(first.entity_id())].entities.len(), 2);
            assert_eq!(dependencies[&Some(second.entity_id())].entities.as_ref(), &[model.entity_id()]);
            assert_eq!(dependencies[&None].entities.as_ref(), &[other.entity_id()]);
        });
    }

    #[gpui::test]
    fn entity_reads_are_tracked_for_the_current_frame(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let first = cx.new(|_| 1);
            let second = cx.new(|_| 2);
            cx.entities.begin_frame_dependencies();

            let _ = first.read(cx);
            let _ = first.read(cx);
            let _ = second.read(cx);
            let reads = cx.entities.finish_frame_dependencies().0.into_sets();
            let frame_accesses = &reads[&None].entities;
            assert_eq!(frame_accesses.len(), 2);
            assert!(frame_accesses.contains(&first.entity_id()));
            assert!(frame_accesses.contains(&second.entity_id()));
        });
    }
}
