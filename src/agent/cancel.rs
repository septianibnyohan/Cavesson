//! Shareable cancellation handle for the active run/episode.

use std::sync::Arc;
use tokio_util::sync::CancellationToken;

// ---------------------------------------------------------------------------
// Cancellation handle
// ---------------------------------------------------------------------------

/// Shareable handle to the cancellation token of the *current* run/episode.
///
/// One-shot runs use a single token for the whole process. Interactive chat
/// swaps in a fresh token per episode while signal handlers keep a clone of
/// this handle, so Ctrl+C only cancels the active episode instead of killing
/// the REPL.
#[derive(Clone, Debug)]
pub struct CancelHandle {
    inner: Arc<std::sync::Mutex<CancellationToken>>,
}

impl CancelHandle {
    pub fn new(token: CancellationToken) -> Self {
        Self {
            inner: Arc::new(std::sync::Mutex::new(token)),
        }
    }

    /// Current token (cloned; cancelling the clone cancels the active episode).
    pub fn current(&self) -> CancellationToken {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Install a fresh token for the next episode. Returns it for convenience.
    pub fn reset(&self) -> CancellationToken {
        let token = CancellationToken::new();
        *self.inner.lock().unwrap_or_else(|e| e.into_inner()) = token.clone();
        token
    }

    /// Cancel whatever is currently running.
    pub fn cancel(&self) {
        self.current().cancel();
    }

    pub fn is_cancelled(&self) -> bool {
        self.current().is_cancelled()
    }
}

