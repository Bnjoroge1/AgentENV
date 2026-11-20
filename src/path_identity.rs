//! Filesystem path identities for containment checks.
//!
//! A lexical prefix comparison misses `..`, symlinks, and aliases such as
//! `/var/run` -> `/run`. Comparing canonical identities closes those gaps, and
//! resolving through the nearest existing ancestor keeps paths that do not
//! exist yet comparable on hosts that lack them.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use overlaybd::config::lexically_normalize_path;

pub(crate) fn stable_path_identity(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let absolute = lexically_normalize_path(&absolute);
    canonicalize_nearest_existing_parent(&absolute)
}

/// True when `path` is `parent` or lives under it, compared on stable identities
/// (lexical normalization + nearest-existing-parent canonicalization) so it is
/// robust to `..`, symlinks, and not-yet-existing leaves.
pub(crate) fn path_is_inside(path: &Path, parent: &Path) -> bool {
    stable_path_identity(path).starts_with(stable_path_identity(parent))
}

fn canonicalize_nearest_existing_parent(path: &Path) -> PathBuf {
    let mut suffix = Vec::<OsString>::new();
    let mut cursor = path;
    loop {
        if let Ok(mut base) = std::fs::canonicalize(cursor) {
            for component in suffix.iter().rev() {
                base.push(component);
            }
            return base;
        }
        if let Some(name) = cursor.file_name() {
            suffix.push(name.to_os_string());
        }
        let Some(parent) = cursor.parent().filter(|parent| *parent != cursor) else {
            return path.to_path_buf();
        };
        cursor = parent;
    }
}
