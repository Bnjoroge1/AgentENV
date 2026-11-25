# Summary

# Getting Started

- [Overview](./getting-started/overview.md)
- [Quick Start](./getting-started/quickstart.md)
- [On-Demand Loading](./getting-started/on-demand-loading.md)
- [aenv CLI Reference](./getting-started/aenv-cli/index.md)
  - [Authentication](./getting-started/aenv-cli/authentication.md)
  - [Sandboxes](./getting-started/aenv-cli/sandboxes.md)
  - [Templates](./getting-started/aenv-cli/templates.md)
  - [Snapshots](./getting-started/aenv-cli/snapshots.md)
  - [Volumes](./getting-started/aenv-cli/volumes.md)
  - [Managed Drives](./getting-started/aenv-cli/drives.md)
  - [Shell Completion](./getting-started/aenv-cli/shell-completion.md)

# Deployment

- [Docker (Single Node)](./deployment/docker.md)
- [Docker Compose (Multi-Node Simulation)](./deployment/docker-compose.md)
- [Static Multi-Node (Without Kubernetes)](./deployment/static-multi-node.md)
- [Kubernetes (Multi-Node)](./deployment/kubernetes.md)
- [Manual Compile (Single Node)](./deployment/manual-compile.md)
- [PVM Deployment (When KVM Is Unavailable)](./deployment/pvm.md)
- [Upstream Releases and Runtime Upgrades](./deployment/upstream-upgrades.md)
- [Upgrading Firecracker Runtimes](./deployment/firecracker-upgrades.md)
- [Guest Kernel Upgrade](./deployment/guest-kernel-upgrade.md)
- [Guest Kernel Parity Candidates](./deployment/guest-kernel-parity-candidates.md)

# Use Cases

- [Run Python Code](./use-cases/python.md)
- [Run Codex in AgentENV](./use-cases/codex.md)
- [Train Terminal-Bench-2 with Miles](./use-cases/miles.md)

# Core Concepts

- [How AgentENV Works](./concepts/overview.md)
- [Authentication](./concepts/authentication/index.md)
  - [API Authentication](./concepts/authentication/api-authentication.md)
  - [Application Ingress Authentication](./concepts/authentication/application-ingress.md)
  - [Secure Sandbox Authentication](./concepts/authentication/secure-sandbox.md)
  - [Sandbox Access-Token Seed](./concepts/authentication/access-token-seed.md)
- [Usage Metering](./concepts/usage-metering.md)
- [Usage Metering Rollout](./internals/usage-metering-rollout.md)
- [Sandboxes](./concepts/sandboxes/index.md)
  - [Starting a Sandbox](./concepts/sandboxes/starting.md)
  - [Working with Sandboxes](./concepts/sandboxes/working.md)
  - [Auto-Eviction](./concepts/sandboxes/auto-eviction.md)
  - [Networking](./concepts/sandboxes/networking.md)
  - [Proxy](./concepts/sandboxes/proxy.md)
- [Templates](./concepts/templates/index.md)
  - [Create Your Template](./concepts/templates/creating.md)
  - [Manage Templates](./concepts/templates/managing.md)
- [Snapshots](./concepts/snapshots/index.md)
  - [Create a Snapshot](./concepts/snapshots/create.md)
  - [Manage Snapshots](./concepts/snapshots/manage.md)
  - [Rootfs as an OCI Image](./concepts/snapshots/use.md)
  - [Optional P2P Visibility](./concepts/snapshots/p2p.md)
  - [Clone Reseal](./concepts/snapshots/clone-reseal.md)
- [Volumes](./concepts/volumes/index.md)
  - [Create and Mount Volumes](./concepts/volumes/create-and-mount.md)
  - [Manage Volumes](./concepts/volumes/manage.md)
  - [Sandbox Forks and Snapshots](./concepts/volumes/sandbox-forks-and-snapshots.md)
- [Managed Drives](./concepts/drives/index.md)
- [Custom Extension](./concepts/custom-extension/index.md)
  - [Lifecycle Hooks](./concepts/custom-extension/lifecycle-hooks.md)
  - [Use the Extension](./concepts/custom-extension/connect-and-use.md)

# API Reference

- [API Reference](./api/index.md)

# Integration

- [E2B](./integration/e2b.md)

# Troubleshooting

- [Common Issues](./troubleshooting/common-issues.md)

# Configuration

- [Gateway and Scheduler Configuration](./configuration/control-plane-config.md)
- [Runtime Node Configuration](./configuration/reference.md)
- [Environment Variables](./configuration/env-vars.md)

---

# Developer Internals

- [System Architecture](./internals/architecture.md)
- [Sandbox Network Architecture](./internals/networking.md)
- [Virtio-vsock Transport](./internals/vsock.md)
- [Sandbox Internals and Testing](./internals/sandbox-testing.md)
- [Template Builder and Testing](./internals/template-builder-testing.md)
- [BuildKit Template Builds](./internals/buildkit-template-builds.md)
- [Persistence Artifact Inventory](./internals/persistence-artifact-inventory.md)
- [Proxy Design](./internals/proxy-design.md)
- [Distributed Control Plane](./internals/services.md)
- [GitHub x86_64 Golden Bake](./internals/github-x86-golden-bake.md)
- [Rebaking the GitHub Golden on cpane](./internals/bake-cpane-runbook.md)
- [Publishing Golden Evidence](./internals/golden-evidence-publishing.md)
- [Golden Image Lifecycle and Guarantees](./internals/golden-operations.md)
- [P2P Artifact Transport](./internals/p2p-design.md)
- [Sandbox Load & Chaos Testing](./internals/load-testing.md)
- [ComputeSDK Benchmark Comparison](./internals/computesdk-benchmarks.md)
- [Managed Drive vs OverlayBD Benchmark](./internals/managed-drive-benchmark.md)
