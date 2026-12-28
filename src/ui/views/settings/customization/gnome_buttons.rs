//! Current-user GNOME window buttons. Run only after an explicit settings action, never on startup.
use std::{env, process::Command};
const SCHEMA: &str = "org.gnome.desktop.wm.preferences";
const KEY: &str = "button-layout";

pub(super) fn available() -> bool {
    env::var("XDG_CURRENT_DESKTOP")
        .ok()
        .is_some_and(|v| v.split(':').any(|d| d.eq_ignore_ascii_case("gnome")))
}

// Never guess the meaning of malformed or unfamiliar GVariant syntax. Keep unrelated
// controls, grouping, left-handed layouts and any existing minimize/maximize controls.
fn with_missing_buttons(layout: &str) -> Option<String> {
    let (left, right) = layout.split_once(':')?;
    fn parse(side: &str) -> Option<Vec<&str>> {
        if side.is_empty() {
            return Some(Vec::new());
        }
        side.split(',')
            .map(|s| {
                (!s.is_empty()
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
                .then_some(s)
            })
            .collect()
    }
    let mut left = parse(left)?;
    let mut right = parse(right)?;
    let left_controls = left.contains(&"close")
        || (!right.contains(&"close")
            && left.iter().any(|b| matches!(*b, "maximize" | "minimize")));
    for button in ["minimize", "maximize"] {
        if left.contains(&button) || right.contains(&button) {
            continue;
        }
        if left_controls {
            let i = if button == "minimize" {
                left.iter().position(|b| *b == "maximize")
            } else {
                None
            };
            left.insert(i.unwrap_or(left.len()), button);
        } else {
            let before = right
                .iter()
                .position(|&b| b == "close" || (button == "minimize" && b == "maximize"));
            right.insert(before.unwrap_or(right.len()), button);
        }
    }
    Some(format!("{}:{}", left.join(","), right.join(",")))
}

fn get() -> Result<String, ()> {
    let out = Command::new("gsettings")
        .args(["get", SCHEMA, KEY])
        .output()
        .map_err(|_| ())?;
    if !out.status.success() {
        return Err(());
    }
    let value = std::str::from_utf8(&out.stdout).map_err(|_| ())?.trim();
    let value = value
        .strip_prefix('\'')
        .and_then(|v| v.strip_suffix('\''))
        .ok_or(())?;
    Ok(value.to_owned())
}

pub(super) fn apply() -> Result<(), ()> {
    if !available() {
        return Err(());
    }
    let old = get()?;
    let new = with_missing_buttons(&old).ok_or(())?;
    if old != new {
        let out = Command::new("gsettings")
            .args(["set", SCHEMA, KEY, &new])
            .output()
            .map_err(|_| ())?;
        if !out.status.success() || get()? != new {
            return Err(());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::with_missing_buttons as add;
    #[test]
    fn default_layout() {
        assert_eq!(
            add("appmenu:close").as_deref(),
            Some("appmenu:minimize,maximize,close")
        );
    }
    #[test]
    fn left_and_right_layouts() {
        for (a, b) in [
            ("close:menu", "close,minimize,maximize:menu"),
            ("menu:maximize,close", "menu:minimize,maximize,close"),
            ("close,minimize:menu", "close,minimize,maximize:menu"),
            ("menu:", "menu:minimize,maximize"),
            ("maximize:minimize,close", "maximize:minimize,close"),
            (
                "appmenu:spacer,close",
                "appmenu:spacer,minimize,maximize,close",
            ),
        ] {
            assert_eq!(add(a).as_deref(), Some(b));
            assert_eq!(add(b).as_deref(), Some(b));
        }
    }
    #[test]
    fn rejects_unrecognized_syntax() {
        for bad in [
            "no-separator",
            "appmenu:close:foo",
            ":minimize,,close",
            "menu:bad key",
            "menu:quoted'",
        ] {
            assert_eq!(add(bad), None);
        }
    }
}
