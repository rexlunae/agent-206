//! Structured errors for the document viewers extension. Converted to
//! [`GuestError`] only at the ABI export boundary.
#![forbid(unsafe_code)]

use a206_extension_sdk::{GuestError, HostFailure};

#[derive(Debug, thiserror::Error)]
pub enum ViewerError {
    /// An argument that did not match its declared type.
    #[error(transparent)]
    Argument(GuestError),
    #[error("`{0}` is required")]
    Missing(&'static str),
    #[error("`{name}` must be between {min} and {max}")]
    OutOfRange {
        name: &'static str,
        min: i64,
        max: i64,
    },
    #[error(
        "invalid delimiter `{0}`: provide a single ASCII character other than quote or newline, or \"tab\""
    )]
    InvalidDelimiter(String),
    #[error("invalid table cursor: {0}")]
    InvalidCursor(String),
    #[error("`{0}` is not valid UTF-8 text")]
    NotText(String),
    #[error("`{path}` is {size} bytes; the viewer limit is {limit} bytes")]
    TooLarge {
        path: String,
        size: usize,
        limit: usize,
    },
    #[error("`{path}` is not a valid Jupyter notebook JSON document")]
    InvalidNotebookJson {
        path: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("`{path}` is not a valid Jupyter notebook: {reason}")]
    InvalidNotebook { path: String, reason: String },
    #[error("`{path}` is malformed CSV/TSV at row {row}: {reason}")]
    InvalidTable {
        path: String,
        row: usize,
        reason: String,
    },
    #[error("`{path}` is not a valid PDF document: {reason}")]
    InvalidPdf { path: String, reason: String },
    /// A host call failed or was denied; preserves its typed host error code.
    #[error(transparent)]
    Host(#[from] HostFailure),
}

impl ViewerError {
    pub fn code(&self) -> &str {
        match self {
            Self::Argument(error) => &error.code,
            Self::Missing(_)
            | Self::OutOfRange { .. }
            | Self::InvalidDelimiter(_)
            | Self::InvalidCursor(_) => "invalid_argument",
            Self::NotText(_) => "not_text",
            Self::TooLarge { .. } => "too_large",
            Self::InvalidNotebookJson { .. } | Self::InvalidNotebook { .. } => "invalid_notebook",
            Self::InvalidTable { .. } => "invalid_table",
            Self::InvalidPdf { .. } => "invalid_pdf",
            Self::Host(failure) => failure.code.as_str(),
        }
    }
}

impl From<ViewerError> for GuestError {
    fn from(error: ViewerError) -> Self {
        match error {
            ViewerError::Argument(error) => error,
            ViewerError::Host(failure) => failure.into(),
            other => GuestError::new(other.code(), other.to_string()),
        }
    }
}
