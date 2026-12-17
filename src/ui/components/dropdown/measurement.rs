use super::DropdownOption;
use gpui::*;
use std::rc::Rc;

pub(super) struct LabelMeasurement {
    font: Font,
    options: Rc<Vec<DropdownOption>>,
    width: Pixels,
}

impl LabelMeasurement {
    pub(super) fn measure(window: &Window, options: Vec<DropdownOption>) -> Self {
        let font = Self::measurement_font(window);
        let width = options.iter().fold(px(0.0), |widest, option| {
            let label_width = measure_label(window, &font, &option.label, px(13.0));
            let detail_width = option.detail.as_ref().map_or(px(0.0), |detail| {
                measure_label(window, &font, detail, px(11.0))
            });
            widest.max(label_width).max(detail_width)
        });
        Self {
            font,
            options: Rc::new(options),
            width,
        }
    }

    pub(super) fn cached(
        &self,
        window: &Window,
        options: &[DropdownOption],
    ) -> Option<(Rc<Vec<DropdownOption>>, Pixels)> {
        self.matches(&Self::measurement_font(window), options)
            .then(|| self.snapshot())
    }

    pub(super) fn snapshot(&self) -> (Rc<Vec<DropdownOption>>, Pixels) {
        (Rc::clone(&self.options), self.width)
    }

    fn measurement_font(window: &Window) -> Font {
        let style = window.text_style();
        Font {
            family: style.font_family,
            features: style.font_features,
            fallbacks: style.font_fallbacks,
            weight: FontWeight::MEDIUM,
            style: style.font_style,
        }
    }

    fn matches(&self, font: &Font, options: &[DropdownOption]) -> bool {
        self.font == *font && self.options.as_slice() == options
    }
}

pub(super) fn measure_trigger_label(window: &Window, label: &SharedString, size: Pixels) -> Pixels {
    let mut font = LabelMeasurement::measurement_font(window);
    font.weight = FontWeight::NORMAL;
    measure_label(window, &font, label, size)
}

fn measure_label(window: &Window, font: &Font, label: &SharedString, size: Pixels) -> Pixels {
    if label.is_empty() {
        return px(0.0);
    }
    window
        .text_system()
        .shape_line(
            label.clone(),
            size,
            &[TextRun {
                len: label.len(),
                font: font.clone(),
                color: window.text_style().color,
                background_color: None,
                background_corner_radius: None,
                background_padding: None,
                underline: None,
                strikethrough: None,
            }],
            None,
        )
        .width
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn measurement_key_tracks_labels_and_font() {
        let font = font("test-font");
        let measurement = LabelMeasurement {
            font: font.clone(),
            options: Rc::new(vec!["first".into(), "second".into()]),
            width: px(42.0),
        };
        let (options, width) = measurement.snapshot();
        assert!(Rc::ptr_eq(&options, &measurement.options));
        assert_eq!(width, px(42.0));
        assert!(measurement.matches(&font, &["first".into(), "second".into()]));
        assert!(!measurement.matches(&font, &["other".into(), "second".into()]));
        assert!(!measurement.matches(&font, &["second".into(), "first".into()]));
        assert!(!measurement.matches(&font, &["first".into()]));
        assert!(!measurement.matches(&font.bold(), &["first".into(), "second".into()]));
    }
}
