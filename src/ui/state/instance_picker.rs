//! Pure rules for the launcher's instance selector. The source catalog already
//! orders by session count, numeric version and folder; only one entry is pinned.
pub(crate) fn pin_latest<T, K: Ord>(items: &mut [T], started: impl Fn(&T) -> Option<K>) {
    let mut winner = None;
    for (index, item) in items.iter().enumerate() {
        if let Some(time) = started(item)
            && winner.as_ref().is_none_or(|(_, best)| &time > best)
        {
            winner = Some((index, time));
        }
    }
    // Rotating the prefix, not swapping two entries, preserves all other ranks.
    if let Some((index, _)) = winner {
        items[..=index].rotate_right(1);
    }
}

pub(crate) fn matches(query: &str, fields: [&str; 4]) -> bool {
    let fields = fields.map(str::to_lowercase);
    query
        .split_whitespace()
        .all(|part| fields.iter().any(|field| field.contains(part)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn latest_only_moves_to_front() {
        let mut list = [
            ("often", Some(4)),
            ("other", Some(7)),
            ("recent", Some(10)),
            ("new", None),
        ];
        pin_latest(&mut list, |t| t.1);
        assert_eq!(list.map(|t| t.0), ["recent", "often", "other", "new"]);
    }
    #[test]
    fn ties_keep_catalog_priority_and_missing_history_is_not_a_launch() {
        let mut tied = [
            ("often", Some(2)),
            ("A", Some(4)),
            ("B", Some(4)),
            ("C", None),
        ];
        pin_latest(&mut tied, |v| v.1);
        assert_eq!(tied.map(|v| v.0), ["A", "often", "B", "C"]);
        let mut new = [("B", None::<i64>), ("A", None)];
        pin_latest(&mut new, |v| v.1);
        assert_eq!(new.map(|v| v.0), ["B", "A"]);
    }
    #[test]
    fn search_matches_tokens_across_fields_and_preserves_catalog_order() {
        let items = [
            ["生存 A", "Minecraft", "1.26.70", "1.26.70.3"],
            ["生存 a", "Minecraft", "1.26.33", "1.26.33.1"],
        ];
        let filtered = |q: &str| {
            items
                .iter()
                .enumerate()
                .filter(|(_, f)| matches(q, **f))
                .map(|(i, _)| i)
                .collect::<Vec<_>>()
        };
        assert_eq!(filtered("a 70.3"), [0]);
        assert_eq!(filtered("生存"), [0, 1]);
        assert!(filtered("不存在").is_empty());
        assert_eq!(filtered("   "), [0, 1]);
    }
}
