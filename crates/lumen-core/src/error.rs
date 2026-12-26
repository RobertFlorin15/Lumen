use std::path::PathBuf;
use thiserror::Error;

/// Unified error type across all Lumen workspace crates.
#[derive(Debug, Error)]
pub enum LumenError {
    #[error("I/O error on '{path}': {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("unsupported image format: {0}")]
    UnsupportedFormat(String),

    #[error("decode failed: {0}")]
    Decode(String),

    #[error("operation cancelled")]
    Cancelled,

    #[error("trash operation failed: {0}")]
    Trash(String),

    #[error("desktop interop error: {0}")]
    Interop(String),

    #[error("invalid crop rectangle: {0}")]
    InvalidCrop(String),

    #[error("export failed: {0}")]
    Export(String),
}

impl LumenError {
    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}
