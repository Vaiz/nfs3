use std::path::Path;
use std::{fs, io};

use super::symbols_cache::{CandidatePath, ResolvedPath};

#[derive(Debug)]
pub(super) enum PathCheckError {
    NotDirectory,
    AncestorNotDirectory,
    Io(io::Error),
}

impl From<io::Error> for PathCheckError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Checks a directory handle, following symlinks only at the configured export root.
pub(super) fn verify_real_dir_blocking(dir: &ResolvedPath) -> Result<(), PathCheckError> {
    verify_parent_dir_blocking(dir.ancestors_below_root())?;
    verify_directory(dir.path(), dir.is_export_root())
}

/// Checks a cold lookup's directory argument separately from its ancestors.
pub(super) fn verify_candidate_parent_blocking(
    candidate: &CandidatePath,
) -> Result<(), PathCheckError> {
    let mut ancestors = candidate.ancestors_below_root();
    let dir = ancestors.next_back();
    verify_parent_dir_blocking(ancestors)?;
    dir.map_or_else(
        || {
            verify_directory(
                candidate.path().parent().expect("candidate has a parent"),
                true,
            )
        },
        |dir| verify_directory(dir, false),
    )
}

fn verify_directory(path: &Path, follow_root: bool) -> Result<(), PathCheckError> {
    let metadata = if follow_root {
        fs::metadata(path)
    } else {
        fs::symlink_metadata(path)
    }
    .map_err(PathCheckError::Io)?;
    if metadata.is_dir() {
        Ok(())
    } else {
        Err(PathCheckError::NotDirectory)
    }
}

/// Checks ancestors in top-down order, stopping before traversing a symlink.
pub(super) fn verify_parent_dir_blocking<'a>(
    ancestors: impl IntoIterator<Item = &'a Path>,
) -> Result<(), PathCheckError> {
    for path in ancestors {
        if !fs::symlink_metadata(path)
            .map_err(PathCheckError::Io)?
            .is_dir()
        {
            return Err(PathCheckError::AncestorNotDirectory);
        }
    }
    Ok(())
}
