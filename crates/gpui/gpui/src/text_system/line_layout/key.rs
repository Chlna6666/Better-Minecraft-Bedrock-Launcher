use crate::{FontId, Pixels, SharedString};
use smallvec::SmallVec;
use std::{
    borrow::Borrow,
    hash::{Hash, Hasher},
    sync::Arc,
};

/// A run of text with a single font.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct FontRun {
    /// Number of UTF-8 bytes shaped by this font.
    pub len: usize,
    /// Font selected for these bytes.
    pub font_id: FontId,
}

// Reuse this hash across the wrapped lookup, unwrapped lookup and insertions.
// Cache hits always verify the full UTF-8 string, including on hash collisions.
pub(super) fn text_hash(text: &str) -> u64 {
    let mut state = collections::FxHasher::default();
    text.hash(&mut state);
    state.finish()
}

pub(super) trait AsCacheKeyRef {
    fn as_cache_key_ref(&self) -> CacheKeyRef<'_>;
}

#[derive(Clone, Debug, Eq)]
pub(super) struct CacheKey {
    pub(super) text: SharedString,
    pub(super) text_hash: u64,
    pub(super) font_size: Pixels,
    pub(super) runs: SmallVec<[FontRun; 1]>,
    pub(super) wrap_width: Option<Pixels>,
    pub(super) max_lines: Option<usize>,
    pub(super) force_width: Option<Pixels>,
}

#[derive(Copy, Clone)]
pub(super) struct CacheKeyRef<'a> {
    pub(super) text: &'a str,
    pub(super) text_hash: u64,
    pub(super) font_size: Pixels,
    pub(super) runs: &'a [FontRun],
    pub(super) wrap_width: Option<Pixels>,
    pub(super) max_lines: Option<usize>,
    pub(super) force_width: Option<Pixels>,
}

// Decoration boundaries and empty runs do not change the glyph geometry.
// Consume each contiguous font run in-place without materializing a second
// sequence. The first non-empty run of the next font remains unconsumed.
fn canonical_runs(mut runs: &[FontRun]) -> impl Iterator<Item = FontRun> + '_ {
    std::iter::from_fn(move || {
        let mut current = loop {
            let (run, rest) = runs.split_first()?;
            runs = rest;
            if run.len != 0 {
                break *run;
            }
        };
        while let Some((next, rest)) = runs.split_first() {
            if next.len != 0 && current.font_id != next.font_id {
                break;
            }
            runs = rest;
            current.len = current.len.saturating_add(next.len);
        }
        Some(current)
    })
}

impl PartialEq for CacheKeyRef<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.font_size == other.font_size
            && self.wrap_width == other.wrap_width
            && self.max_lines == other.max_lines
            && self.force_width == other.force_width
            && (std::ptr::eq(self.text, other.text) || self.text == other.text)
            && (self.runs == other.runs
                || canonical_runs(self.runs).eq(canonical_runs(other.runs)))
    }
}

impl Eq for CacheKeyRef<'_> {}

impl Hash for CacheKeyRef<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.text_hash.hash(state);
        self.font_size.hash(state);
        self.wrap_width.hash(state);
        self.max_lines.hash(state);
        self.force_width.hash(state);
        match self.runs {
            [] => {}
            [run] => {
                if run.len != 0 {
                    run.hash(state);
                }
            }
            _ => {
                for run in canonical_runs(self.runs) {
                    run.hash(state);
                }
            }
        }
    }
}

impl PartialEq for dyn AsCacheKeyRef + '_ {
    fn eq(&self, other: &dyn AsCacheKeyRef) -> bool {
        self.as_cache_key_ref() == other.as_cache_key_ref()
    }
}

impl Eq for dyn AsCacheKeyRef + '_ {}

impl Hash for dyn AsCacheKeyRef + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_cache_key_ref().hash(state)
    }
}

impl AsCacheKeyRef for CacheKey {
    fn as_cache_key_ref(&self) -> CacheKeyRef<'_> {
        CacheKeyRef {
            text: &self.text,
            text_hash: self.text_hash,
            font_size: self.font_size,
            runs: self.runs.as_slice(),
            wrap_width: self.wrap_width,
            max_lines: self.max_lines,
            force_width: self.force_width,
        }
    }
}

impl PartialEq for CacheKey {
    fn eq(&self, other: &Self) -> bool {
        self.as_cache_key_ref().eq(&other.as_cache_key_ref())
    }
}

impl Hash for CacheKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_cache_key_ref().hash(state);
    }
}

impl<'a> Borrow<dyn AsCacheKeyRef + 'a> for Arc<CacheKey> {
    fn borrow(&self) -> &(dyn AsCacheKeyRef + 'a) {
        self.as_ref() as &dyn AsCacheKeyRef
    }
}

