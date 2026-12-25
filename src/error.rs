//! What can go wrong, in words for the user.

use std::io;
use std::path::PathBuf;

use crate::text::{one_line, quote};

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("cannot run git: {0}. Install git 2.31 or newer and put it on the PATH")]
    NoGit(io::Error),
    #[error("git {found} is too old, 2.31 or newer is needed")]
    OldGit { found: String },
    #[error("git {command} failed: {message}")]
    Git { command: String, message: String },
    #[error("git {command} gave an answer that cannot be read")]
    Answer { command: String },
    #[error("{}: {source}", quote(path))]
    File { path: PathBuf, source: io::Error },
    #[error("{} is not inside a git repository and contains none", quote(.0))]
    NoRepository(PathBuf),
    #[error("{0}")]
    Refused(String),
    #[error("stopped")]
    Stopped,
}

pub(crate) type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub(crate) fn file(path: impl Into<PathBuf>) -> impl FnOnce(io::Error) -> Self {
        let path = path.into();
        move |source| Self::File { path, source }
    }

    pub(crate) fn git(command: &str, stderr: &[u8], status: std::process::ExitStatus) -> Self {
        let text = String::from_utf8_lossy(stderr);
        let mut message = one_line(text.trim());
        if message.is_empty() {
            message = status.to_string();
        }
        Self::Git {
            command: command.to_owned(),
            message,
        }
    }
}
