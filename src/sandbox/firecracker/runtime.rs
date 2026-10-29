//! Firecracker runtime identity and selection.
//!
//! Captured VM state is bound to the executable that produced it. Snapshot and
//! paused metadata carry a build key and an executable SHA-256, never a path.
//! Paths come only from trusted configuration: a `runtimes` entry, or the
//! managed install whose executable is pinned by the bundled release.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};

use crate::cfg::{validate_firecracker_build_id, AppConfig};
pub use crate::types::FirecrackerRuntimeIdentity;

/// Lowercase 64-digit hex: the only form a digest is stored or compared in.
fn is_canonical_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// SHA-256 of the executable bytes. Only a non-empty, executable regular file qualifies.
fn executable_digest(path: &Path) -> Result<String> {
    let mut file = File::open(path)
        .with_context(|| format!("Firecracker executable unavailable at {}", path.display()))?;
    let metadata = file.metadata().context("stat Firecracker executable")?;
    ensure!(
        metadata.is_file() && metadata.len() > 0,
        "Firecracker executable {} is not a nonempty regular file",
        path.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            metadata.permissions().mode() & 0o111 != 0,
            "Firecracker executable {} is not executable",
            path.display()
        );
    }
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .context("read Firecracker executable")?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    Ok(hex::encode(hash.finalize()))
}

impl FirecrackerRuntimeIdentity {
    /// Hash `binary` and require it to be exactly this identity.
    pub(crate) fn verify(&self, binary: &Path) -> Result<()> {
        validate_firecracker_build_id(&self.build_id)?;
        ensure!(
            is_canonical_sha256(&self.sha256),
            "Firecracker runtime '{}' records a non-canonical SHA-256",
            self.build_id
        );
        let actual = executable_digest(binary)?;
        ensure!(
            actual == self.sha256,
            "Firecracker runtime '{}' executable digest is {actual}, expected {}; install the exact captured build, never convert its VM state",
            self.build_id,
            self.sha256
        );
        Ok(())
    }

    /// Check the image the spawned process actually runs, closing the window
    /// between path validation and exec.
    pub(crate) fn verify_process(&self, pid: nix::unistd::Pid) -> Result<()> {
        self.verify(Path::new(&format!("/proc/{pid}/exe")))
            .context("spawned Firecracker executable does not match the pinned runtime")
    }
}

/// Choose the executable for a fresh or resumed launch.
///
/// `pinned` is the identity recorded with the VM state, if any. Without one, a
/// restore must use the explicitly configured legacy build, and a fresh launch
/// uses the configured default. The chosen executable is hashed and must match
/// its registry or bundled pin, and `pinned` when present.
pub(crate) fn resolve(
    config: &AppConfig,
    pinned: Option<&FirecrackerRuntimeIdentity>,
    restoring: bool,
) -> Result<(PathBuf, FirecrackerRuntimeIdentity)> {
    // The default build is only consulted when nothing pins the launch, so an
    // invalid default cannot block a restore of a registered build.
    let build_id = match pinned {
        Some(identity) => {
            ensure!(
                is_canonical_sha256(&identity.sha256),
                "Firecracker runtime '{}' records a non-canonical SHA-256",
                identity.build_id
            );
            identity.build_id.as_str()
        }
        None if restoring => config
            .firecracker
            .legacy_runtime_id
            .as_deref()
            .context("snapshot predates Firecracker runtime provenance; configure firecracker.legacy_runtime_id and its runtimes entry with the verified original executable SHA-256 before resuming; no automatic migration is supported")?,
        None => config.resolved_firecracker_runtime_id()?,
    };
    validate_firecracker_build_id(build_id)?;

    let legacy = pinned.is_none() && restoring;
    let entry = config
        .firecracker
        .runtimes
        .as_ref()
        .and_then(|entries| entries.get(build_id));
    let (path, expected) = match entry {
        Some(entry) => (entry.binary_path.clone(), Some(entry.sha256.clone())),
        None if legacy => bail!(
            "legacy Firecracker runtime '{build_id}' is not configured; add firecracker.runtimes.{build_id} with its binary_path and the original executable's sha256 before resuming"
        ),
        None => {
            let default_id = config.resolved_firecracker_runtime_id()?;
            ensure!(
                build_id == default_id,
                "Firecracker runtime '{build_id}' is not configured; add firecracker.runtimes.{build_id} with binary_path and sha256 before resuming"
            );
            default_build(config, build_id)?
        }
    };

    let path = std::fs::canonicalize(&path).with_context(|| {
        format!(
            "Firecracker runtime '{build_id}' unavailable at {}; install the pinned build before resuming",
            path.display()
        )
    })?;
    let identity = FirecrackerRuntimeIdentity {
        build_id: build_id.to_owned(),
        sha256: executable_digest(&path)?,
    };
    if let Some(expected) = expected.as_deref() {
        ensure!(
            identity.sha256 == expected,
            "configured Firecracker runtime '{build_id}' SHA-256 mismatch: executable is {}, configured {expected}",
            identity.sha256
        );
    }
    if let Some(pinned) = pinned {
        ensure!(
            identity == *pinned,
            "Firecracker runtime '{build_id}' differs from the captured executable; install the exact captured build before loading VM state"
        );
    }
    Ok((path, identity))
}

