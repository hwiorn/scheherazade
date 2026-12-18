//! Typed failures a caller can match on (`err.downcast_ref::<MasonError>()`) instead of parsing messages.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum MasonError {
    /// The executable an installer shells out to (npm, python3 + venv, go, cargo) is not available.
    #[error("{package}: installing it needs {tool}, which was not found. {hint}")]
    MissingToolchain {
        package: String,
        tool: &'static str,
        hint: String,
    },
    /// The install ran past its time limit; the installer process was stopped and staging removed.
    #[error(
        "{package}: install did not finish within {secs}s and was stopped (raise SCHEHERAZADE_INSTALL_TIMEOUT_SECS to allow longer)"
    )]
    InstallTimeout { package: String, secs: u64 },
}
