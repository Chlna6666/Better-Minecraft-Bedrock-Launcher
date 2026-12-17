use std::path::{Path, PathBuf};

/// Returns the custom icon stored beside a managed version, when present.
pub fn custom_version_icon_path(version_directory: &Path) -> Option<PathBuf> {
    let icon_path = version_directory.join("icon.png");
    icon_path.is_file().then_some(icon_path)
}

/// Copies a selected version icon into a game directory as `icon.png`.
///
/// # Errors
///
/// Returns an I/O error when the source cannot be read or the target directory
/// cannot be created or written.
pub async fn copy_version_icon(
    source_icon: &Path,
    game_directory: &Path,
) -> std::io::Result<PathBuf> {
    tokio::fs::create_dir_all(game_directory).await?;
    let destination = game_directory.join("icon.png");
    tokio::fs::copy(source_icon, &destination).await?;
    Ok(destination)
}

/// Decode a user-provided PNG, JPEG or WebP to bounded RGBA PNG bytes.
pub(crate) fn prepare_custom_icon(path: &Path) -> anyhow::Result<Vec<u8>> {
    use image::{ImageFormat, ImageReader, Limits};
    use std::io::{BufReader, Cursor};
    let file = std::fs::File::open(path)?;
    let meta = file.metadata()?;
    anyhow::ensure!(meta.is_file() && meta.len() <= 16 * 1024 * 1024, "icon must be a regular image up to 16 MiB");
    let mut reader = ImageReader::new(BufReader::new(file)).with_guessed_format()?;
    anyhow::ensure!(matches!(reader.format(), Some(ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP)), "expected PNG, JPEG or WebP");
    let mut limits = Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(80 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode()?;
    let image = if image.width() > 384 || image.height() > 384 {
        image.resize(384, 384, image::imageops::FilterType::Lanczos3)
    } else {
        image
    };
    let mut out = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image.into_rgba8()).write_to(&mut out, ImageFormat::Png)?;
    Ok(out.into_inner())
}

/// Persist an icon in the same location used by the instance scanner.
pub(crate) fn write_custom_icon(directory: &Path, bytes: Option<&[u8]>) -> std::io::Result<PathBuf> {
    use std::io::{ErrorKind, Write};
    let path = directory.join("icon.png");
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if !meta.file_type().is_file() => {
            return Err(std::io::Error::new(ErrorKind::InvalidData, "invalid instance icon path"));
        }
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    if let Some(bytes) = bytes {
        let mut temp = tempfile::NamedTempFile::new_in(directory)?;
        temp.write_all(bytes)?;
        temp.as_file().sync_all()?;
        temp.persist(&path).map_err(|error| error.error)?;
    } else {
        match std::fs::remove_file(&path) {
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::{copy_version_icon, custom_version_icon_path};
    use std::fs;
    use std::path::PathBuf;
    use uuid::Uuid;

    #[::core::prelude::v1::test]
    fn normalizes_supported_icon_formats_and_preserves_aspect() -> anyhow::Result<()> {
        let input = tempfile::tempdir()?;
        let image = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(120, 80, image::Rgb([64, 84, 200])));
        for (extension, format) in [
            ("png", image::ImageFormat::Png),
            ("jpg", image::ImageFormat::Jpeg),
            ("webp", image::ImageFormat::WebP),
        ] {
            let src = input.path().join(format!("picture.{extension}"));
            image.save_with_format(&src, format)?;
            let bytes = super::prepare_custom_icon(&src)?;
            let decoded = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)?;
            assert_eq!((decoded.width(), decoded.height()), (120, 80));
        }
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn restore_icon_never_touches_another_instance() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let other = tempfile::tempdir()?;
        super::write_custom_icon(other.path(), Some(b"other"))?;
        let path = super::write_custom_icon(directory.path(), Some(b"first"))?;
        assert_eq!(fs::read(&path)?, b"first");
        super::write_custom_icon(directory.path(), Some(b"second"))?;
        assert_eq!(fs::read(&path)?, b"second");
        super::write_custom_icon(directory.path(), None)?;
        assert!(!path.exists());
        assert_eq!(fs::read(other.path().join("icon.png"))?, b"other");
        fs::create_dir(&path)?;
        assert!(super::write_custom_icon(directory.path(), None).is_err());
        assert!(path.is_dir());
        Ok(())
    }

    fn temporary_directory(test_name: &str) -> PathBuf {
        let directory =
            std::env::temp_dir().join(format!("bmcbl-version-icon-{test_name}-{}", Uuid::new_v4()));
        fs::create_dir_all(&directory).expect("temporary directory should be created");
        directory
    }

    #[test]
    fn custom_version_icon_path_returns_existing_icon_png() {
        let directory = temporary_directory("existing");
        let expected = directory.join("icon.png");
        fs::write(&expected, [0x89, b'P', b'N', b'G']).expect("test icon should be written");

        assert_eq!(custom_version_icon_path(&directory), Some(expected.clone()));

        fs::remove_dir_all(directory).expect("temporary directory should be removed");
    }

    #[test]
    fn custom_version_icon_path_returns_none_when_icon_is_missing() {
        let directory = temporary_directory("missing");

        assert_eq!(custom_version_icon_path(&directory), None);

        fs::remove_dir_all(directory).expect("temporary directory should be removed");
    }

    #[tokio::test]
    async fn copy_version_icon_writes_icon_png_to_game_directory() {
        let source_directory = temporary_directory("source");
        let game_directory = temporary_directory("game");
        let source = source_directory.join("selected.png");
        let expected = game_directory.join("icon.png");
        fs::write(&source, [0x89, b'P', b'N', b'G']).expect("source icon should be written");

        copy_version_icon(&source, &game_directory)
            .await
            .expect("PNG should be copied");

        assert_eq!(
            fs::read(expected).expect("destination should exist"),
            [0x89, b'P', b'N', b'G']
        );

        fs::remove_dir_all(source_directory).expect("source directory should be removed");
        fs::remove_dir_all(game_directory).expect("game directory should be removed");
    }
}
