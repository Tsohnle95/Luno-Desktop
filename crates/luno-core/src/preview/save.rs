//! Manual promotion of an already-staged file into a physical playlist.
//!
//! The recommendation SAVE path does not use this: a saved recommendation is
//! produced by the download pipeline so it carries the embedded thumbnail,
//! metadata, and normalized audio (see `AppState::save_preview`). Staged
//! previews are disposable ADTS transcodes (`.aac`), never library material.
//! What remains here is the promotion primitive the gate-5 smoke harness and
//! its destination-safety tests exercise.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::download::promotion::{promote_output, CollisionPolicy, PromotionError, Validation};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistDestination {
    pub playlist_id: String,
    pub directory: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveReceipt {
    pub playlist_id: String,
    pub path: PathBuf,
    pub already_saved: bool,
}

#[derive(Debug)]
pub enum SaveError {
    MissingDestination,
    InvalidDestination,
    Promotion(PromotionError),
    Remux(String),
}
impl From<PromotionError> for SaveError {
    fn from(e: PromotionError) -> Self {
        Self::Promotion(e)
    }
}

/// Resolves the target file for a promotion, validating the destination and
/// the requested filename identically for the promotion path.
fn destination_target(
    destination: Option<&PlaylistDestination>,
    filename: &str,
) -> Result<(PlaylistDestination, PathBuf), SaveError> {
    let destination = destination.ok_or(SaveError::MissingDestination)?;
    if destination.playlist_id.trim().is_empty() || destination.directory.as_os_str().is_empty() {
        return Err(SaveError::InvalidDestination);
    }
    let filename_path = Path::new(filename);
    if filename.is_empty()
        || filename == "."
        || filename == ".."
        || filename_path.file_name().and_then(|name| name.to_str()) != Some(filename)
    {
        return Err(SaveError::InvalidDestination);
    }
    let directory = fs::symlink_metadata(&destination.directory).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            SaveError::InvalidDestination
        } else {
            SaveError::Promotion(PromotionError::Io(error))
        }
    })?;
    if directory.file_type().is_symlink() || !directory.is_dir() {
        return Err(SaveError::InvalidDestination);
    }
    let target = destination.directory.join(filename);
    if target.exists() {
        crate::download::promotion::validate_output(&target, Validation::audio())?;
        return Ok((destination.clone(), target));
    }
    Ok((destination.clone(), target))
}

fn promote_staged(staged: &Path, target: &Path, destination: &PlaylistDestination) -> Result<SaveReceipt, SaveError> {
    // Promotion consumes a temporary output, so copy first and let U30 own
    // validation, fsync, atomic rename, and partial cleanup.
    let partial = crate::download::promotion::stage_output(target).map_err(PromotionError::Io)?;
    if let Err(error) = fs::copy(staged, &partial) {
        let _ = fs::remove_file(&partial);
        return Err(SaveError::Promotion(PromotionError::Io(error)));
    }
    let receipt = promote_output(&partial, target, Validation::audio(), CollisionPolicy::Reject, None)?;
    Ok(SaveReceipt {
        playlist_id: destination.playlist_id.clone(),
        path: receipt.path,
        already_saved: false,
    })
}

/// Promotes a staged file exactly once per destination. The staged file is
/// retained so the temporary queue remains playable after saving.
pub fn promote_to_playlist(
    staged: impl AsRef<Path>,
    filename: &str,
    destination: Option<&PlaylistDestination>,
) -> Result<SaveReceipt, SaveError> {
    let _mutation_guard = crate::library::mutations::lock_library_file_mutations();
    let (destination, target) = destination_target(destination, filename)?;
    if target.exists() {
        return Ok(SaveReceipt {
            playlist_id: destination.playlist_id.clone(),
            path: target,
            already_saved: true,
        });
    }
    promote_staged(staged.as_ref(), &target, &destination)
}
