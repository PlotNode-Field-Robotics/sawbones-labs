//! The seam between this crate and a Bluetooth stack.

use std::collections::VecDeque;

use sawbones_instrument::InstrumentError;

use crate::Uuid128;

/// Reads GATT characteristics from one already-connected device.
///
/// This is the only thing a Bluetooth backend has to provide, and it has no
/// write method: the reader cannot change anything on the iron.
///
/// A backend must return the whole value. The Pinecil honours read offsets,
/// so a value longer than the ATT MTU minus one (22 bytes by default) needs
/// a long read; the 56-byte bulk payload does. A clipped value is reported
/// by the decoder as too short, not silently accepted.
///
/// Map failures onto [`InstrumentError`]: no device or no connection is
/// `Absent`, no answer in time is `Timeout`, a stack error is `Io`, and an
/// ATT error such as read-not-permitted is `Rejected`.
pub trait GattSource {
    /// Reads one characteristic's current value.
    fn read(&mut self, characteristic: Uuid128) -> Result<Vec<u8>, InstrumentError>;
}

/// A [`GattSource`] that follows a script, for tests. Each step names the
/// characteristic the reader must ask for next. Asking for anything else, or
/// reading after the script has run out, is an error, and every request is
/// recorded.
#[derive(Debug, Clone, Default)]
pub struct ScriptedGatt {
    steps: VecDeque<(Uuid128, Result<Vec<u8>, InstrumentError>)>,
    requested: Vec<Uuid128>,
}

impl ScriptedGatt {
    /// An empty script.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a step: the next read must be for `characteristic` and answers
    /// with `outcome`.
    pub fn push(
        &mut self,
        characteristic: Uuid128,
        outcome: Result<Vec<u8>, InstrumentError>,
    ) -> &mut Self {
        self.steps.push_back((characteristic, outcome));
        self
    }

    /// Every characteristic the reader asked for, in order.
    pub fn requested(&self) -> &[Uuid128] {
        &self.requested
    }

    /// Whether every step was consumed.
    pub fn is_finished(&self) -> bool {
        self.steps.is_empty()
    }
}

impl GattSource for ScriptedGatt {
    fn read(&mut self, characteristic: Uuid128) -> Result<Vec<u8>, InstrumentError> {
        self.requested.push(characteristic);
        match self.steps.pop_front() {
            Some((want, outcome)) if want == characteristic => outcome,
            Some(step) => {
                self.steps.push_front(step);
                Err(InstrumentError::Io(
                    "unscripted characteristic requested".to_owned(),
                ))
            }
            None => Err(InstrumentError::Timeout { waited_ms: 0 }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CHAR_BUILD, CHAR_DEVICE_ID};

    #[test]
    fn steps_play_in_order_and_requests_are_recorded() {
        let mut g = ScriptedGatt::new();
        g.push(CHAR_BUILD, Ok(b"x".to_vec())).push(
            CHAR_DEVICE_ID,
            Err(InstrumentError::Timeout { waited_ms: 5 }),
        );
        assert_eq!(g.read(CHAR_BUILD), Ok(b"x".to_vec()));
        assert!(!g.is_finished());
        assert_eq!(
            g.read(CHAR_DEVICE_ID),
            Err(InstrumentError::Timeout { waited_ms: 5 })
        );
        assert!(g.is_finished());
        assert_eq!(g.requested(), &[CHAR_BUILD, CHAR_DEVICE_ID]);
    }

    #[test]
    fn a_wrong_characteristic_is_an_error_and_keeps_the_step() {
        let mut g = ScriptedGatt::new();
        g.push(CHAR_BUILD, Ok(vec![1]));
        assert!(matches!(
            g.read(CHAR_DEVICE_ID),
            Err(InstrumentError::Io(_))
        ));
        assert!(!g.is_finished());
        assert_eq!(g.read(CHAR_BUILD), Ok(vec![1]));
    }

    #[test]
    fn an_exhausted_script_times_out() {
        let mut g = ScriptedGatt::new();
        assert_eq!(
            g.read(CHAR_BUILD),
            Err(InstrumentError::Timeout { waited_ms: 0 })
        );
    }
}
