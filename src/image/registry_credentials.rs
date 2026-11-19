//! Docker credential resolution shared by registry clients.
//!
//! Lives in `src/image` (not `src/snapshot`) so both the OCI import path and
//! the snapshot image-export ACR client can resolve the runtime user's
//! registry credentials without a module dependency cycle.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use anyhow::{Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use serde::Deserialize;
use url::Url;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DockerRegistryCredentials {
    pub(crate) username: String,
    pub(crate) password: String,
}

#[derive(Debug, Deserialize)]
struct DockerCredentialHelperOutput {
    #[serde(rename = "Username", alias = "username")]
    username: String,
    #[serde(rename = "Secret", alias = "secret")]
    secret: String,
}

/// Resolve `registry` credentials from the runtime user's Docker config
/// (`$DOCKER_CONFIG/config.json` or `~/.docker/config.json`), consulting
/// static `auths` entries first and then any configured credential helper.
/// Returns `None` when the registry is anonymous or unconfigured.
pub(crate) fn load_docker_credentials(registry: &str) -> Result<Option<DockerRegistryCredentials>> {
    for path in docker_config_candidates() {
        if !path.is_file() {
            continue;
        }
        let bytes = std::fs::read(&path)
            .with_context(|| format!("read Docker config '{}'", path.display()))?;
        let value: serde_json::Value = serde_json::from_slice(&bytes)
            .with_context(|| format!("parse Docker config '{}'", path.display()))?;
        if let Some(credentials) = parse_docker_auths(&value["auths"], registry) {
            return Ok(Some(credentials));
        }
        if let Some((helper, server_url)) = docker_credential_helper_for_registry(&value, registry)
        {
            if let Some(credentials) = load_docker_credential_helper(&helper, &server_url)? {
                return Ok(Some(credentials));
            }
        }
    }
    Ok(None)
}

fn docker_config_candidates() -> Vec<PathBuf> {
    [
        std::env::var_os("DOCKER_CONFIG")
            .map(PathBuf::from)
            .map(|path| path.join("config.json")),
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .map(|path| path.join(".docker/config.json")),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn parse_docker_auths(
    auths: &serde_json::Value,
    registry: &str,
) -> Option<DockerRegistryCredentials> {
    let obj = auths.as_object()?;
    for (address, value) in obj {
        if !docker_auth_address_matches(address, registry) {
            continue;
        }
        if let Some(auth) = value.get("auth").and_then(serde_json::Value::as_str) {
            if let Ok(decoded) = BASE64_STANDARD.decode(auth) {
                if let Ok(decoded) = String::from_utf8(decoded) {
                    if let Some((username, password)) = decoded.split_once(':') {
                        return Some(DockerRegistryCredentials {
                            username: username.to_string(),
                            password: password.to_string(),
                        });
                    }
                }
            }
        }
        if let (Some(username), Some(password)) = (
            value.get("username").and_then(serde_json::Value::as_str),
            value.get("password").and_then(serde_json::Value::as_str),
        ) {
            return Some(DockerRegistryCredentials {
                username: username.to_string(),
                password: password.to_string(),
            });
        }
    }
    None
}

fn docker_credential_helper_for_registry(
    docker_config: &serde_json::Value,
    registry: &str,
) -> Option<(String, String)> {
    if let Some(helpers) = docker_config
        .get("credHelpers")
        .and_then(serde_json::Value::as_object)
    {
        for (address, helper) in helpers {
            if docker_auth_address_matches(address, registry) {
                if let Some(helper) = helper.as_str().map(str::trim).filter(|h| !h.is_empty()) {
                    return Some((helper.to_string(), docker_helper_server_url(address)));
                }
            }
        }
    }

    let store = docker_config
        .get("credsStore")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|store| !store.is_empty())?;
    Some((
        store.to_string(),
        matching_docker_auth_address(&docker_config["auths"], registry)
            .map(|address| docker_helper_server_url(&address))
            .unwrap_or_else(|| registry.to_string()),
    ))
}

fn matching_docker_auth_address(auths: &serde_json::Value, registry: &str) -> Option<String> {
    auths.as_object()?.keys().find_map(|address| {
        docker_auth_address_matches(address, registry).then(|| address.to_string())
    })
}

fn docker_helper_server_url(address: &str) -> String {
    address.trim().trim_end_matches('/').to_string()
}

fn load_docker_credential_helper(
    helper: &str,
    server_url: &str,
) -> Result<Option<DockerRegistryCredentials>> {
    let binary = format!("docker-credential-{helper}");
    load_docker_credential_helper_binary(&binary, server_url)
}

fn load_docker_credential_helper_binary(
    binary: &str,
    server_url: &str,
) -> Result<Option<DockerRegistryCredentials>> {
    let mut child = Command::new(binary)
        .arg("get")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("run Docker credential helper '{binary} get'"))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(server_url.as_bytes())
            .and_then(|_| stdin.write_all(b"\n"))
            .with_context(|| {
                format!("write Docker credential helper request for '{server_url}'")
            })?;
    }

    let output = child
        .wait_with_output()
        .with_context(|| format!("wait for Docker credential helper '{binary} get'"))?;
    if !output.status.success() {
        return Ok(None);
    }
    parse_docker_credential_helper_output(&output.stdout)
}

