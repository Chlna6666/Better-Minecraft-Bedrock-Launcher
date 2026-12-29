//! Optional native path-selection semantics on the existing WIT InputNode.
//! The metadata is data, not a host-call or a filesystem authorization.
use serde::{Deserialize, Serialize};

const PREFIX: &str = "bmcbl:path-picker:v1:";
const MAX_ENCODED: usize = 8192;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PathPickerMode {
    Folder,
    OpenFile,
    SaveFile,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathFilter {
    pub name: String,
    pub extensions: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathDialog {
    pub mode: PathPickerMode,
    pub label: String,
    pub filters: Vec<PathFilter>,
    pub suggested_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathPicker {
    pub choices: Vec<PathDialog>,
    pub disabled: bool,
    pub error: Option<String>,
}

impl PathPicker {
    fn new(mode: PathPickerMode, label: impl Into<String>) -> Self {
        Self {
            choices: vec![PathDialog { mode, label: label.into(), filters: Vec::new(), suggested_name: String::new() }],
            disabled: false,
            error: None,
        }
    }
    pub fn folder(label: impl Into<String>) -> Self { Self::new(PathPickerMode::Folder, label) }
    pub fn open_file(label: impl Into<String>, filter_name: &str, extensions: &[&str]) -> Self {
        Self::new(PathPickerMode::OpenFile, label).with_filter(filter_name, extensions)
    }
    pub fn save_file(label: impl Into<String>, filter_name: &str, extensions: &[&str], suggested_name: impl Into<String>) -> Self {
        let mut picker = Self::new(PathPickerMode::SaveFile, label).with_filter(filter_name, extensions);
        picker.choices[0].suggested_name = suggested_name.into();
        picker
    }
    pub fn with_filter(mut self, name: &str, extensions: &[&str]) -> Self {
        if !extensions.is_empty() {
            self.choices[0].filters.push(PathFilter {
                name: name.into(),
                extensions: extensions.iter().map(|value| value.to_string()).collect(),
            });
        }
        self
    }
    /// Adds another explicit choice for the same path field (e.g. folder or archive).
    pub fn with_alternative(mut self, alternative: Self) -> Self {
        self.choices.extend(alternative.choices);
        self
    }
    pub fn disabled(mut self, disabled: bool) -> Self { self.disabled = disabled; self }
    pub fn error(mut self, message: impl Into<String>) -> Self { self.error = Some(message.into()); self }

    fn valid(&self) -> bool {
        fn text(s: &str, max: usize) -> bool {
            !s.trim().is_empty() && s.len() <= max && !s.chars().any(char::is_control)
        }
        (1..=3).contains(&self.choices.len())
            && self.error.as_ref().is_none_or(|e| text(e, 1024))
            && self.choices.iter().all(|d| {
                text(&d.label, 160)
                    && d.filters.len() <= 8
                    && d.filters.iter().all(|f| {
                        text(&f.name, 160) && (1..=16).contains(&f.extensions.len())
                            && f.extensions.iter().all(|e| (1..=16).contains(&e.len()) && e.bytes().all(|b| b.is_ascii_alphanumeric()))
                    })
                    && match d.mode {
                        PathPickerMode::Folder => d.filters.is_empty() && d.suggested_name.is_empty(),
                        PathPickerMode::OpenFile => d.suggested_name.is_empty(),
                        PathPickerMode::SaveFile => d.suggested_name.is_empty() || (
                            text(&d.suggested_name, 240) && !matches!(d.suggested_name.as_str(), "." | "..")
                                && !d.suggested_name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
                                && !d.suggested_name.ends_with(['.', ' '])
                        ),
                    }
            })
    }

    #[doc(hidden)]
    pub fn encode(&self) -> Option<String> {
        if !self.valid() { return None; }
        let data = postcard::to_allocvec(self).ok()?;
        let mut result = String::from(PREFIX);
        const HEX: &[u8; 16] = b"0123456789abcdef";
        for b in data { result.push(char::from(HEX[(b >> 4) as usize])); result.push(char::from(HEX[(b & 15) as usize])); }
        (result.len() <= MAX_ENCODED).then_some(result)
    }

    #[doc(hidden)]
    pub fn decode(value: Option<&str>) -> Option<Self> {
        let value = value?;
        if value.len() > MAX_ENCODED { return None; }
        let value = value.strip_prefix(PREFIX)?;
        if value.len() % 2 != 0 { return None; }
        let data: Vec<u8> = value.as_bytes().chunks_exact(2).map(|pair| {
            fn digit(b: u8) -> Option<u8> { match b { b'0'..=b'9' => Some(b-b'0'), b'a'..=b'f' => Some(b-b'a'+10), _ => None } }
            Some(digit(pair[0])? << 4 | digit(pair[1])?)
        }).collect::<Option<_>>()?;
        let (picker, rest): (Self, _) = postcard::take_from_bytes(&data).ok()?;
        (rest.is_empty() && picker.valid()).then_some(picker)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn round_trip_and_ordinary_input_fallback() {
        let spec = PathPicker::folder("文件夹…").with_alternative(PathPicker::save_file("ZIP…", "ZIP", &["zip"], "world.zip")).error("请选择新的位置").disabled(true);
        assert_eq!(PathPicker::decode(spec.encode().as_deref()), Some(spec));
        assert!(PathPicker::decode(Some("ordinary-input")).is_none());
        assert!(PathPicker::decode(Some("bmcbl:path-picker:v2:00")).is_none());
        assert!(PathPicker::decode(Some("bmcbl:path-picker:v1:ff")).is_none());
    }
    #[test]
    fn rejects_path_and_glob_metadata() {
        assert!(PathPicker::save_file("Save…", "Archive", &["zip"], "../world.zip").encode().is_none());
        assert!(PathPicker::open_file("Open…", "All", &["*.*"]).encode().is_none());
        assert!(PathPicker::folder("").encode().is_none());
    }
}
