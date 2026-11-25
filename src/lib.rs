pub mod api;
pub mod api_key;
pub mod cfg;
mod deps;
mod digest;
pub mod drive;
pub mod identity;
pub mod image;
mod local_store;
pub mod logging;
mod managed_secret;
#[cfg(test)]
mod module_cycles;
pub mod observability;
pub mod operation;
pub mod orchestrator;
pub mod overlaybd;
pub mod p2p;
mod path_identity;
pub mod privileges;
pub mod prometheus;
mod proto;
pub mod repository;
pub mod sandbox;
pub mod setup;
pub mod snapshot;
pub mod template;
pub mod types;
pub mod virtualization;
pub mod volume;
mod vsock_spec;

/// The library test binary runs hundreds of socket-heavy tests in parallel.
/// Raise only that test process's soft descriptor limit to its hard limit;
/// production code never calls this initializer. The low-limit process-budget
/// proof runs in a separate child and remains constrained deliberately.
#[cfg(test)]
mod test_process_limits {
    #[ctor::ctor(unsafe)]
    fn raise_nofile_soft_limit() {
        let Ok((soft, hard)) =
            nix::sys::resource::getrlimit(nix::sys::resource::Resource::RLIMIT_NOFILE)
        else {
            return;
        };
        if soft < hard {
            let _ = nix::sys::resource::setrlimit(
                nix::sys::resource::Resource::RLIMIT_NOFILE,
                hard,
                hard,
            );
        }
    }
}