fn parse_docker_credential_helper_output(
    output: &[u8],
) -> Result<Option<DockerRegistryCredentials>> {
    let credentials: DockerCredentialHelperOutput =
        serde_json::from_slice(output).context("parse Docker credential helper output")?;
    if credentials.username.is_empty() || credentials.secret.is_empty() {
        return Ok(None);
    }
    Ok(Some(DockerRegistryCredentials {
        username: credentials.username,
        password: credentials.secret,
    }))
}

/// Docker Hub is addressed on the wire as `registry-1.docker.io` (see
/// `parse_image_ref`'s host rewrite in `oci_image.rs`), but Docker configs
/// conventionally record Hub credentials under `index.docker.io` (the
/// legacy v1 API host `docker login` has written since Hub supported a v2
/// API) or plain `docker.io`. Normalize all three Hub aliases to the same
/// host before comparing so a config entry under any of them is found.
fn normalize_registry_host(host: &str) -> &str {
    match host {
        "docker.io" | "index.docker.io" => "registry-1.docker.io",
        other => other,
    }
}

fn docker_auth_address_matches(address: &str, registry: &str) -> bool {
    let trimmed = address
        .trim()
        .trim_end_matches('/')
        .trim_end_matches("/v1")
        .trim_end_matches("/v2");
    let registry = normalize_registry_host(registry);
    if normalize_registry_host(trimmed) == registry {
        return true;
    }
    Url::parse(trimmed)
        .ok()
        .and_then(|url| {
            let host = url.host_str()?;
            Some(match url.port() {
                Some(port) => format!("{host}:{port}"),
                None => host.to_string(),
            })
        })
        .as_deref()
        .map(normalize_registry_host)
        == Some(registry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn selects_docker_credential_helper_for_registry() {
        let config = serde_json::json!({
            "auths": {
                "https://registry.example/v2/": {}
            },
            "credsStore": "global",
            "credHelpers": {
                "registry.example": "specific"
            }
        });

        let (helper, server_url) =
            docker_credential_helper_for_registry(&config, "registry.example").unwrap();
        assert_eq!(helper, "specific");
        assert_eq!(server_url, "registry.example");
    }

    #[test]
    fn selects_global_docker_credential_store() {
        let config = serde_json::json!({
            "auths": {
                "https://registry.example/v2/": {}
            },
            "credsStore": "global"
        });

        let (helper, server_url) =
            docker_credential_helper_for_registry(&config, "registry.example").unwrap();
        assert_eq!(helper, "global");
        assert_eq!(server_url, "https://registry.example/v2");
    }

    #[test]
    #[cfg(unix)]
    fn loads_credentials_from_docker_credential_helper_binary() {
        use std::os::unix::fs::PermissionsExt;

        let temp = TempDir::new().unwrap();
        let helper = temp.path().join("docker-credential-test");
        let staged_helper = temp.path().join("docker-credential-test.tmp");
        {
            let mut file = std::fs::File::create(&staged_helper).unwrap();
            file.write_all(
                br#"#!/bin/sh
read _server
printf '{"Username":"helper-user","Secret":"helper-secret"}'
"#,
            )
            .unwrap();
            file.sync_all().unwrap();
        }
        let mut permissions = std::fs::metadata(&staged_helper).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&staged_helper, permissions).unwrap();
        std::fs::rename(&staged_helper, &helper).unwrap();

        let credentials =
            load_docker_credential_helper_binary(helper.to_str().unwrap(), "registry.example")
                .unwrap()
                .unwrap();
        assert_eq!(
            credentials,
            DockerRegistryCredentials {
                username: "helper-user".to_string(),
                password: "helper-secret".to_string(),
            }
        );
    }

    #[test]
    fn hub_credentials_resolve_under_conventional_index_docker_io_entry() {
        // `docker login` (and most Docker config generators) write Hub
        // credentials under the legacy `https://index.docker.io/v1/`
        // address, while the OCI import path addresses Hub on the wire as
        // `registry-1.docker.io` after `parse_image_ref`'s rewrite. The
        // lookup must still find the credential.
        let config = serde_json::json!({
            "auths": {
                "https://index.docker.io/v1/": {
                    "username": "hub-user",
                    "password": "hub-pass",
                }
            }
        });

        let credentials = parse_docker_auths(&config["auths"], "registry-1.docker.io")
            .expect("conventional index.docker.io entry must match registry-1.docker.io");
        assert_eq!(credentials.username, "hub-user");
        assert_eq!(credentials.password, "hub-pass");

        // A bare `docker.io` entry (no scheme, no v1 suffix) must also match.
        let config = serde_json::json!({
            "auths": {
                "docker.io": {
                    "username": "hub-user",
                    "password": "hub-pass",
                }
            }
        });
        assert!(parse_docker_auths(&config["auths"], "registry-1.docker.io").is_some());
    }
}
