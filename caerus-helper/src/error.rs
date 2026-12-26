// SPDX-License-Identifier: GPL-3.0-or-later
use caerus_core::Invalid;
use std::path::PathBuf;
use std::process::ExitStatus;
use std::{fmt, io};

#[derive(Debug)]
pub enum Error {
    Invalid(Invalid),
    /// Something went wrong with a file.
    File {
        path: PathBuf,
        source: io::Error,
    },
    /// A file is not as it has to be; the reason follows its path.
    Refused {
        path: PathBuf,
        reason: &'static str,
    },
    /// Like `Refused`, but the content is safe in another place.
    Saved {
        path: PathBuf,
        reason: &'static str,
        place: PathBuf,
    },
    /// The new file is in place, but not everything else is done.
    Unfinished {
        installed: PathBuf,
        problems: Vec<Error>,
    },
    /// Some files were published before this happened.
    Partial {
        published: Vec<PathBuf>,
        source: Box<Error>,
    },
    /// A repository was not added, and neither was its key.
    KeyTakenBack {
        source: Box<Error>,
        key: PathBuf,
    },
    /// A published file might not survive a power failure.
    Unsynced {
        folder: PathBuf,
        source: io::Error,
    },
    Start {
        program: String,
        source: io::Error,
    },
    /// What a program was for, and that it failed.
    Failed(&'static str),
    /// A reviewed transaction ended badly.
    Exited(ExitStatus),
    Io(io::Error),
}

impl Error {
    /// For use with `map_err`.
    pub fn file(path: impl Into<PathBuf>) -> impl FnOnce(io::Error) -> Self {
        let path = path.into();
        |source| Self::File { path, source }
    }

    pub fn refused(path: impl Into<PathBuf>, reason: &'static str) -> Self {
        let path = path.into();
        Self::Refused { path, reason }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(reason) => write!(f, "{reason}"),
            Self::File { path, source } => write!(f, "{}: {source}", path.display()),
            Self::Refused { path, reason } => write!(f, "{} {reason}", path.display()),
            Self::Saved {
                path,
                reason,
                place,
            } => write!(f, "{} {reason} {}", path.display(), place.display()),
            Self::Unfinished {
                installed,
                problems,
            } => {
                write!(f, "installed {}, but ", installed.display())?;
                write_list(f, problems.iter(), "; ")
            }
            Self::Partial { published, source } => {
                write!(f, "{source} (already changed: ")?;
                write_list(f, published.iter().map(|path| path.display()), ", ")?;
                f.write_str(")")
            }
            Self::KeyTakenBack { source, key } => {
                write!(f, "{source} (the key {} was not kept)", key.display())
            }
            Self::Unsynced { folder, source } => {
                let folder = folder.display();
                write!(f, "published, but syncing {folder} failed: {source}")
            }
            Self::Start { program, source } => write!(f, "cannot run {program}: {source}"),
            Self::Failed(what) => f.write_str(what),
            Self::Exited(status) => write!(
                f,
                "package manager exited with {status}; reload and review the remaining changes"
            ),
            Self::Io(source) => write!(f, "{source}"),
        }
    }
}

fn write_list<T: fmt::Display>(
    f: &mut fmt::Formatter<'_>,
    items: impl Iterator<Item = T>,
    separator: &str,
) -> fmt::Result {
    for (index, item) in items.enumerate() {
        let separator = if index > 0 { separator } else { "" };
        write!(f, "{separator}{item}")?;
    }
    Ok(())
}

impl std::error::Error for Error {}

impl From<Invalid> for Error {
    fn from(reason: Invalid) -> Self {
        Self::Invalid(reason)
    }
}

impl From<io::Error> for Error {
    fn from(source: io::Error) -> Self {
        Self::Io(source)
    }
}
