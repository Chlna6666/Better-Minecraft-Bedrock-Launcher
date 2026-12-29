use gpui::*;

/// Discovery rows already reserved their image slot during the skeleton phase.
/// Resolve the existing decoded-image cache while building that slot, rather
/// than starting a second, delayed loading indicator in the image element.
#[derive(IntoElement)]
pub(in crate::ui::views::download) struct Thumbnail<F: FnOnce() -> AnyElement + 'static> {
    pub(in crate::ui::views::download) cache: Entity<BoundedImageCache>,
    pub(in crate::ui::views::download) source: AssetLocation,
    pub(in crate::ui::views::download) edge: Pixels,
    pub(in crate::ui::views::download) radius: Pixels,
    pub(in crate::ui::views::download) fit: ObjectFit,
    pub(in crate::ui::views::download) placeholder: F,
}

impl<F: FnOnce() -> AnyElement + 'static> RenderOnce for Thumbnail<F> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let image = self
            .cache
            .update(cx, |cache, cx| cache.load(&self.source, window, cx));
        let content = match image {
            Some(Ok(ready)) => img(ready)
                .size_full()
                .object_fit(self.fit)
                .into_any_element(),
            None | Some(Err(_)) => (self.placeholder)(),
        };
        div()
            .size(self.edge)
            .flex_none()
            .rounded(self.radius)
            .overflow_hidden()
            .child(content)
    }
}
