use crate::core::curseforge::thumbnails;
use gpui::*;

/// List, grid and install-summary logos use the same URI/cache identities.
/// The caller owns geometry and supplies the existing visual placeholder.
#[derive(IntoElement)]
pub(crate) struct Thumbnail<F: FnOnce() -> AnyElement + 'static> {
    pub(crate) cache: Entity<BoundedImageCache>,
    pub(crate) url: SharedString,
    pub(crate) edge: Pixels,
    pub(crate) placeholder: F,
}

fn retry_official(error: &ImageCacheError) -> bool {
    matches!(
        error,
        ImageCacheError::Image(_)
            | ImageCacheError::BadStatus {
                status: http_client::StatusCode::NOT_FOUND | http_client::StatusCode::GONE,
                ..
            }
    )
}

impl<F: FnOnce() -> AnyElement + 'static> RenderOnce for Thumbnail<F> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let physical_edge = f32::from(self.edge) * window.scale_factor();
        let small = thumbnails::smaller_url(&self.url, physical_edge);
        let official = AssetLocation::Uri(self.url.to_string().into());
        let image = self.cache.update(cx, |cache, cx| {
            if let Some(small) = small {
                match cache.load(&AssetLocation::Uri(small.into()), window, cx) {
                    // In-flight low-resolution requests never trigger the larger request.
                    Some(Err(error)) if retry_official(&error) => cache.load(&official, window, cx),
                    result => result,
                }
            } else {
                cache.load(&official, window, cx)
            }
        });
        match image {
            Some(Ok(ready)) => img(ready)
                .size_full()
                .object_fit(ObjectFit::Cover)
                .into_any_element(),
            _ => (self.placeholder)(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[::core::prelude::v1::test]
    fn fallback_only_for_missing_or_invalid_variant_not_transport_errors() {
        let status = |status| ImageCacheError::BadStatus {
            uri: "https://media.forgecdn.net/example.png".into(),
            status,
            body: String::new(),
        };
        assert!(retry_official(&status(http_client::StatusCode::NOT_FOUND)));
        assert!(retry_official(&status(http_client::StatusCode::GONE)));
        assert!(!retry_official(&status(
            http_client::StatusCode::TOO_MANY_REQUESTS
        )));
        assert!(!retry_official(&status(
            http_client::StatusCode::INTERNAL_SERVER_ERROR
        )));
        assert!(!retry_official(&ImageCacheError::Cancelled));
        assert!(!retry_official(&ImageCacheError::from(anyhow::anyhow!(
            "timeout"
        ))));
    }
}
