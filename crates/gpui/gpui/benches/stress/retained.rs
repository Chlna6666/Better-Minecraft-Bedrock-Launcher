//! Focused retained-vs-forced full scenes for the existing native stress lab.
use gpui::{
    App, Bounds, Context, Div, Element, ElementId, Entity, GlobalElementId, InspectorElementId,
    IntoElement, LayoutId, Pixels, Render, Window, div, prelude::*, px, rgb,
};
use serde::{Deserialize, Serialize};
use std::{cell::Cell, rc::Rc};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
pub(crate) struct Counts {
    pub changed: usize,
    pub rebuilt: usize,
    pub requested_layout: usize,
    pub prepainted: usize,
    pub painted: usize,
}

impl Counts {
    pub(crate) fn since(self, previous: Self) -> Self {
        Self {
            changed: self.changed.saturating_sub(previous.changed),
            rebuilt: self.rebuilt.saturating_sub(previous.rebuilt),
            requested_layout: self
                .requested_layout
                .saturating_sub(previous.requested_layout),
            prepainted: self.prepainted.saturating_sub(previous.prepainted),
            painted: self.painted.saturating_sub(previous.painted),
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Report {
    pub mounted: usize,
    pub callbacks: Counts,
}

pub(crate) type Counter = Rc<Cell<Counts>>;

pub(crate) fn record(counter: &Counter, f: impl FnOnce(&mut Counts)) {
    let mut current = counter.get();
    f(&mut current);
    counter.set(current);
}

struct Tile {
    label: &'static str,
    emphasize: bool,
    counter: Counter,
}

impl Render for Tile {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        record(&self.counter, |c| c.rebuilt += 1);
        CountedDiv {
            inner: div()
                .flex_none()
                .w(px(22.))
                .h(px(11.))
                .pl(px(2.))
                .overflow_hidden()
                .bg(rgb(if self.emphasize { 0x3557a1 } else { 0x233348 }))
                .rounded(px(if self.emphasize { 2. } else { 0. }))
                .child(self.label),
            counter: self.counter.clone(),
        }
    }
}

pub(crate) struct CountedDiv {
    pub(crate) inner: Div,
    pub(crate) counter: Counter,
}

impl IntoElement for CountedDiv {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for CountedDiv {
    type RequestLayoutState = <Div as Element>::RequestLayoutState;
    type PrepaintState = <Div as Element>::PrepaintState;

    fn retained_div(&mut self) -> Option<&mut Div> {
        self.inner.retained_div()
    }

    fn id(&self) -> Option<ElementId> {
        Element::id(&self.inner)
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        self.inner.source_location()
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        record(&self.counter, |c| c.requested_layout += 1);
        self.inner.request_layout(id, inspector, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        record(&self.counter, |c| c.prepainted += 1);
        self.inner
            .prepaint(id, inspector, bounds, state, window, cx)
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        record(&self.counter, |c| c.painted += 1);
        self.inner
            .paint(id, inspector, bounds, state, prepaint, window, cx);
    }
}

pub(crate) struct Grid {
    tiles: Vec<Entity<Tile>>,
    updated_tile: usize,
    counter: Counter,
}

impl Grid {
    pub(crate) fn new(load: usize, cx: &mut App) -> Self {
        let counter = Counter::default();
        let tiles = (0..1024 * load)
            .map(|_| {
                cx.new(|_| Tile {
                    label: "10",
                    emphasize: false,
                    counter: counter.clone(),
                })
            })
            .collect();
        Self {
            tiles,
            updated_tile: 0,
            counter,
        }
    }

    pub(crate) fn advance(&mut self, text: bool, cx: &mut App) {
        // Walk all 1024 identities in a deterministic order so both modes
        // change exactly one identical entity per update.
        let i = self.updated_tile.wrapping_mul(73) % self.tiles.len();
        self.updated_tile = self.updated_tile.wrapping_add(1);
        self.tiles[i].update(cx, |tile, cx| {
            if text {
                tile.label = if tile.label == "10" { "19" } else { "10" };
            } else {
                tile.emphasize = !tile.emphasize;
            }
            cx.notify();
        });
        record(&self.counter, |c| c.changed += 1);
    }

    pub(crate) fn render(&self) -> Div {
        // Every tile stays mounted. The explicit full-reference option
        // bypasses retention without changing geometry or mutation inputs.
        div()
            .flex()
            .flex_wrap()
            .w(px(704.))
            .max_w_full()
            .text_size(px(8.))
            .line_height(px(10.))
            .text_color(rgb(0xe4edf6))
            .whitespace_nowrap()
            .children(self.tiles.iter().cloned())
    }

    pub(crate) fn mounted(&self) -> usize {
        self.tiles.len()
    }
    pub(crate) fn counts(&self) -> Counts {
        self.counter.get()
    }
}