/// The configured default build when no registry entry names it. A custom
/// `binary_path` is never trusted without its entry. The managed install is
/// pinned only by the bundled release digest, and only for the bundled version.
fn default_build(config: &AppConfig, build_id: &str) -> Result<(PathBuf, Option<String>)> {
    ensure!(
        config.firecracker.binary_path.is_none(),
        "custom firecracker.binary_path requires firecracker.runtimes.{build_id} with its sha256; an unpinned executable is never trusted"
    );
    let bundled = config.bundled_firecracker_version();
    let install = config.firecracker.version.as_deref().unwrap_or(bundled);
    ensure!(
        build_id == install,
        "managed Firecracker runtime '{build_id}' does not match its install version '{install}'"
    );
    ensure!(
        install == bundled,
        "managed Firecracker {install} has no executable pin; add firecracker.runtimes.{install} with binary_path and sha256"
    );
    Ok((
        config.resolved_firecracker_binary_path(),
        Some(config.bundled_firecracker_executable_sha256()?),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cfg::{normalize_firecracker_sha256, FirecrackerRuntimeConfig};
    use std::collections::HashMap;

    fn executable(path: &Path, content: &[u8]) -> Result<()> {
        std::fs::write(path, content)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
        }
        Ok(())
    }

    fn registered(
        entries: Vec<(&str, PathBuf, String)>,
    ) -> HashMap<String, FirecrackerRuntimeConfig> {
        entries
            .into_iter()
            .map(|(id, binary_path, sha256)| {
                (
                    id.to_owned(),
                    FirecrackerRuntimeConfig {
                        binary_path,
                        sha256,
                    },
                )
            })
            .collect()
    }

    #[test]
    fn captured_build_resolves_from_registry_after_default_changes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let old = dir.path().join("old");
        let new = dir.path().join("new");
        executable(&old, b"old patched executable")?;
        executable(&new, b"new patched executable")?;
        let old_sha = executable_digest(&old)?;
        let new_sha = executable_digest(&new)?;

        let mut config = AppConfig::default();
        config.firecracker.binary_path = Some(old.clone());
        config.firecracker.runtime_id = Some("old-build".into());
        config.firecracker.runtimes = Some(registered(vec![(
            "old-build",
            old.clone(),
            old_sha.clone(),
        )]));
        let (_, captured) = resolve(&config, None, false)?;
        let persisted: FirecrackerRuntimeIdentity =
            serde_json::from_slice(&serde_json::to_vec(&captured)?)?;

        // The default moves to the new build; the captured one still resolves to its own bytes.
        config.firecracker.binary_path = Some(new.clone());
        config.firecracker.runtime_id = Some("new-build".into());
        config.firecracker.runtimes = Some(registered(vec![
            ("old-build", old.clone(), old_sha),
            ("new-build", new, new_sha),
        ]));
        let (binary, resolved) = resolve(&config, Some(&persisted), true)?;
        assert_eq!(binary, std::fs::canonicalize(&old)?);
        assert_eq!(resolved, captured);

        // A missing registered executable fails before any VM state loads.
        std::fs::remove_file(&old)?;
        assert!(resolve(&config, Some(&persisted), true).is_err());
        Ok(())
    }

    #[test]
    fn legacy_restore_requires_explicit_registered_provenance() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let binary = dir.path().join("custom");
        executable(&binary, b"original")?;
        let sha = executable_digest(&binary)?;
        let mut config = AppConfig::default();
        config.firecracker.binary_path = Some(binary.clone());
        config.firecracker.runtime_id = Some("custom-build".into());
        config.firecracker.runtimes = Some(registered(vec![(
            "custom-build",
            binary.clone(),
            sha.clone(),
        )]));

        // Without legacy provenance a restore is refused, never inferred from the default.
        let error = resolve(&config, None, true).unwrap_err().to_string();
        assert!(
            error.contains("predates Firecracker runtime provenance"),
            "{error}"
        );

        // A configured legacy key without a registry entry is refused by name.
        config.firecracker.legacy_runtime_id = Some("unregistered-build".into());
        let error = resolve(&config, None, true).unwrap_err().to_string();
        assert!(
            error.contains("unregistered-build") && error.contains("is not configured"),
            "{error}"
        );

        // A registered legacy key resolves to the pinned bytes.
        config.firecracker.legacy_runtime_id = Some("custom-build".into());
        let (_, identity) = resolve(&config, None, true)?;
        assert_eq!(identity.sha256, sha);

        // Different bytes under the same registry entry are refused before load.
        executable(&binary, b"different executable with the same version")?;
        let error = resolve(&config, Some(&identity), true)
            .unwrap_err()
            .to_string();
        assert!(error.contains("SHA-256 mismatch"), "{error}");
        Ok(())
    }

    #[test]
    fn unregistered_custom_executable_is_never_trusted() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let binary = dir.path().join("custom");
        executable(&binary, b"custom")?;
        let mut config = AppConfig::default();
        config.firecracker.binary_path = Some(binary);
        config.firecracker.runtime_id = Some("custom-build".into());
        let error = resolve(&config, None, false).unwrap_err().to_string();
        assert!(
            error.contains("requires firecracker.runtimes.custom-build"),
            "{error}"
        );
        Ok(())
    }

    #[test]
    fn invalid_default_does_not_block_a_registered_restore() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let old = dir.path().join("old");
        executable(&old, b"old")?;
        let sha = executable_digest(&old)?;
        let mut config = AppConfig::default();
        config.firecracker.runtime_id = Some("bad id with spaces".into());
        config.firecracker.runtimes =
            Some(registered(vec![("old-build", old.clone(), sha.clone())]));
        let identity = FirecrackerRuntimeIdentity {
            build_id: "old-build".into(),
            sha256: sha,
        };
        let (binary, resolved) = resolve(&config, Some(&identity), true)?;
        assert_eq!(binary, std::fs::canonicalize(&old)?);
        assert_eq!(resolved, identity);
        Ok(())
    }

    #[test]
    fn persisted_metadata_cannot_select_paths_or_unregistered_builds() {
        let config = AppConfig::default();
        for build_id in ["../old", "/bin/sh", "old/../../sh", "unknown-build"] {
            let identity = FirecrackerRuntimeIdentity {
                build_id: build_id.into(),
                sha256: "0".repeat(64),
            };
            assert!(
                resolve(&config, Some(&identity), true).is_err(),
                "{build_id} must not resolve"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn non_executable_registered_binary_is_refused() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir()?;
        let binary = dir.path().join("runtime");
        executable(&binary, b"runtime")?;
        let sha = executable_digest(&binary)?;
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o644))?;
        let mut config = AppConfig::default();
        config.firecracker.runtimes =
            Some(registered(vec![("runtime-build", binary, sha.clone())]));
        let identity = FirecrackerRuntimeIdentity {
            build_id: "runtime-build".into(),
            sha256: sha,
        };
        let error = resolve(&config, Some(&identity), true)
            .unwrap_err()
            .to_string();
        assert!(error.contains("is not executable"), "{error}");
        Ok(())
    }

    #[test]
    fn registry_digests_and_build_keys_are_canonical() -> Result<()> {
        let upper = "AB".repeat(32);
        assert_eq!(
            normalize_firecracker_sha256(&format!("  {upper}\n"))?,
            "ab".repeat(32)
        );
        assert!(normalize_firecracker_sha256(&"a".repeat(63)).is_err());
        assert!(normalize_firecracker_sha256(&format!("{}g", "a".repeat(63))).is_err());
        assert!(validate_firecracker_build_id("v1.17.0-preloop.1").is_ok());
        assert!(validate_firecracker_build_id("..").is_err());
        assert!(validate_firecracker_build_id("a b").is_err());
        assert!(validate_firecracker_build_id(&"a".repeat(129)).is_err());
        Ok(())
    }
}
