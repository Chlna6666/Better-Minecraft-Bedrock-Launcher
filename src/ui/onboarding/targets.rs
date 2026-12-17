use std::{
    cell::Cell,
    hash::{Hash, Hasher},
};

use gpui::{
    App, BorrowAppContext, Bounds, BoundsObserver, Global, Pixels, Styled as _, bounds_observer,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Target {
    AccountAdd,
    GameInstall,
    GameCatalog,
    LibraryInstances,
    ModCatalog,
    ToolboxDiagnostics,
    AppearancePalette,
    InstallDirectoryAdd,
}

#[derive(Clone, Copy, PartialEq)]
struct Measurement {
    bounds: Bounds<Pixels>,
    catalog_epoch: Option<u64>,
}

#[derive(Default)]
struct Slot {
    published: Option<Measurement>,
    pending: Cell<Option<Measurement>>,
}

#[derive(Default)]
pub(crate) struct ActiveTarget {
    target: Option<Target>,
    primary: Slot,
    fallback: Slot,
    revision: u64,
}

impl Global for ActiveTarget {}

impl ActiveTarget {
    pub(crate) fn set(&mut self, target: Option<Target>) {
        self.target = target;
        self.primary = Slot::default();
        self.fallback = Slot::default();
        self.revision = self.revision.wrapping_add(1);
    }

    pub(crate) fn target(&self) -> Option<Target> {
        self.target
    }

    fn accepts(&self, observed: Target) -> bool {
        self.target == Some(observed)
            || (self.target == Some(Target::GameInstall) && observed == Target::GameCatalog)
    }

    pub(crate) fn bounds(&self, cx: &App) -> Option<(Target, Bounds<Pixels>)> {
        let target = self.target?;
        if let Some(measurement) = self.primary.published
            && (target != Target::GameInstall
                || online_epoch(cx).is_some_and(|key| Some(key) == measurement.catalog_epoch))
        {
            return Some((target, measurement.bounds));
        }
        self.fallback
            .published
            .map(|sample| (Target::GameCatalog, sample.bounds))
    }
}

// A virtual row can vanish without another bounds callback. Do not use a
// previously observed Install button after filters, pagination, or scrolling
// move the list away from the first actionable position.
fn online_epoch(cx: &App) -> Option<u64> {
    let game = cx.try_global::<crate::ui::views::download::state::DownloadPageState>()?;
    if game.loading || game.versions.is_empty() || game.game_rows_scroll.offset().y < gpui::px(-8.)
    {
        return None;
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    game.versions_request_id.hash(&mut h);
    game.search_query.as_ref().hash(&mut h);
    (game.channel_filter as u8).hash(&mut h);
    (game.loader_filter as u8).hash(&mut h);
    game.sort_by_date.hash(&mut h);
    game.page_index.hash(&mut h);
    game.page_size.hash(&mut h);
    Some(h.finish())
}

/// The observed control provides the real window-space rectangle. It neither
/// paints nor creates an interactive hitbox.
pub(crate) fn observe(target: Target) -> BoundsObserver {
    bounds_observer(move |bounds, window, cx| {
        let Some(active) = cx.try_global::<ActiveTarget>() else {
            return;
        };
        if !active.accepts(target)
            || bounds.size.width <= gpui::px(0.)
            || bounds.size.height <= gpui::px(0.)
        {
            return;
        }
        let epoch = if target == Target::GameInstall {
            let Some(epoch) = online_epoch(cx) else {
                return;
            };
            Some(epoch)
        } else {
            None
        };
        let sample = Measurement {
            bounds,
            catalog_epoch: epoch,
        };
        let fallback = target == Target::GameCatalog;
        let slot = if fallback {
            &active.fallback
        } else {
            &active.primary
        };
        if slot.published == Some(sample) && slot.pending.get().is_none() {
            return;
        }
        let revision = active.revision;
        if slot.pending.replace(Some(sample)).is_some() {
            return;
        }
        window.on_next_frame(move |_, cx| {
            let Some(active) = cx.try_global::<ActiveTarget>() else {
                return;
            };
            if active.revision != revision || !active.accepts(target) {
                return;
            }
            let slot = if fallback {
                &active.fallback
            } else {
                &active.primary
            };
            let measured = slot.pending.take();
            if measured.is_some() && measured != slot.published {
                cx.update_global(|state: &mut ActiveTarget, _| {
                    let slot = if fallback {
                        &mut state.fallback
                    } else {
                        &mut state.primary
                    };
                    slot.published = measured;
                });
            }
        });
    })
    .absolute()
    .inset_0()
}
