//! Offline release-channel lookup for parsed Android manifest metadata.
use std::{collections::HashMap, sync::OnceLock};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Channel {
    Release,
    Preview,
    Unknown,
}

type Index = HashMap<u64, Vec<(&'static str, Channel)>>;
static INDEX: OnceLock<Index> = OnceLock::new();

fn index() -> &'static Index {
    INDEX.get_or_init(|| {
        let mut index: Index = HashMap::new();
        for line in include_str!("edition_index.tsv")
            .lines()
            .filter(|line| !line.starts_with('#'))
        {
            let mut fields = line.split_ascii_whitespace();
            let (Some(code), Some(name), Some(flag)) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            if let Ok(code) = code.parse() {
                let channel = match flag {
                    "0" => Channel::Release,
                    "1" => Channel::Preview,
                    _ => continue,
                };
                index.entry(code).or_default().push((name, channel));
            }
        }
        index
    })
}

pub fn channel(version_name: &str, version_code: u64) -> Channel {
    let version = version_name.trim();
    if let Some(entries) = index().get(&version_code) {
        for (known, channel) in entries {
            if version
                .split('.')
                .map(str::parse::<u32>)
                .eq(known.split('.').map(str::parse::<u32>))
            {
                return *channel;
            }
        }
    }
    if version
        .split(|c: char| !c.is_ascii_alphabetic())
        .any(|part| {
            part.eq_ignore_ascii_case("beta")
                || part.eq_ignore_ascii_case("preview")
                || part.eq_ignore_ascii_case("alpha")
        })
    {
        Channel::Preview
    } else {
        Channel::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_release_preview_and_old_manifest_pairs() {
        assert_eq!(channel("1.26.66.1", 972606601), Channel::Release);
        assert_eq!(channel("1.26.70.26", 972607026), Channel::Preview);
        assert_eq!(channel("1.14.60.5", 943146005), Channel::Release);
        assert_eq!(channel("1.16.10.02", 943161002), Channel::Release);
        assert_eq!(channel("1.26.70.26", 982607026), Channel::Preview);
    }

    #[test]
    fn does_not_guess_for_missing_or_mismatched_numeric_metadata() {
        assert_eq!(channel("1.26.66.1", 972607026), Channel::Unknown);
        assert_eq!(channel("0.14.2", 5), Channel::Unknown);
        assert_eq!(channel("1.50.2.0", 56), Channel::Unknown);
        assert_eq!(channel("1.27.0-beta.2", 56), Channel::Preview);
    }
}
