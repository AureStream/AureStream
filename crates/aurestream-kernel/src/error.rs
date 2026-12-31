use std::error::Error;
use std::fmt;

use aurestream_model::StateError;

/// Category of error returned by kernel driver, registry, or supervisor operations.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash)]
pub enum KernelErrorKind {
    Config,
    Io,
    IllegalTransition,
    NotReady,
    UnsupportedNode,
    Integrity,
}

impl fmt::Display for KernelErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Config => "config",
            Self::Io => "io",
            Self::IllegalTransition => "illegal_transition",
            Self::NotReady => "not_ready",
            Self::UnsupportedNode => "unsupported_node",
            Self::Integrity => "integrity",
        };
        f.write_str(label)
    }
}

/// Structured error produced by `aurestream-kernel` APIs.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct KernelError {
    kind: KernelErrorKind,
    message: String,
}

impl KernelError {
    pub fn new(kind: KernelErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn config(message: impl Into<String>) -> Self {
        Self::new(KernelErrorKind::Config, message)
    }

    pub fn io(message: impl Into<String>) -> Self {
        Self::new(KernelErrorKind::Io, message)
    }

    pub fn illegal_transition(from: impl Into<String>, to: impl Into<String>) -> Self {
        let from = from.into();
        let to = to.into();
        Self::new(
            KernelErrorKind::IllegalTransition,
            format!("invalid engine state transition: {from} -> {to}"),
        )
    }

    pub fn not_ready(message: impl Into<String>) -> Self {
        Self::new(KernelErrorKind::NotReady, message)
    }

    pub fn unsupported_node(message: impl Into<String>) -> Self {
        Self::new(KernelErrorKind::UnsupportedNode, message)
    }

    pub fn integrity(message: impl Into<String>) -> Self {
        Self::new(KernelErrorKind::Integrity, message)
    }

    pub fn kind(&self) -> KernelErrorKind {
        self.kind
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for KernelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.kind, self.message)
    }
}

impl Error for KernelError {}

impl From<StateError> for KernelError {
    fn from(err: StateError) -> Self {
        Self::illegal_transition(err.from, err.to)
    }
}
