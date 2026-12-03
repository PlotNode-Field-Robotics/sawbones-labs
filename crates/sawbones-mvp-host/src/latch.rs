//! The host's taint latch (S.C.R.U.B. for the bench MVP).
//!
//! The bench MVP has no actions, so nothing waits on this latch today. It is
//! kept so every result says, in the same host line `sawbones-mcp` writes,
//! whether outside content has reached the agent, and so the first action
//! added later inherits a latch that is already tripped. It starts tripped
//! (by the host's start) and nothing in the bench MVP clears it: there is no
//! arm cycle and no lease.

use sawbones_mcp::{origin_name, Latch};
use sawbones_supervisor::Origin;

/// What tripped the latch last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tripped {
    /// The host started. Nothing has cleared it since.
    HostStart,
    /// Outside content of this origin entered a result in this turn.
    Input {
        /// Where the content came from.
        origin: Origin,
        /// The turn (one `tools/call`) it entered, counted from 1.
        turn: u64,
    },
}

/// The host's latch.
#[derive(Debug, Clone)]
pub struct HostLatch {
    tripped: Tripped,
    turns: u64,
    open: Option<u64>,
}

impl Default for HostLatch {
    fn default() -> Self {
        Self::new()
    }
}

impl HostLatch {
    /// A latch tripped by the host's start, with no turn open.
    #[must_use]
    pub const fn new() -> Self {
        HostLatch {
            tripped: Tripped::HostStart,
            turns: 0,
            open: None,
        }
    }

    /// Opens a turn and returns its number.
    pub fn begin_turn(&mut self) -> u64 {
        self.turns = self.turns.saturating_add(1);
        self.open = Some(self.turns);
        self.turns
    }

    /// Closes the open turn.
    pub fn end_turn(&mut self) {
        self.open = None;
    }

    /// The open turn, if any.
    #[must_use]
    pub const fn open_turn(&self) -> Option<u64> {
        self.open
    }

    /// What tripped it last.
    #[must_use]
    pub const fn tripped(&self) -> Tripped {
        self.tripped
    }
}

impl Latch for HostLatch {
    fn taint(&mut self, origin: Origin) {
        self.tripped = Tripped::Input {
            origin,
            turn: self.open.unwrap_or(0),
        };
    }

    fn latch_line(&self) -> String {
        let by = match self.tripped {
            Tripped::HostStart => "host start".to_owned(),
            Tripped::Input { origin, turn } => format!("{} in turn {turn}", origin_name(origin)),
        };
        format!(
            "latch: tripped by {by}; the bench MVP has no actions, so nothing waits on it, and nothing here clears it"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_tripped_and_names_the_turn_that_tripped_it() {
        let mut l = HostLatch::new();
        assert_eq!(l.tripped(), Tripped::HostStart);
        assert!(l.latch_line().starts_with("latch: tripped by host start;"));
        assert_eq!(l.begin_turn(), 1);
        assert_eq!(l.open_turn(), Some(1));
        l.end_turn();
        assert_eq!(l.begin_turn(), 2);
        l.taint(Origin::Device);
        assert_eq!(
            l.tripped(),
            Tripped::Input {
                origin: Origin::Device,
                turn: 2
            }
        );
        assert!(l
            .latch_line()
            .starts_with("latch: tripped by device input in turn 2;"));
        l.end_turn();
        assert_eq!(l.open_turn(), None);
        // A later turn without outside content leaves the record as it was.
        l.begin_turn();
        l.end_turn();
        assert!(l.latch_line().contains("in turn 2"));
    }
}
