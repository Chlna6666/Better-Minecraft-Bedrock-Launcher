use super::*;

#[derive(Clone)]
pub(super) enum Action {
    Login,
    Switch(String),
    RequestRemoval(String),
    ConfirmRemoval(String),
    CancelDeletion,
    CancelLogin,
    FinishLogin,
    CopyCode,
    CopyLink,
    OpenLink,
}

pub(super) fn button(
    id: impl Into<ElementId>,
    action: Action,
    state: &RenderState,
    colors: &ThemeColors,
    enabled: bool,
    disabled_opacity: f32,
) -> Stateful<Div> {
    button_with_hover(id, action, state, colors, enabled, disabled_opacity, None)
}

pub(super) fn button_with_hover(
    id: impl Into<ElementId>,
    action: Action,
    state: &RenderState,
    colors: &ThemeColors,
    enabled: bool,
    disabled_opacity: f32,
    hover: Option<Hsla>,
) -> Stateful<Div> {
    let hover = hover.unwrap_or_else(|| colors.text_primary.opacity(0.06));
    let accent = colors.accent;
    let immediate_press = state.immediate_press;
    let page_focus = state.page_focus.clone();
    let button = div()
        .id(id)
        .rounded(px(8.))
        .border_1()
        .border_color(transparent_black())
        .flex()
        .items_center()
        .justify_center()
        .gap(px(8.))
        .text_size(px(12.))
        .text_color(colors.text_primary);
    if !enabled {
        return button.opacity(disabled_opacity.clamp(0.0, 1.0));
    }
    button
        .cursor_pointer()
        .tab_index(0)
        .hover(move |style| style.bg(hover))
        .focus_visible(move |style| style.border_1().border_color(accent))
        .active(move |style| {
            let style = style.opacity(0.8);
            if immediate_press {
                style
            } else {
                style.scale(motion::PRESS_SCALE)
            }
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |event, window, cx| {
            if event.standard_click() {
                cx.stop_propagation();
                let focus_panel = event.is_keyboard() && action.changes_content();
                action.run(event.is_keyboard(), cx);
                if focus_panel {
                    window.focus(&page_focus, cx);
                }
            }
        })
}

impl Action {
    fn changes_content(&self) -> bool {
        matches!(self, Self::Switch(_) | Self::ConfirmRemoval(_))
    }

    pub(super) fn run(&self, keyboard: bool, cx: &mut App) {
        cx.update_global(|state: &mut BedrockAuthState, _| state.keyboard_navigation = keyboard);
        match self {
            Self::CancelDeletion => {
                cx.update_global(|state: &mut BedrockAuthState, _| state.clear_account_deletion())
            }
            Self::CancelLogin | Self::FinishLogin => {
                let pending = cx.global::<BedrockAuthState>().device_login_dialog_open;
                cx.update_global(|state: &mut BedrockAuthState, _| {
                    state.device_login_dialog_open = false;
                    state.copied = None;
                });
                if pending && matches!(self, Self::CancelLogin) {
                    crate::core::bedrock_auth::cancel_login();
                }
            }
            Self::CopyCode | Self::CopyLink | Self::OpenLink => self.link_action(cx),
            _ => self.account_action(cx),
        }
    }

    fn link_action(&self, cx: &mut App) {
        let snapshot = &cx.global::<BedrockAuthState>().snapshot;
        let (value, copied) = match self {
            Self::CopyCode => (snapshot.user_code.clone(), "code"),
            _ => (snapshot.verification_url.clone(), "link"),
        };
        let Some(value) = value.filter(|value| !value.is_empty()) else {
            return;
        };
        if matches!(self, Self::OpenLink) {
            cx.open_url(&value);
        } else {
            cx.write_to_clipboard(ClipboardItem::new_string(value));
            cx.update_global(|state: &mut BedrockAuthState, _| state.copied = Some(copied));
        }
    }

    fn account_action(&self, cx: &mut App) {
        let state = cx.global::<BedrockAuthState>();
        if !matches!(
            state.snapshot.phase,
            AuthPhase::SignedIn | AuthPhase::SignedOut | AuthPhase::Error
        ) {
            return;
        }
        if let Self::RequestRemoval(id) = self {
            cx.update_global(|state: &mut BedrockAuthState, _| {
                state.request_account_deletion(id.clone())
            });
            return;
        }
        if let Self::ConfirmRemoval(id) = self {
            if crate::core::bedrock_auth::is_system_local_account(id)
                || state.pending_delete_account_id.as_ref() != Some(id)
            {
                return;
            }
        }
        let retry_target = match self {
            Self::Switch(id) => Some(id.clone()),

            _ => None,
        };
        let result = match self {
            Self::Login => crate::core::bedrock_auth::start_login(),
            Self::Switch(id) => crate::core::bedrock_auth::switch_account(id.clone()),
            Self::ConfirmRemoval(id) => crate::core::bedrock_auth::remove_account(id.clone()),

            _ => return,
        };
        cx.update_global(|state: &mut BedrockAuthState, _| {
            state.clear_account_deletion();
            if matches!(self, Self::Login) && result.is_ok() {
                state.device_login_dialog_open = true;
                // The request phase is published synchronously by start_login. The watch
                // bridge delivers it afterwards; do not flash the prior account success.
                state.snapshot.phase = AuthPhase::RequestingCode;
                state.copied = None;
            }
            if matches!(self, Self::Switch(_) | Self::Login) {
                state.retry_account_id = retry_target;
            }
            state.feedback = result.err().map(|error| {
                tracing::warn!(%error, "Xbox account action failed");
                error.to_string()
            });
        });
    }
}
