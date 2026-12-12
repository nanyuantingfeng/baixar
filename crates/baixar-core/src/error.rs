use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Engine-neutral download failure categories aligned with Baixar's domain model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DownloadErrorCode {
    DlUnknown,
    DlNotFound,
    DlUnauthorized,
    DlNetworkError,
    DlTimeout,
    DlDiskFull,
    DlFileWriteError,
    DlPathTooLong,
    DlChecksumMismatch,
    DlTooManyRedirects,
    DlServerError,
    DlBtMetadataFailed,
    DlInvalidInput,
}

impl DownloadErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DlUnknown => "DL_UNKNOWN",
            Self::DlNotFound => "DL_NOT_FOUND",
            Self::DlUnauthorized => "DL_UNAUTHORIZED",
            Self::DlNetworkError => "DL_NETWORK_ERROR",
            Self::DlTimeout => "DL_TIMEOUT",
            Self::DlDiskFull => "DL_DISK_FULL",
            Self::DlFileWriteError => "DL_FILE_WRITE_ERROR",
            Self::DlPathTooLong => "DL_PATH_TOO_LONG",
            Self::DlChecksumMismatch => "DL_CHECKSUM_MISMATCH",
            Self::DlTooManyRedirects => "DL_TOO_MANY_REDIRECTS",
            Self::DlServerError => "DL_SERVER_ERROR",
            Self::DlBtMetadataFailed => "DL_BT_METADATA_FAILED",
            Self::DlInvalidInput => "DL_INVALID_INPUT",
        }
    }
}

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("task not found: {0}")]
    TaskNotFound(String),

    #[error("invalid task state: {0}")]
    InvalidState(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),

    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("bittorrent error: {0}")]
    BitTorrent(String),

    #[error("download failed ({code:?}): {message}")]
    Download {
        code: DownloadErrorCode,
        message: String,
    },
}

pub type CoreResult<T> = Result<T, CoreError>;
