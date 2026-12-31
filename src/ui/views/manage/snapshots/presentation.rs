//! Separate what has been observed on disk from what the current retained
//! view actually displays. A new observation can be cached without a UI event.

use super::super::state::ManageAssetKind;
use super::{ManageAssetEntry, ManageScreenshotEntry, Snapshot};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui::views::manage) enum Presentation {
    Unchanged,
    Images,
    Layout,
}

macro_rules! fields_match {
    ($a:expr, $b:expr, $($field:ident),+ $(,)?) => { true $(&& $a.$field == $b.$field)+ }
}

fn asset_layout_equal(a: &ManageAssetEntry, b: &ManageAssetEntry) -> bool {
    // No temporary copy of the full row or array. These are all the stable
    // layout/filter/sort and action identity inputs, not file observation data.
    fields_match!(
        a,
        b,
        key,
        folder_name,
        display_name,
        detail,
        description,
        file_path,
        open_path,
        modified_iso,
        modified_label,
        size_bytes,
        size_label,
        source,
        edition,
        gdk_user,
        enabled,
        mod_type,
        inject_delay_ms,
        resource_pack_count,
        behavior_pack_count,
        skin_count,
        kind
    )
}

fn image_stamp(asset: &ManageAssetEntry) -> Option<&super::revision::FileStamp> {
    let path = Path::new(asset.primary_image_path()?.as_ref());
    asset
        .asset_revision
        .as_ref()?
        .images()
        .find(|(candidate, _)| *candidate == path)
        .map(|(_, stamp)| stamp)
}

fn asset_images_equal(a: &ManageAssetEntry, b: &ManageAssetEntry) -> bool {
    if a.primary_image_path() != b.primary_image_path() || a.icon_path != b.icon_path {
        return false;
    }
    let primary_equal = match (a.icon_digest, b.icon_digest) {
        (Some(left), Some(right)) => left == right,
        _ if a.primary_image_path().is_none() => true,
        _ if a.kind == ManageAssetKind::Map => {
            a.world_revision.and_then(|rev| rev.icon_revision())
                == b.world_revision.and_then(|rev| rev.icon_revision())
        }
        _ => image_stamp(a) == image_stamp(b),
    };
    if !primary_equal {
        return false;
    }
    if !matches!(a.kind, ManageAssetKind::SkinPack | ManageAssetKind::Cape) {
        return true;
    }
    // Asset previews also consume geometry, animation and auxiliary image
    // dependencies. Their changes do not alter the card's structural layout.
    if !fields_match!(
        a,
        b,
        skin_previews,
        cape_previews,
        first_skin_full_texture_path,
        first_skin_model_label
    ) {
        return false;
    }
    let primary = a.primary_image_path().map(|path| Path::new(path.as_ref()));
    fn auxiliary<'a>(
        asset: &'a ManageAssetEntry,
        primary: Option<&'a Path>,
    ) -> impl Iterator<Item = (&'a Path, &'a super::revision::FileStamp)> {
        asset
            .asset_revision
            .iter()
            .flat_map(|revision| revision.files())
            .filter(move |(path, _)| {
                if Some(*path) == primary {
                    return false;
                }
                let extension = path.extension().and_then(|ext| ext.to_str()).unwrap_or("");
                matches!(
                    extension.to_ascii_lowercase().as_str(),
                    "png" | "jpg" | "jpeg" | "brarchive"
                ) || (extension.eq_ignore_ascii_case("json")
                    && (path.file_name().is_some_and(|name| name == "geometry.json")
                        || path
                            .components()
                            .any(|part| part.as_os_str() == "animations")))
            })
    }
    auxiliary(a, primary).eq(auxiliary(b, primary))
}

pub(in crate::ui::views::manage) fn assets(
    before: &[ManageAssetEntry],
    after: &[ManageAssetEntry],
) -> Presentation {
    if before.len() != after.len() {
        return Presentation::Layout;
    }
    let mut change = Presentation::Unchanged;
    for (a, b) in before.iter().zip(after) {
        if !asset_layout_equal(a, b) {
            return Presentation::Layout;
        }
        if !asset_images_equal(a, b) {
            change = Presentation::Images;
        }
    }
    change
}

pub(in crate::ui::views::manage) fn screenshots(
    before: &[ManageScreenshotEntry],
    after: &[ManageScreenshotEntry],
) -> Presentation {
    if before.len() != after.len() {
        return Presentation::Layout;
    }
    let mut change = Presentation::Unchanged;
    for (a, b) in before.iter().zip(after) {
        if !fields_match!(
            a,
            b,
            key,
            image_path,
            folder_path,
            file_name,
            capture_time_iso,
            capture_time_label,
            modified_iso,
            modified_label,
            size_bytes,
            size_label,
            gdk_user
        ) {
            return Presentation::Layout;
        }
        let left = a
            .asset_revision
            .iter()
            .flat_map(|revision| revision.images());
        let right = b
            .asset_revision
            .iter()
            .flat_map(|revision| revision.images());
        if !left.eq(right) {
            change = Presentation::Images;
        }
    }
    change
}

impl Snapshot {
    pub(super) fn presentation_changed(&self, next: &Self) -> bool {
        match (self, next) {
            (Self::Assets(a), Self::Assets(b)) | (Self::Mods(a, _), Self::Mods(b, _)) => {
                !std::sync::Arc::ptr_eq(a, b) && assets(a, b) != Presentation::Unchanged
            }
            (Self::Screenshots(a), Self::Screenshots(b)) => {
                !std::sync::Arc::ptr_eq(a, b) && screenshots(a, b) != Presentation::Unchanged
            }
            (Self::Servers(a, _), Self::Servers(b, _)) => a != b,
            _ => true,
        }
    }

    pub(super) fn observation_equal(&self, next: &Self) -> bool {
        match (self, next) {
            (Self::Assets(a), Self::Assets(b)) => a == b,
            (Self::Mods(a, ar), Self::Mods(b, br)) => a == b && ar == br,
            (Self::Screenshots(a), Self::Screenshots(b)) => a == b,
            (Self::Servers(a, ar), Self::Servers(b, br)) => a == b && ar == br,
            _ => false,
        }
    }
}