impl AsCacheKeyRef for CacheKeyRef<'_> {
    fn as_cache_key_ref(&self) -> CacheKeyRef<'_> {
        *self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::px;
    use std::collections::hash_map::DefaultHasher;

    fn hash_key(key: CacheKeyRef<'_>) -> u64 {
        let mut hasher = DefaultHasher::new();
        key.hash(&mut hasher);
        hasher.finish()
    }

    #[test]
    fn decoration_boundaries_do_not_change_layout_cache_identity() {
        let split = [
            FontRun {
                len: 2,
                font_id: FontId(7),
            },
            FontRun {
                len: 3,
                font_id: FontId(7),
            },
        ];
        let merged = [FontRun {
            len: 5,
            font_id: FontId(7),
        }];
        let split_key = CacheKeyRef {
            text: "hello",
            text_hash: text_hash("hello"),
            font_size: px(14.0),
            runs: &split,
            wrap_width: None,
            max_lines: None,
            force_width: None,
        };
        let merged_key = CacheKeyRef {
            runs: &merged,
            ..split_key
        };

        assert!(split_key == merged_key);
        assert_eq!(hash_key(split_key), hash_key(merged_key));
    }

    #[test]
    fn real_font_boundaries_remain_part_of_layout_cache_identity() {
        let first = [
            FontRun {
                len: 2,
                font_id: FontId(7),
            },
            FontRun {
                len: 3,
                font_id: FontId(8),
            },
        ];
        let second = [FontRun {
            len: 5,
            font_id: FontId(7),
        }];
        let first_key = CacheKeyRef {
            text: "hello",
            text_hash: text_hash("hello"),
            font_size: px(14.0),
            runs: &first,
            wrap_width: None,
            max_lines: None,
            force_width: None,
        };
        let second_key = CacheKeyRef {
            runs: &second,
            ..first_key
        };

        assert!(first_key != second_key);
    }

    #[test]
    fn zero_length_runs_do_not_fragment_layout_cache_identity() {
        let split = [
            FontRun {
                len: 2,
                font_id: FontId(7),
            },
            FontRun {
                len: 0,
                font_id: FontId(8),
            },
            FontRun {
                len: 3,
                font_id: FontId(7),
            },
        ];
        let merged = [FontRun {
            len: 5,
            font_id: FontId(7),
        }];
        let split_key = CacheKeyRef {
            text: "hello",
            text_hash: text_hash("hello"),
            font_size: px(14.0),
            runs: &split,
            wrap_width: Some(px(100.0)),
            max_lines: None,
            force_width: None,
        };
        let merged_key = CacheKeyRef {
            runs: &merged,
            ..split_key
        };

        assert!(split_key == merged_key);
        assert_eq!(hash_key(split_key), hash_key(merged_key));
    }

    #[test]
    fn mixed_direction_text_and_geometry_keys_do_not_alias() {
        let text = "العربية עברית Minecraft 中文 🧪";
        let split = [
            FontRun { len: 2, font_id: FontId(17) },
            FontRun { len: text.len() - 2, font_id: FontId(17) },
        ];
        let merged = [FontRun { len: text.len(), font_id: FontId(17) }];
        let different_font = [FontRun { len: text.len(), font_id: FontId(18) }];
        let key = CacheKeyRef {
            text,
            text_hash: text_hash(text),
            font_size: px(14.0),
            runs: &split,
            wrap_width: Some(px(180.0)),
            max_lines: Some(3),
            force_width: None,
        };
        let same = CacheKeyRef { runs: &merged, ..key };
        assert!(key == same);
        assert_eq!(hash_key(key), hash_key(same));
        for different in [
            CacheKeyRef { runs: &different_font, ..key },
            CacheKeyRef { font_size: px(15.0), ..key },
            CacheKeyRef { wrap_width: Some(px(181.0)), ..key },
            CacheKeyRef { max_lines: Some(4), ..key },
            CacheKeyRef { force_width: Some(px(80.0)), ..key },
            CacheKeyRef { text: "עברית العربية Minecraft 中文 🧪", ..key },
        ] {
            assert!(key != different);
        }
    }

    #[test]
    fn canonical_iterator_and_fast_cache_key_match_reference() {
        use itertools::Itertools as _;

        fn reference(runs: &[FontRun]) -> impl Iterator<Item = FontRun> + '_ {
            runs.iter().copied().filter(|run| run.len != 0).coalesce(|mut a, b| {
                if a.font_id != b.font_id {
                    return Err((a, b));
                }
                a.len = a.len.saturating_add(b.len);
                Ok(a)
            })
        }
        fn reference_hash(key: CacheKeyRef<'_>) -> u64 {
            let mut state = DefaultHasher::new();
            key.text_hash.hash(&mut state);
            key.font_size.hash(&mut state);
            key.wrap_width.hash(&mut state);
            key.max_lines.hash(&mut state);
            key.force_width.hash(&mut state);
            for run in reference(key.runs) {
                run.hash(&mut state);
            }
            state.finish()
        }

        let mut random = 0x8f132422u32;
        for i in 0..4096 {
            let mut a = Vec::new();
            for j in 0..(i % 12) {
                random = random.wrapping_mul(1664525).wrapping_add(1013904223);
                a.push(FontRun {
                    len: match j % 5 {
                        0 => 0,
                        1 => usize::MAX,
                        _ => (random >> 24) as usize,
                    },
                    font_id: FontId((random >> 16) as usize % 4),
                });
            }
            let mut b = a.clone();
            if i % 2 == 0 {
                b.push(FontRun { len: 0, font_id: FontId(100) });
            } else {
                b.reverse();
            }
            assert!(canonical_runs(&a).eq(reference(&a)));
            assert!(canonical_runs(&b).eq(reference(&b)));
            let first = CacheKeyRef {
                text: "你好 🧪",
                text_hash: text_hash("你好 🧪"),
                font_size: px(14.),
                runs: &a,
                wrap_width: Some(px(320.)),
                max_lines: Some(2),
                force_width: None,
            };
            let second = CacheKeyRef { runs: &b, ..first };
            assert_eq!(first == second, reference(&a).eq(reference(&b)));
            assert_eq!(hash_key(first), reference_hash(first));
            assert_eq!(hash_key(second), reference_hash(second));
            // Equality must still compare actual text even when the hash collides.
            assert!(first != CacheKeyRef { text: "other", ..first });
        }
    }

}
