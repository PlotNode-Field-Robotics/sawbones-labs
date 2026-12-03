//! Errors. Display strings are fixed text: anything a tool printed is carried
//! as [`WorldText`] in a field and never formatted into a message.

use sawbones_instrument::InstrumentError;
use sawbones_reading::WorldText;
use thiserror::Error;

use crate::consent::ConsentError;
use crate::runner::{Exit, RunError};

/// Most bytes of tool output kept in an error or an observation payload.
pub const HEAD_BYTES: usize = 256;

/// Why a check produced no result.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum CheckError {
    /// The runner could not run the tool.
    #[error("the tool could not be run: {0}")]
    Run(RunError),
    /// The tool ran and failed in a way that is not a typed outcome.
    #[error("the tool failed")]
    ToolFailed {
        /// How it ended.
        exit: Exit,
        /// The head of its stderr.
        stderr: WorldText,
    },
    /// The tool's output was not in the expected shape.
    #[error("the tool's output could not be parsed")]
    Malformed(WorldText),
    /// A consent did not cover the command. Nothing was run.
    #[error("not run: {0}")]
    NotConsented(ConsentError),
    /// Reading a kernel attribute failed.
    #[error("a kernel attribute could not be read")]
    Sysfs(InstrumentError),
}

impl CheckError {
    pub(crate) fn malformed(raw: &[u8]) -> Self {
        CheckError::Malformed(WorldText::from_bytes_lossy(raw, HEAD_BYTES))
    }
}

impl From<RunError> for CheckError {
    fn from(e: RunError) -> Self {
        CheckError::Run(e)
    }
}

impl From<ConsentError> for CheckError {
    fn from(e: ConsentError) -> Self {
        CheckError::NotConsented(e)
    }
}

impl From<CheckError> for InstrumentError {
    fn from(e: CheckError) -> Self {
        match e {
            CheckError::NotConsented(c) => c.into(),
            CheckError::Run(RunError::NotAllowed(_)) => {
                InstrumentError::Unsupported("the tool is not allowed on this host")
            }
            CheckError::Run(RunError::Spawn {
                kind: std::io::ErrorKind::NotFound,
                ..
            }) => InstrumentError::Absent("tool binary".to_owned()),
            CheckError::Run(other) => InstrumentError::Io(other.to_string()),
            CheckError::ToolFailed {
                exit: Exit::DeadlineExceeded,
                ..
            } => InstrumentError::Timeout { waited_ms: 0 },
            CheckError::ToolFailed { stderr, .. } => InstrumentError::Rejected(stderr),
            CheckError::Malformed(w) => InstrumentError::Malformed(w),
            CheckError::Sysfs(e) => e,
        }
    }
}
