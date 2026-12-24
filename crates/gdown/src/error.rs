//! Defines errors returned by download, parsing, and extraction operations.

use std::path::PathBuf;

use thiserror::Error;

/// An error produced by the `gdown` library.
#[derive(Error, Debug)]
pub enum Error {
    /// A Google Drive response did not expose a usable file download URL.
    #[error("{0}")]
    FileUrlRetrieval(String),

    /// Some entries of a folder could not be downloaded, while all others were.
    #[error("could not download {}", list_paths(failed))]
    Incomplete {
        /// What is missing from the local folder.
        failed: Vec<FailedDownload>,
    },

    /// Caller-provided options or identifiers are inconsistent or unsupported.
    #[error("{0}")]
    InvalidInput(String),

    /// Google Drive metadata or an HTTP header could not be interpreted.
    #[error("{0}")]
    Parse(String),

    /// Something already exists where a file with a remote name would go.
    #[error(
        "{path} already exists; remove it, choose another output with -O, \
         or keep existing files with --continue"
    )]
    AlreadyExists {
        /// Local path that the download would have replaced.
        path: PathBuf,
    },

    /// An archive format is unsupported or its contents could not be extracted.
    #[error("{0}")]
    Extract(String),

    /// An HTTP client, request, or response-body operation failed.
    #[error(transparent)]
    Http(#[from] reqwest::Error),

    /// A local filesystem or asynchronous I/O operation failed.
    #[error(transparent)]
    Io(#[from] std::io::Error),

    /// A URL required by a download operation was malformed.
    #[error(transparent)]
    UrlParse(#[from] url::ParseError),
}

/// A file or folder that a folder download is missing.
#[derive(Debug)]
pub struct FailedDownload {
    /// Local path that the entry would have.
    pub path: PathBuf,
    /// Why the entry could not be downloaded.
    pub error: Error,
}

fn list_paths(failed: &[FailedDownload]) -> String {
    let paths: Vec<String> = failed
        .iter()
        .map(|failed| failed.path.display().to_string())
        .collect();
    paths.join(", ")
}

/// A result whose error type is [`enum@Error`].
pub type Result<T> = std::result::Result<T, Error>;
