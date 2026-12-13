//! Native requests: what someone asked for, and where the request stands
//! (docs/06-state-machines.md, ADR 0013). The rows live in `media_requests`
//! (docs/04-database.md); the endpoints that create them are a later issue.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// What a request asks for: one movie or one show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TargetKind {
    Movie,
    Show,
}

impl TargetKind {
    /// Every target kind, in the order of `docs/04-database.md`.
    pub const ALL: &'static [TargetKind] = &[TargetKind::Movie, TargetKind::Show];

    /// The form stored in `media_requests.target_kind`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            TargetKind::Movie => "movie",
            TargetKind::Show => "show",
        }
    }

    /// The kind as stored, or `None` for any other text.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|kind| kind.as_str() == text)
    }
}

impl fmt::Display for TargetKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The state of a request, stored in `media_requests.state`.
///
/// `approved` is the recorded step between the decision and the fulfilment
/// attempt, which runs in the same operation. It is never a resting state a
/// requester waits in, but it counts as open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Pending,
    Approved,
    Denied,
    Cancelled,
    Expired,
    Fulfilled,
    Failed,
}

impl State {
    /// Every state, in the order of ADR 0013.
    pub const ALL: &'static [State] = &[
        State::Pending,
        State::Approved,
        State::Denied,
        State::Cancelled,
        State::Expired,
        State::Fulfilled,
        State::Failed,
    ];

    /// The states that count against the per-user open-request limit:
    /// `pending`, `approved` and `failed`.
    pub const OPEN: &'static [State] = &[State::Pending, State::Approved, State::Failed];

    /// The form stored in `media_requests.state`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            State::Pending => "pending",
            State::Approved => "approved",
            State::Denied => "denied",
            State::Cancelled => "cancelled",
            State::Expired => "expired",
            State::Fulfilled => "fulfilled",
            State::Failed => "failed",
        }
    }

    /// The state as stored, or `None` for any other text.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|state| state.as_str() == text)
    }

    /// Whether the request is still open: `pending`, `approved` or `failed`.
    /// Open is what the partial unique indexes and the per-user limit count.
    #[must_use]
    pub const fn is_open(self) -> bool {
        matches!(self, State::Pending | State::Approved | State::Failed)
    }

    /// Whether no transition leaves the state. `failed` is not terminal in
    /// this sense: an approver may retry fulfilment from it.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            State::Denied | State::Cancelled | State::Expired | State::Fulfilled
        )
    }
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A string that is not a request state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownState(pub String);

impl fmt::Display for UnknownState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown request state `{}`", self.0)
    }
}

impl std::error::Error for UnknownState {}

impl FromStr for State {
    type Err = UnknownState;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        State::parse(s).ok_or_else(|| UnknownState(s.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_round_trip_through_their_stored_form() {
        for &state in State::ALL {
            assert_eq!(state.to_string().parse(), Ok(state));
            assert_eq!(State::parse(state.as_str()), Some(state));
        }
        assert_eq!(State::Pending.as_str(), "pending");
        assert_eq!(
            "waiting".parse::<State>(),
            Err(UnknownState("waiting".into()))
        );
        assert_eq!(State::parse("Pending"), None);
        assert_eq!(
            State::ALL
                .iter()
                .map(|state| state.as_str())
                .collect::<Vec<_>>(),
            [
                "pending",
                "approved",
                "denied",
                "cancelled",
                "expired",
                "fulfilled",
                "failed"
            ]
        );
    }

    #[test]
    fn only_pending_approved_and_failed_are_open() {
        assert_eq!(
            State::ALL
                .iter()
                .filter(|state| state.is_open())
                .copied()
                .collect::<Vec<_>>(),
            State::OPEN
        );
        assert!(!State::Denied.is_open());
    }

    #[test]
    fn terminal_states_are_the_end_of_the_flow() {
        for state in [
            State::Denied,
            State::Cancelled,
            State::Expired,
            State::Fulfilled,
        ] {
            assert!(state.is_terminal(), "{state}");
            assert!(!state.is_open(), "{state}");
        }
        for state in [State::Pending, State::Approved, State::Failed] {
            assert!(!state.is_terminal(), "{state}");
        }
    }

    #[test]
    fn target_kinds_round_trip() {
        assert_eq!(
            TargetKind::ALL
                .iter()
                .map(|kind| kind.as_str())
                .collect::<Vec<_>>(),
            ["movie", "show"]
        );
        for &kind in TargetKind::ALL {
            assert_eq!(TargetKind::parse(kind.as_str()), Some(kind));
            assert_eq!(kind.to_string(), kind.as_str());
        }
        assert_eq!(TargetKind::parse("episode"), None);
    }

    #[test]
    fn stored_forms_serialize_as_the_docs_write_them() {
        assert_eq!(
            serde_json::to_string(&State::Pending).unwrap(),
            "\"pending\""
        );
        assert_eq!(
            serde_json::to_string(&TargetKind::Show).unwrap(),
            "\"show\""
        );
    }
}
