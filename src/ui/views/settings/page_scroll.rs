use gpui::prelude::*;
use gpui::{AnyElement, Div, Pixels, ScrollHandle, Stateful, div, h_stack, px, v_stack};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Scope {
    Overview,
    Detail,
    Nested,
}

struct ScrollSlot {
    id: usize,
    handle: ScrollHandle,
}

impl ScrollSlot {
    fn new(id: usize) -> Self {
        Self {
            id,
            handle: ScrollHandle::new(),
        }
    }
}

/// Each level owns its scroll handle. Returning to a parent restores its actual
/// offset; opening a new destination creates a new scroll identity at the top.
pub(super) struct PageScroll {
    overview: ScrollSlot,
    detail: ScrollSlot,
    nested: ScrollSlot,
    next_id: usize,
}

impl Default for PageScroll {
    fn default() -> Self {
        Self {
            overview: ScrollSlot::new(0),
            detail: ScrollSlot::new(1),
            nested: ScrollSlot::new(2),
            next_id: 3,
        }
    }
}

impl PageScroll {
    fn slot(&self, scope: Scope) -> &ScrollSlot {
        match scope {
            Scope::Overview => &self.overview,
            Scope::Detail => &self.detail,
            Scope::Nested => &self.nested,
        }
    }

    pub(super) fn id(&self, scope: Scope) -> usize {
        self.slot(scope).id
    }

    pub(super) fn reset(&mut self, scope: Scope) {
        let slot = ScrollSlot::new(self.next_id);
        self.next_id = self.next_id.wrapping_add(1);
        match scope {
            Scope::Overview => self.overview = slot,
            Scope::Detail => self.detail = slot,
            Scope::Nested => self.nested = slot,
        }
    }

    pub(super) fn render(&self, scope: Scope, panel: AnyElement, width: Pixels) -> Stateful<Div> {
        let slot = self.slot(scope);
        v_stack()
            .id(("settings-content", slot.id))
            .flex_1()
            .min_h(px(0.))
            .min_w(px(0.))
            .overflow_y_scroll()
            .scrollbar_width(px(0.))
            .track_scroll(&slot.handle)
            .child(
                h_stack()
                    .w_full()
                    .flex_none()
                    .justify_center()
                    .child(div().w_full().min_w(px(0.)).max_w(width).child(panel)),
            )
    }

    #[cfg(test)]
    pub(super) fn handle(&self, scope: Scope) -> &ScrollHandle {
        &self.slot(scope).handle
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Point, point};

    #[test]
    fn detail_entries_do_not_replace_the_parent_scroll_identity() {
        let mut scroll = PageScroll::default();
        let overview = scroll.id(Scope::Overview);
        scroll
            .handle(Scope::Overview)
            .set_offset(point(px(0.), px(-80.)));
        let first_detail = scroll.id(Scope::Detail);
        scroll.reset(Scope::Detail);
        assert_ne!(scroll.id(Scope::Detail), first_detail);
        assert_eq!(scroll.handle(Scope::Detail).offset(), Point::default());
        assert_eq!(scroll.id(Scope::Overview), overview);
        assert_eq!(scroll.handle(Scope::Overview).offset().y, px(-80.));

        let detail = scroll.id(Scope::Detail);
        scroll
            .handle(Scope::Detail)
            .set_offset(point(px(0.), px(-120.)));
        scroll.reset(Scope::Nested);
        assert_eq!(scroll.handle(Scope::Nested).offset(), Point::default());
        assert_eq!(scroll.id(Scope::Detail), detail);
        assert_eq!(scroll.handle(Scope::Detail).offset().y, px(-120.));

        scroll.reset(Scope::Detail);
        assert_eq!(scroll.handle(Scope::Detail).offset(), Point::default());
        assert_eq!(scroll.handle(Scope::Overview).offset().y, px(-80.));

        // A fresh toolbar entry is different from Back: it resets the overview.
        let detail_entry = scroll.id(Scope::Detail);
        scroll.reset(Scope::Overview);
        assert_ne!(scroll.id(Scope::Overview), overview);
        assert_eq!(scroll.handle(Scope::Overview).offset(), Point::default());
        assert_eq!(scroll.id(Scope::Detail), detail_entry);
    }
}
