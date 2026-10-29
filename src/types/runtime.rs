use serde::{Deserialize, Serialize};

/// The exact Firecracker build a VM was captured with. Persisted alongside VM
/// state and resolved only through administrator-configured build keys; never
/// through a path stored in snapshot metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FirecrackerRuntimeIdentity {
    pub build_id: String,
    pub sha256: String,
}
