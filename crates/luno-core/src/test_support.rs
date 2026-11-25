//! Test-only path helpers.
//!
//! The managed media binaries still ship with the Tauri shell
//! (`src-tauri/resources/bin`) until the shared-resources move in P1.6; tests
//! in `luno-core` resolve them relative to the repository root instead of the
//! old crate layout.

#![cfg(test)]

use std::path::{Path, PathBuf};

pub fn repo_root() -> PathBuf {
    let local = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    local.canonicalize().unwrap_or(local)
}

pub fn resources_bin() -> PathBuf {
    repo_root().join("src-tauri/resources/bin")
}

pub fn release_input_bin() -> PathBuf {
    repo_root().join("release-input/bin")
}
