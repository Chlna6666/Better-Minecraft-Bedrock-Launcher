//! Host-side state shared by the eventual Android game Activity and the
//! launcher. No ABI in this module loads an APK, claims entitlement or
//! advertises that a Minecraft backend is available.
use std::{
    num::NonZeroU64,
    time::{Duration, Instant},
};

/// Events reported by the trusted game-process bridge. The first-frame
/// event belongs to the game surface; a launcher frame, Activity start or
/// successful library load must not report it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event {
    RuntimePrepared,
    EngineInitialized,
    GameFramePresented,
    Exited,
    Failed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    Preparing,
    InitializingEngine,
    WaitingForGameFrame,
    Running,
    Exited,
    Failed,
    TimedOut,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Rejected {
    Busy,
    NoActiveSession,
    StaleSession,
    InvalidTransition,
    Expired,
}

#[derive(Clone, Copy, Debug)]
struct Active {
    id: NonZeroU64,
    phase: Phase,
    deadline: Instant,
    process_exited: bool,
}

/// One startup transaction at a time. The session token must be echoed
/// by the host for each event so that late IPC from a previous process
/// cannot mark a new game instance as running.
#[derive(Default, Debug)]
pub struct Session {
    generation: u64,
    active: Option<Active>,
}

impl Session {
    /// Call only after a compiled, trusted Android runtime adapter has
    /// accepted the current APK set and the existing game's authorization.
    pub fn begin(&mut self, now: Instant, timeout: Duration) -> Result<NonZeroU64, Rejected> {
        self.tick(now);
        if self.active.is_some_and(|session| !session.process_exited) {
            return Err(Rejected::Busy);
        }
        self.generation = self.generation.checked_add(1).ok_or(Rejected::Expired)?;
        let id = NonZeroU64::new(self.generation).expect("positive generation");
        let deadline = now.checked_add(timeout).ok_or(Rejected::Expired)?;
        self.active = Some(Active {
            id,
            phase: Phase::Preparing,
            deadline,
            process_exited: false,
        });
        Ok(id)
    }

    pub fn phase(&self) -> Option<Phase> {
        self.active.map(|session| session.phase)
    }

    pub fn tick(&mut self, now: Instant) -> Option<Phase> {
        if let Some(active) = &mut self.active
            && active.phase.pending()
            && now >= active.deadline
        {
            active.phase = Phase::TimedOut;
        }
        self.phase()
    }

    pub fn accept(
        &mut self,
        id: NonZeroU64,
        event: Event,
        now: Instant,
    ) -> Result<Phase, Rejected> {
        let active = self.active.ok_or(Rejected::NoActiveSession)?;
        if active.id != id {
            return Err(Rejected::StaleSession);
        }
        self.tick(now);
        let state = self
            .active
            .as_mut()
            .expect("tick retains the active session");
        state.phase = match (state.phase, event) {
            (Phase::Preparing, Event::RuntimePrepared) => Phase::InitializingEngine,
            (Phase::InitializingEngine, Event::EngineInitialized) => Phase::WaitingForGameFrame,
            (Phase::WaitingForGameFrame, Event::GameFramePresented) => Phase::Running,
            // A timeout is not proof the native process died. Don't admit
            // another session until the bridge reports actual process exit.
            (phase, Event::Exited) => {
                state.process_exited = true;
                match phase {
                    Phase::Running => Phase::Exited,
                    Phase::Failed | Phase::TimedOut | Phase::Exited => phase,
                    _ => Phase::Failed,
                }
            }
            (phase, Event::Failed) if !phase.terminal() => Phase::Failed,
            (Phase::TimedOut, _) => return Err(Rejected::Expired),
            _ => return Err(Rejected::InvalidTransition),
        };
        Ok(state.phase)
    }
}

impl Phase {
    fn pending(self) -> bool {
        matches!(
            self,
            Self::Preparing | Self::InitializingEngine | Self::WaitingForGameFrame
        )
    }

    fn terminal(self) -> bool {
        matches!(self, Self::Exited | Self::Failed | Self::TimedOut)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_game_surface_frame_can_complete_startup() {
        let now = Instant::now();
        let mut session = Session::default();
        let id = session.begin(now, Duration::from_secs(20)).unwrap();
        assert_eq!(
            session.begin(now, Duration::from_secs(20)),
            Err(Rejected::Busy)
        );
        assert_eq!(
            session.accept(id, Event::GameFramePresented, now),
            Err(Rejected::InvalidTransition)
        );
        assert_eq!(
            session.accept(id, Event::RuntimePrepared, now),
            Ok(Phase::InitializingEngine)
        );
        assert_eq!(
            session.accept(id, Event::EngineInitialized, now),
            Ok(Phase::WaitingForGameFrame)
        );
        assert_eq!(
            session.accept(id, Event::GameFramePresented, now),
            Ok(Phase::Running)
        );
        assert_eq!(
            session.tick(now + Duration::from_secs(60)),
            Some(Phase::Running)
        );
        assert_eq!(session.accept(id, Event::Exited, now), Ok(Phase::Exited));
    }

    #[test]
    fn timeout_rejects_late_frames_and_stale_processes() {
        let now = Instant::now();
        let mut session = Session::default();
        let first = session.begin(now, Duration::from_secs(2)).unwrap();
        let later = now + Duration::from_secs(2);
        assert_eq!(session.tick(later), Some(Phase::TimedOut));
        assert_eq!(
            session.accept(first, Event::GameFramePresented, later),
            Err(Rejected::Expired)
        );
        assert_eq!(
            session.begin(later, Duration::from_secs(5)),
            Err(Rejected::Busy)
        );
        assert_eq!(
            session.accept(first, Event::Exited, later),
            Ok(Phase::TimedOut)
        );
        let next = session.begin(later, Duration::from_secs(5)).unwrap();
        assert_ne!(first, next);
        assert_eq!(
            session.accept(first, Event::RuntimePrepared, later),
            Err(Rejected::StaleSession)
        );
        assert_eq!(session.phase(), Some(Phase::Preparing));
    }

    #[test]
    fn process_exit_before_first_frame_is_a_startup_failure() {
        let now = Instant::now();
        let mut session = Session::default();
        let id = session.begin(now, Duration::from_secs(5)).unwrap();
        session.accept(id, Event::RuntimePrepared, now).unwrap();
        session.accept(id, Event::EngineInitialized, now).unwrap();
        assert_eq!(session.accept(id, Event::Exited, now), Ok(Phase::Failed));
        assert_eq!(
            session.accept(id, Event::GameFramePresented, now),
            Err(Rejected::InvalidTransition)
        );
    }
}
