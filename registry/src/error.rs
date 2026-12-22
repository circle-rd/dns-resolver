use std::io;

#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    #[error("configuration: {0}")]
    Config(String),
    #[error("invalid {kind}: {reason}")]
    Invalid { kind: &'static str, reason: String },
    #[error("forbidden: {reason}")]
    Forbidden { reason: &'static str },
    #[error("unsupported: {reason}")]
    Unsupported { reason: &'static str },
    #[error("{service} unavailable: {detail}")]
    Upstream {
        service: &'static str,
        detail: String,
    },
    #[error("{what}: {source}")]
    Io {
        what: &'static str,
        #[source]
        source: io::Error,
    },
    #[error("state: {0}")]
    State(String),
    #[error("registry task stopped")]
    Stopped,
}

pub fn invalid(kind: &'static str, reason: impl Into<String>) -> RegistryError {
    RegistryError::Invalid {
        kind,
        reason: reason.into(),
    }
}
