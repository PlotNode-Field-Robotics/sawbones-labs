//! Off Linux: every open fails with [`OpenError::Unsupported`]. The types
//! exist so code that names them still compiles; no value of them can be
//! made.

use std::convert::Infallible;
use std::io;
use std::path::Path;
use std::time::Duration;

use sawbones_reading::{Ident, WorldText};

use crate::{OpenError, SerialSettings};

/// Never constructed off Linux.
#[derive(Debug)]
pub(crate) struct Tty {
    never: Infallible,
}

impl Tty {
    pub(crate) fn open(
        _path: &Path,
        _settings: &SerialSettings,
        _write: bool,
    ) -> Result<Self, OpenError> {
        Err(OpenError::Unsupported)
    }

    pub(crate) fn settings(&self) -> SerialSettings {
        match self.never {}
    }

    pub(crate) fn applied_baud(&self) -> u32 {
        match self.never {}
    }

    pub(crate) fn endpoint(&self) -> &str {
        match self.never {}
    }

    pub(crate) fn set_label(&mut self, _label: &Ident) {
        match self.never {}
    }

    pub(crate) fn device(&self) -> &str {
        match self.never {}
    }

    pub(crate) fn opened_as(&self) -> &WorldText {
        match self.never {}
    }

    pub(crate) fn read(&self, _buf: &mut [u8], _timeout: Duration) -> io::Result<usize> {
        match self.never {}
    }

    pub(crate) fn write_all(&self, _bytes: &[u8], _timeout: Duration) -> io::Result<()> {
        match self.never {}
    }
}
