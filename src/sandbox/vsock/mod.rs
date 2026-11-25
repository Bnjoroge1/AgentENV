pub(crate) mod uds;

/// Serialises the tests that open hundreds of sockets at once. Two of them
/// running together can exhaust the process fd limit and fail spuriously with
/// `EMFILE`, which looks like a bug in the code under test.
#[cfg(test)]
pub(crate) static FD_HEAVY: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

#[cfg(test)]
pub(crate) mod fixture;
