//! Opt-in observation of the external token an identity lookup authenticated with.

use std::sync::{Arc, Mutex};

use rover_auth::external_token::ExternalAccessToken;

/// Opt-in, short-lived capture for deliberate identity credential unmasking.
///
/// Use a fresh capture for each identity lookup, and read it with [`Self::take_for`], which
/// yields the token only for a successful lookup. It observes reads made by authentication,
/// never supplies credentials to it, and does not reread the file after the server has
/// answered.
/// Clones share one slot; never share a capture between overlapping lookups.
#[derive(Clone, Default)]
pub struct ExternalTokenCapture(Arc<Mutex<Option<ExternalAccessToken>>>);

impl std::fmt::Debug for ExternalTokenCapture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ExternalTokenCapture([REDACTED])")
    }
}

impl ExternalTokenCapture {
    /// Removes the last observed token if `result`, the lookup's outcome, is a success.
    ///
    /// Observing a source read does not prove the server accepted the token, so a failed
    /// lookup only clears the capture. On success, the token is the one that authenticated
    /// the final attempt. Stored-credential services do not populate the capture.
    pub fn take_for<T, E>(&self, result: &Result<T, E>) -> Option<ExternalAccessToken> {
        let token = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        result.is_ok().then_some(token).flatten()
    }

    pub(super) fn observe(&self, token: ExternalAccessToken) -> ExternalAccessToken {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(token.clone());
        token
    }
}
