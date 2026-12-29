use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const PAGE_LIMIT: usize = 8;
const ROW_LIMIT: usize = super::MAX_PAGE_SIZE;
const FRESH_FOR: Duration = Duration::from_secs(15);
const MAX_AGE: Duration = Duration::from_secs(300);

/// Public list metadata only; no images, credentials or installation state.
/// The query key includes filters, sorting and page size; changing the API source
/// discards the cache. Reads update recency but do not extend validation time.
#[derive(Clone, Debug)]
pub(super) struct Page<T> {
    pub entries: Vec<T>,
    pub total: Option<u32>,
    pub more: bool,
}

pub(in crate::ui::views::download) struct PageCache<T>(VecDeque<(String, Instant, Page<T>)>);

impl<T> Default for PageCache<T> {
    fn default() -> Self {
        Self(VecDeque::new())
    }
}

impl<T: Clone> PageCache<T> {
    pub(in crate::ui::views::download) fn clear(&mut self) {
        self.0.clear();
    }

    pub(super) fn get(&mut self, key: &str, now: Instant) -> Option<(Page<T>, bool)> {
        self.0
            .retain(|(_, saved, _)| now.saturating_duration_since(*saved) < MAX_AGE);
        let position = self.0.iter().position(|(k, _, _)| k == key)?;
        let entry = self.0.remove(position)?;
        let page = (
            entry.2.clone(),
            now.saturating_duration_since(entry.1) >= FRESH_FOR,
        );
        self.0.push_back(entry);
        Some(page)
    }

    pub(super) fn recent(&self, key: &str, now: Instant) -> bool {
        self.0.iter().any(|(k, saved, _)| k == key && now.saturating_duration_since(*saved) < MAX_AGE)
    }

    pub(super) fn insert(&mut self, key: String, page: Page<T>, now: Instant) {
        if page.entries.len() > ROW_LIMIT {
            return;
        }
        self.0
            .retain(|(k, saved, _)| k != &key && now.saturating_duration_since(*saved) < MAX_AGE);
        if self.0.len() == PAGE_LIMIT {
            self.0.pop_front();
        }
        self.0.push_back((key, now, page));
    }
}

pub(super) use super::super::catalog::cache::reconcile;

#[cfg(test)]
mod tests {
    use super::*;

    fn page(value: usize) -> Page<usize> {
        Page {
            entries: vec![value],
            total: Some(1000),
            more: true,
        }
    }

    #[test]
    fn reorder_add_remove_and_change_keep_unchanged_heap_identity() {
        let mut rows = vec![
            (1, "one".to_owned()),
            (2, "two".into()),
            (3, "three".into()),
        ];
        let old = rows[1].1.as_ptr();
        let key = |v: &(i32, String)| v.0;
        let same = rows.clone();
        assert!(!reconcile(&mut rows, same, key));
        assert!(reconcile(
            &mut rows,
            vec![(3, "changed".into()), (4, "new".into()), (2, "two".into())],
            key
        ));
        assert_eq!(rows[2].1.as_ptr(), old);
        assert_eq!(rows.iter().map(key).collect::<Vec<_>>(), [3, 4, 2]);
    }

    #[test]
    fn hundred_pages_keep_only_eight_most_recent() {
        let now = Instant::now();
        let mut cache = PageCache::default();
        for i in 0..100 {
            cache.insert(i.to_string(), page(i), now);
        }
        for i in 0..100 {
            assert_eq!(cache.get(&i.to_string(), now).is_some(), i >= 92);
        }
    }

    #[test]
    fn revisit_uses_cached_rows_without_extending_freshness() {
        let now = Instant::now();
        let mut cache = PageCache::default();
        let mut loads = 0;
        for index in [0, 1, 0, 1, 2, 0] {
            let key = index.to_string();
            if let Some((hit, stale)) = cache.get(&key, now) {
                assert_eq!(hit.entries, [index]);
                assert!(!stale);
            } else {
                loads += 1;
                cache.insert(key, page(index), now);
            }
        }
        assert_eq!(loads, 3);
        assert!(cache.get("0", now + FRESH_FOR).unwrap().1);
        assert!(cache.get("0", now + MAX_AGE).is_none());
    }

    #[test]
    fn bounded_working_set_and_invalidation() {
        let now = Instant::now();
        let mut cache = PageCache::default();
        for i in 0..PAGE_LIMIT {
            cache.insert(i.to_string(), page(i), now);
        }
        assert!(cache.get("0", now).is_some());
        cache.insert("new".into(), page(8), now);
        assert!(cache.get("1", now).is_none());
        assert!(cache.get("0", now).is_some());
        cache.insert(
            "oversize".into(),
            Page {
                entries: vec![0; ROW_LIMIT + 1],
                total: None,
                more: false,
            },
            now,
        );
        assert!(cache.get("oversize", now).is_none());
        cache.clear();
        assert!(cache.get("new", now).is_none());
    }
}
