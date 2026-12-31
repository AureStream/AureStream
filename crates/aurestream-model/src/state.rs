use std::error::Error;
use std::fmt;

use serde::{Deserialize, Serialize};

/// Lifecycle state of the supervised proxy engine.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum EngineState {
    Idle,
    Starting,
    Running,
    Stopping,
    Failed { reason: String },
}

impl EngineState {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Stopping => "stopping",
            Self::Failed { .. } => "failed",
        }
    }
}

impl fmt::Display for EngineState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Failed { reason } => write!(f, "failed: {reason}"),
            other => f.write_str(other.kind()),
        }
    }
}

/// Error returned when an illegal `EngineState` transition is requested.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct StateError {
    pub from: String,
    pub to: String,
}

impl fmt::Display for StateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid engine state transition: {} -> {}", self.from, self.to)
    }
}

impl Error for StateError {}

/// Finite state machine enforcing valid proxy engine lifecycle transitions.
#[derive(Debug, Clone)]
pub struct StateMachine {
    state: EngineState,
}

impl Default for StateMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl StateMachine {
    pub fn new() -> Self {
        Self {
            state: EngineState::Idle,
        }
    }

    pub fn state(&self) -> &EngineState {
        &self.state
    }

    pub fn force(&mut self, next: EngineState) {
        self.state = next;
    }

    pub fn transition(&mut self, next: EngineState) -> Result<(), StateError> {
        let allowed = matches!(
            (&self.state, &next),
            (EngineState::Idle | EngineState::Failed { .. }, EngineState::Starting)
                | (EngineState::Starting, EngineState::Running)
                | (EngineState::Running, EngineState::Stopping)
                | (EngineState::Stopping, EngineState::Idle)
                | (
                    EngineState::Starting | EngineState::Running | EngineState::Stopping,
                    EngineState::Failed { .. }
                )
                | (EngineState::Failed { .. }, EngineState::Idle)
        );

        if allowed {
            self.state = next;
            Ok(())
        } else {
            Err(StateError {
                from: self.state.kind().to_owned(),
                to: next.kind().to_owned(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_machine_allows_all_legal_transitions() {
        let mut sm = StateMachine::new();
        assert_eq!(sm.state(), &EngineState::Idle);

        // Normal lifecycle: Idle -> Starting -> Running -> Stopping -> Idle
        assert!(sm.transition(EngineState::Starting).is_ok());
        assert_eq!(sm.state().kind(), "starting");
        assert!(sm.transition(EngineState::Running).is_ok());
        assert_eq!(sm.state().kind(), "running");
        assert!(sm.transition(EngineState::Stopping).is_ok());
        assert_eq!(sm.state().kind(), "stopping");
        assert!(sm.transition(EngineState::Idle).is_ok());
        assert_eq!(sm.state().kind(), "idle");

        // Starting -> Failed -> Starting -> Running -> Failed -> Stopping is illegal
        assert!(sm.transition(EngineState::Starting).is_ok());
        assert!(sm
            .transition(EngineState::Failed {
                reason: "boom".into()
            })
            .is_ok());
        assert_eq!(sm.state().to_string(), "failed: boom");
        assert!(sm.transition(EngineState::Starting).is_ok());
        assert!(sm.transition(EngineState::Running).is_ok());
        assert!(sm
            .transition(EngineState::Failed {
                reason: "crash".into()
            })
            .is_ok());

        // Failed -> Idle
        assert!(sm.transition(EngineState::Idle).is_ok());
        assert_eq!(sm.state(), &EngineState::Idle);

        // Stopping -> Failed
        sm.force(EngineState::Stopping);
        assert!(sm
            .transition(EngineState::Failed {
                reason: "timeout".into()
            })
            .is_ok());
    }

    #[test]
    fn state_machine_rejects_illegal_transitions_without_mutating() {
        let mut sm = StateMachine::new();
        let err = sm.transition(EngineState::Running).unwrap_err();
        assert_eq!(err.from, "idle");
        assert_eq!(err.to, "running");
        assert_eq!(sm.state(), &EngineState::Idle);

        assert!(sm.transition(EngineState::Stopping).is_err());
        assert!(sm
            .transition(EngineState::Failed {
                reason: "nope".into()
            })
            .is_err());
        assert_eq!(sm.state(), &EngineState::Idle);

        sm.force(EngineState::Running);
        assert!(sm.transition(EngineState::Idle).is_err());
        assert!(sm.transition(EngineState::Starting).is_err());
        assert_eq!(sm.state(), &EngineState::Running);

        sm.force(EngineState::Failed {
            reason: "err".into(),
        });
        assert!(sm.transition(EngineState::Running).is_err());
        assert!(sm.transition(EngineState::Stopping).is_err());
    }

    #[test]
    fn engine_state_serde_roundtrip() {
        let failed = EngineState::Failed {
            reason: "port in use".into(),
        };
        let json = serde_json::to_value(&failed).unwrap();
        assert_eq!(json["kind"], "failed");
        assert_eq!(json["reason"], "port in use");

        let roundtrip: EngineState = serde_json::from_value(json).unwrap();
        assert_eq!(roundtrip, failed);
    }
}
