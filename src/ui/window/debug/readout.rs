//! Formatting and sampling rules shared by the live debugger and its regression tests.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum LogLevelTone {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
    Plain,
}

pub(super) fn detect_log_tone(line: &str) -> LogLevelTone {
    // Only the header carries a level. Text and continuation lines are opaque.
    let mut words = line.split_ascii_whitespace();
    let timestamp = |s: &str| {
        s.bytes().next().is_some_and(|c| c.is_ascii_digit()) && (s.contains(':') || s.contains('-'))
    };
    let level = words.find(|s| !timestamp(s.trim_matches(['[', ']'])));
    let word = level.unwrap_or("").trim_matches(['[', ']', ':']);
    [
        ("ERROR", LogLevelTone::Error),
        ("WARN", LogLevelTone::Warn),
        ("INFO", LogLevelTone::Info),
        ("DEBUG", LogLevelTone::Debug),
        ("TRACE", LogLevelTone::Trace),
    ]
    .into_iter()
    .find(|(name, _)| word.eq_ignore_ascii_case(name))
    .map_or(LogLevelTone::Plain, |(_, level)| level)
}

pub(super) fn bytes_to_human(bytes: u64) -> String {
    const UNITS: [&str; 7] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    let mut unit = 0;
    let mut value = bytes as f64;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

pub(super) fn window_geometry(lw: f32, lh: f32, pw: f32, ph: f32, scale: f32) -> String {
    let valid = |v: f32| v.is_finite() && v > 0.;
    if !valid(lw) || !valid(lh) {
        return "—".into();
    }
    let mut parts = vec![format!("{lw:.0} × {lh:.0} DIP")];
    if valid(pw) && valid(ph) {
        parts.push(format!("{pw:.0} × {ph:.0} px"));
    }
    if valid(scale) {
        parts.push(format!("{scale:.2}×"));
    }
    parts.join(" · ")
}

pub(super) fn measured_frame_ms(samples: usize, median_us: usize) -> Option<f32> {
    (samples != 0).then_some(median_us as f32 / 1000.)
}

pub(super) fn history_ratio(value: f32, max: f32) -> f32 {
    if value.is_finite() && max.is_finite() && max > 0. {
        (value / max).clamp(0., 1.)
    } else {
        0.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn severity_is_the_header_not_message_text() {
        assert_eq!(
            detect_log_tone("00:12:18.064  INFO bmcbl: received ERROR in sample"),
            LogLevelTone::Info
        );
        assert_eq!(
            detect_log_tone("[17:35:42 WARN] [test] not DEBUG"),
            LogLevelTone::Warn
        );
        assert_eq!(
            detect_log_tone("2026-12-28T12:23:41Z DEBUG x"),
            LogLevelTone::Debug
        );
        assert_eq!(
            detect_log_tone("2026-12-28 12:23:41 TRACE x"),
            LogLevelTone::Trace
        );
        assert_eq!(detect_log_tone("ERROR: stopped"), LogLevelTone::Error);
        assert_eq!(
            detect_log_tone("   caused by ERROR here"),
            LogLevelTone::Plain
        );
        assert_eq!(detect_log_tone("INFORMATIONAL notice"), LogLevelTone::Plain);
    }
    #[test]
    fn units_use_binary_prefixes() {
        assert_eq!(bytes_to_human(1023), "1023 B");
        assert_eq!(bytes_to_human(1024), "1.00 KiB");
        assert_eq!(bytes_to_human(3 << 19), "1.50 MiB");
    }
    #[test]
    fn geometry_distinguishes_logical_and_device_pixels() {
        assert_eq!(
            window_geometry(800., 600., 1200., 900., 1.5),
            "800 × 600 DIP · 1200 × 900 px · 1.50×"
        );
        assert_eq!(window_geometry(0., 0., 0., 0., 0.), "—");
        assert_eq!(
            window_geometry(800., 600., 0., 0., f32::NAN),
            "800 × 600 DIP"
        );
    }
    #[test]
    fn duration_is_measured_and_needs_a_sample() {
        assert_eq!(measured_frame_ms(0, 0), None);
        assert_eq!(measured_frame_ms(20, 2250), Some(2.25));
        assert_eq!(measured_frame_ms(1, 0), Some(0.));
    }
    #[test]
    fn chart_does_not_invent_activity() {
        assert_eq!(history_ratio(0., 24.), 0.);
        assert_eq!(history_ratio(3., 24.), 0.125);
        assert_eq!(history_ratio(f32::NAN, 24.), 0.);
    }
}
