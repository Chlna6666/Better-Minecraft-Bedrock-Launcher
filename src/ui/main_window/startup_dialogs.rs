//! The main window is the single presentation owner for asynchronous startup
//! prompts. The source state owns each request until the user resolves it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Dialog {
    Dependencies,
    Update,
    LaunchPrerequisite,
    Launcher,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Requests {
    pub dependencies: bool,
    pub update: bool,
    pub launch_prerequisite: bool,
    pub launcher: bool,
}

#[derive(Default)]
pub(super) struct Lane {
    // Keep the first visible optional prompt ahead of later arrivals, including
    // its closing transition; temporarily suppress it for explicit user work.
    optional_owner: Option<Dialog>,
}

impl Lane {
    pub fn choose(
        &mut self,
        mandatory_blocked: bool,
        manual_overlay: bool,
        requests: Requests,
    ) -> Option<Dialog> {
        if self.optional_owner.is_some_and(|owner| match owner {
            Dialog::Dependencies => !requests.dependencies,
            Dialog::Update => !requests.update,
            _ => true,
        }) {
            self.optional_owner = None;
        }
        if mandatory_blocked {
            return None;
        }
        // Actual game-launch repair/progress is an explicit action; don't
        // replace its actionable error with an optional startup notification.
        if requests.launch_prerequisite {
            return Some(Dialog::LaunchPrerequisite);
        }
        if requests.launcher {
            return Some(Dialog::Launcher);
        }
        if manual_overlay {
            return None;
        }
        if self.optional_owner.is_none() {
            self.optional_owner = if requests.dependencies {
                Some(Dialog::Dependencies)
            } else if requests.update {
                Some(Dialog::Update)
            } else {
                None
            };
        }
        self.optional_owner
    }
}

#[cfg(test)]
mod tests {
    use super::{Dialog::*, Lane, Requests};
    fn both() -> Requests { Requests { dependencies: true, update: true, ..Default::default() } }

    #[test]
    fn new_user_agreement_tour_persistence_and_error_hold_requests() {
        let mut lane = Lane::default();
        // Agreement, welcome, saving, failed save (tour reopens).
        for _ in 0..4 { assert_eq!(lane.choose(true, false, both()), None); }
        // Successful save releases both requests, not just the first.
        assert_eq!(lane.choose(false, false, both()), Some(Dependencies));
        assert_eq!(lane.choose(false, false, Requests { dependencies: false, ..both() }), Some(Update));
        assert_eq!(lane.choose(false, false, Requests::default()), None);
    }

    #[test]
    fn existing_user_update_first_holds_through_close_until_dependency_can_present() {
        let mut lane = Lane::default();
        assert_eq!(lane.choose(false, false, Requests { update: true, ..Default::default() }), Some(Update));
        assert_eq!(lane.choose(false, false, both()), Some(Update));
        // update=true includes its close animation.
        assert_eq!(lane.choose(false, false, both()), Some(Update));
        assert_eq!(lane.choose(false, false, Requests { update: false, ..both() }), Some(Dependencies));
        assert_eq!(lane.choose(false, false, Requests::default()), None);
    }

    #[test]
    fn dependency_first_keeps_install_flow_and_update_follows_completion_or_skip() {
        let mut lane = Lane::default();
        assert_eq!(lane.choose(false, false, Requests { dependencies: true, ..Default::default() }), Some(Dependencies));
        for _ in 0..8 { assert_eq!(lane.choose(false, false, both()), Some(Dependencies)); }
        assert_eq!(lane.choose(false, false, Requests { dependencies: false, ..both() }), Some(Update));
        assert_eq!(lane.choose(false, false, Requests::default()), None);
    }

    #[test]
    fn explicit_settings_or_import_dialog_holds_optional_notifications_without_drop() {
        let mut lane = Lane::default();
        assert_eq!(lane.choose(false, true, both()), None);
        assert_eq!(lane.choose(false, false, both()), Some(Dependencies));
        assert_eq!(lane.choose(false, true, both()), None);
        assert_eq!(lane.choose(false, false, both()), Some(Dependencies));
        assert_eq!(lane.choose(false, true, Requests { dependencies: false, ..both() }), None);
        assert_eq!(lane.choose(false, false, Requests { dependencies: false, ..both() }), Some(Update));
    }

    #[test]
    fn prerequisite_error_and_game_launch_progress_do_not_conflict_or_consume_update() {
        let mut lane = Lane::default();
        assert_eq!(lane.choose(false, false, both()), Some(Dependencies));
        assert_eq!(lane.choose(false, false, Requests { launch_prerequisite: true, launcher: true, ..both() }), Some(LaunchPrerequisite));
        assert_eq!(lane.choose(false, false, Requests { launcher: true, ..both() }), Some(Launcher));
        assert_eq!(lane.choose(false, false, both()), Some(Dependencies));
        assert_eq!(lane.choose(false, false, Requests { dependencies: false, ..both() }), Some(Update));
    }

    #[test]
    fn healthy_dependencies_or_update_notes_still_loading_never_create_empty_modal() {
        let mut lane = Lane::default();
        assert_eq!(lane.choose(false, false, Requests::default()), None);
        assert_eq!(lane.choose(false, false, Requests { dependencies: true, ..Default::default() }), Some(Dependencies));
        assert_eq!(lane.choose(false, false, Requests::default()), None);
    }
}
