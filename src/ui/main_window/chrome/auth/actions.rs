use super::*;

#[derive(Clone)]
pub(super) enum Action {
    Toggle {
        panel: FocusHandle,
        trigger: FocusHandle,
    },
    Close(FocusHandle),
    Login,
    Switch(String),
    Delete(String),
    CancelDeletion,
    CancelLogin,
    Retry,
    CopyCode,
    CopyLink,
    OpenLink,
    #[cfg(target_os = "android")]
    OpenPlayGames,
    #[cfg(target_os = "android")]
    PlayGamesHelp,
}

pub(super) fn button(
    id: impl Into<ElementId>,
    action: Action,
    state: &RenderState,
    colors: &ThemeColors,
    enabled: bool,
    disabled_opacity: f32,
) -> Stateful<Div> {
    let hover = colors.text_primary.opacity(0.06);
    let accent = colors.accent;
    let reduced_motion = state.reduced_motion;
    // Android taps can leave the pointer hover state active after the panel opens.
    // Keep the header avatar bare without changing account actions inside the panel.
    let bare_avatar = cfg!(target_os = "android") && matches!(&action, Action::Toggle { .. });
    let panel_focus = state.panel_focus.clone();
    let button = div()
        .id(id)
        .rounded(px(8.))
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
        .when(!bare_avatar, |button| {
            button
                .hover(move |style| style.bg(hover))
                .focus(move |style| style.bg(accent.opacity(0.16)))
        })
        .active(move |style| {
            let style = style.opacity(0.8);
            if reduced_motion {
                style
            } else {
                style.scale(motion::PRESS_SCALE)
            }
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |event, window, cx| {
            if event.standard_click() {
                cx.stop_propagation();
                let focus_panel = event.is_keyboard() && action.changes_content(cx);
                action.run(event.is_keyboard(), window, cx);
                if focus_panel {
                    window.focus(&panel_focus, cx);
                }
            }
        })
}

impl Action {
    fn changes_content(&self, cx: &App) -> bool {
        match self {
            Self::Login | Self::Switch(_) | Self::Retry | Self::CancelLogin => true,
            Self::Delete(id) => {
                cx.global::<BedrockAuthState>()
                    .pending_delete_account_id
                    .as_ref()
                    == Some(id)
            }
            _ => false,
        }
    }

    fn run(&self, keyboard: bool, window: &mut Window, cx: &mut App) {
        cx.update_global(|state: &mut BedrockAuthState, _| state.keyboard_navigation = keyboard);
        match self {
            Self::Toggle { panel, trigger } => {
                cx.update_global(|state: &mut BedrockAuthState, _| state.toggle_dialog());
                if cx.global::<BedrockAuthState>().dialog_open {
                    window.focus(panel, cx);
                } else {
                    window.focus(trigger, cx);
                }
            }
            Self::Close(focus) => {
                cx.update_global(|state: &mut BedrockAuthState, _| state.close_dialog());
                window.focus(focus, cx);
            }
            Self::CancelDeletion => {
                cx.update_global(|state: &mut BedrockAuthState, _| state.clear_account_deletion())
            }
            Self::CancelLogin => crate::core::bedrock_auth::cancel_login(),
            Self::CopyCode | Self::CopyLink | Self::OpenLink => self.link_action(cx),
            #[cfg(target_os = "android")]
            Self::OpenPlayGames => Self::open_play_games(cx),
            #[cfg(target_os = "android")]
            Self::PlayGamesHelp => cx.open_url("https://support.google.com/googleplay/answer/14641155?hl=zh-Hans"),
            _ => self.account_action(cx),
        }
    }

    #[cfg(target_os = "android")]
    fn open_play_games(cx: &mut App) {
        let job = cx.background_executor().spawn(async {
            crate::android::packages::open_play_games()
        });
        cx.spawn(async move |cx| {
            let result = job.await;
            let _ = cx.update(|cx| {
                cx.update_global(|state: &mut BedrockAuthState, _| {
                    state.feedback = match result {
                        Ok(true) => None,
                        Ok(false) => Some(t!("Android.play_games_unavailable").to_string()),
                        Err(error) => {
                            tracing::warn!(%error, "Could not open Android Play Games");
                            Some(t!("Android.play_games_unavailable").to_string())
                        }
                    };
                });
            });
        }).detach();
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
        if let Self::Delete(id) = self {
            if crate::core::bedrock_auth::is_system_local_account(id) {
                return;
            }
            if state.pending_delete_account_id.as_ref() != Some(id) {
                cx.update_global(|state: &mut BedrockAuthState, _| {
                    state.request_account_deletion(id.clone())
                });
                return;
            }
        }
        let result = match self {
            Self::Login => crate::core::bedrock_auth::start_login(),
            Self::Switch(id) => crate::core::bedrock_auth::switch_account(id.clone()),
            Self::Delete(id) => crate::core::bedrock_auth::remove_account(id.clone()),
            Self::Retry => state
                .snapshot
                .retry_account()
                .map(str::to_owned)
                .map_or_else(
                    crate::core::bedrock_auth::start_login,
                    crate::core::bedrock_auth::switch_account,
                ),
            _ => return,
        };
        cx.update_global(|state: &mut BedrockAuthState, _| {
            state.clear_account_deletion();
            state.feedback = result.err().map(|error| {
                tracing::warn!(%error, "Xbox account action failed");
                error.to_string()
            });
        });
    }
}
