//! Bundled example artwork for the light and dark theme previews.
pub(crate) fn default_asset(dark: bool) -> &'static str {
    if dark {
        "images/game-cover-dark.webp"
    } else {
        "images/game-cover.webp"
    }
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum InstanceCover {
    Preset(u8),
    Local(std::path::PathBuf),
}

pub(crate) const PRESETS: [&str; 3] = [
    "images/game-cover.webp",
    "images/game-cover-dark.webp",
    "images/background.webp",
];

impl InstanceCover {
    pub(crate) fn validate(self) -> Result<Self, String> {
        match self {
            Self::Preset(index) if PRESETS.get(usize::from(index)).is_some() => Ok(self),
            Self::Preset(_) => Err("Unknown cover preset".into()),
            Self::Local(ref path) => {
                let path = path.canonicalize().map_err(|err| err.to_string())?;
                let file = std::fs::metadata(&path).map_err(|err| err.to_string())?;
                if !file.is_file() || file.len() > 32 * 1024 * 1024 {
                    return Err("The cover must be an image file no larger than 32 MiB".into());
                }
                let (width, height) = image::ImageReader::open(&path)
                    .and_then(|reader| reader.with_guessed_format())
                    .map_err(|err| err.to_string())?
                    .into_dimensions()
                    .map_err(|err| err.to_string())?;
                if width == 0 || height == 0 || u64::from(width) * u64::from(height) > 33_554_432 {
                    return Err("The cover image dimensions are too large".into());
                }
                Ok(Self::Local(path))
            }
        }
    }
}
