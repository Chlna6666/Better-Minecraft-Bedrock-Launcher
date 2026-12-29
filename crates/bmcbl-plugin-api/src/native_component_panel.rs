//! Shared launcher-native component setup panel. It describes the actual lifecycle;
//! it never performs downloads, loads libraries or grants permissions.
use crate::{
    Align, IconNode, TextNode, TextSizeToken, ThemeToken, View, ViewNode, ViewStyle, default_style,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NativeComponentStatus {
    Missing,
    Inactive,
    Checking,
    Downloading,
    Verifying,
    AwaitingApproval,
    Loading,
    Ready,
    Failed,
}

impl NativeComponentStatus {
    fn appearance(self) -> (&'static str, ThemeToken) {
        match self {
            Self::Missing | Self::Inactive => ("plug", ThemeToken::SecondaryText),
            Self::Checking | Self::Downloading | Self::Verifying | Self::Loading => {
                ("activity", ThemeToken::Accent)
            }
            Self::AwaitingApproval => ("info", ThemeToken::Accent),
            Self::Ready => ("plug", ThemeToken::Accent),
            Self::Failed => ("alert", ThemeToken::Danger),
        }
    }

    fn is_busy(self) -> bool {
        matches!(
            self,
            Self::Checking
                | Self::Downloading
                | Self::Verifying
                | Self::AwaitingApproval
                | Self::Loading
        )
    }
}

/// Common compact preference surface with an anchored action row. All labels are
/// supplied by the plug-in so locale selection remains the application's concern.
#[must_use]
pub struct NativeComponentPanel {
    title: String,
    status: NativeComponentStatus,
    status_label: String,
    description: Option<String>,
    detail: Option<String>,
    primary: Option<(String, String)>,
    secondary: Option<(String, String)>,
}
impl NativeComponentPanel {
    pub fn new(
        title: impl Into<String>,
        status: NativeComponentStatus,
        status_label: impl Into<String>,
    ) -> Self {
        Self {
            title: title.into(),
            status,
            status_label: status_label.into(),
            description: None,
            detail: None,
            primary: None,
            secondary: None,
        }
    }

    pub fn description(mut self, text: impl Into<String>) -> Self {
        self.description = Some(text.into());
        self
    }
    pub fn detail(mut self, text: impl Into<String>) -> Self {
        self.detail = Some(text.into());
        self
    }
    pub fn primary(mut self, label: impl Into<String>, action: impl Into<String>) -> Self {
        self.primary = Some((label.into(), action.into()));
        self
    }
    pub fn secondary(mut self, label: impl Into<String>, action: impl Into<String>) -> Self {
        self.secondary = Some((label.into(), action.into()));
        self
    }

    pub fn finish(self) -> View {
        let (icon, color) = self.status.appearance();
        let heading = View::node(ViewNode::Text(TextNode {
            text: self.title,
            style: ViewStyle {
                emphasis: true,
                full_width: true,
                ..default_style()
            },
        }));
        let icon = ViewNode::Icon(IconNode {
            name: icon.into(),
            style: ViewStyle {
                color: Some(color),
                ..default_style()
            },
        });
        let badge = View::badge_styled(
            self.status_label,
            ViewStyle {
                color: Some(color),
                text_size: TextSizeToken::Small,
                ..default_style()
            },
        );
        let mut body = View::column()
            .padding(0)
            .gap(0)
            .full_width()
            .background(ThemeToken::Surface);
        let mut header = View::column().padding(12).gap(8).full_width().child(
            View::row()
                .padding(0)
                .gap(8)
                .align(Align::Center)
                .full_width()
                .child(icon)
                .child(heading)
                .child(badge),
        );
        if let Some(description) = self.description {
            header = header.child(paragraph(description, ThemeToken::SecondaryText));
        }
        if let Some(detail) = self.detail {
            header = header.child(paragraph(
                detail,
                if self.status == NativeComponentStatus::Failed {
                    ThemeToken::Danger
                } else {
                    ThemeToken::SecondaryText
                },
            ));
        }
        body = body.child(header);
        // Busy states must not offer the original install action again.
        let primary = self.primary.filter(|_| !self.status.is_busy());
        if primary.is_some() || self.secondary.is_some() {
            let mut actions = View::row()
                .padding(0)
                .gap(8)
                .align(Align::Center)
                .full_width()
                .child(View::column().padding(0).gap(0).full_width());
            if let Some((caption, id)) = self.secondary {
                actions = actions.child(View::secondary_button(caption, id));
            }
            if let Some((caption, id)) = primary {
                actions = actions.child(View::button(caption, id));
            }
            body = body.child(ViewNode::Separator).child(
                View::column()
                    .padding(10)
                    .gap(0)
                    .full_width()
                    .child(actions),
            );
        }
        body.finish_view()
    }
}

fn paragraph(text: String, color: ThemeToken) -> View {
    // Preserve UTF-8 and bound error text before the host validates it.
    let mut text = text;
    if text.len() > 8192 {
        let mut end = 8189;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push('…');
    }
    View::node(ViewNode::Text(TextNode {
        text,
        style: ViewStyle {
            color: Some(color),
            full_width: true,
            ..default_style()
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn busy_states_do_not_offer_duplicate_install_and_failure_can_retry() {
        let actions = |status| {
            NativeComponentPanel::new("组件", status, "状态")
                .primary("安装", "install")
                .secondary("日志", "logs")
                .finish()
                .finish()
                .nodes
                .into_iter()
                .filter_map(|node| match node {
                    ViewNode::Button(button) => Some(button.action_id),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        for busy in [
            NativeComponentStatus::Checking,
            NativeComponentStatus::Downloading,
            NativeComponentStatus::Verifying,
            NativeComponentStatus::AwaitingApproval,
            NativeComponentStatus::Loading,
        ] {
            assert_eq!(actions(busy), ["logs"]);
        }
        assert_eq!(actions(NativeComponentStatus::Failed), ["logs", "install"]);
        assert_eq!(
            actions(NativeComponentStatus::Inactive),
            ["logs", "install"]
        );
    }
}
