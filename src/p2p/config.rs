use std::path::PathBuf;
use std::time::Duration;

use crate::cfg::{P2pConfig, P2pTransportKind};

impl P2pTransportKind {
    pub(crate) fn backend_id(self) -> Option<&'static str> {
        match self {
            Self::Disabled => None,
            Self::Iroh => Some(super::iroh::IROH_BACKEND_ID),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ResolvedP2pConfig {
    pub transport: P2pTransportKind,
    pub store_dir: PathBuf,
    pub listen_addr: Option<String>,
    pub lookup_timeout: Duration,
    pub fetch_timeout: Duration,
    pub peer_discovery_refresh_interval: Duration,
    /// `None` when periodic re-announcement is disabled.
    pub reannounce_interval: Option<Duration>,
}

impl ResolvedP2pConfig {
    pub(crate) fn from_config(p2p: &P2pConfig) -> Self {
        let transport = if p2p.enabled {
            p2p.transport
        } else {
            P2pTransportKind::Disabled
        };

        Self {
            transport,
            store_dir: p2p.store_dir.clone(),
            listen_addr: Some(str::trim(p2p.listen_addr.as_str()))
                .filter(|value| !value.is_empty())
                .map(ToString::to_string),
            lookup_timeout: Duration::from_millis(p2p.lookup_timeout_ms),
            fetch_timeout: Duration::from_millis(p2p.fetch_timeout_ms),
            peer_discovery_refresh_interval: Duration::from_secs(
                p2p.peer_discovery_refresh_interval_secs,
            )
            .max(Duration::from_secs(1)),
            reannounce_interval: (p2p.reannounce_interval_secs > 0)
                .then(|| Duration::from_secs(p2p.reannounce_interval_secs)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolved(reannounce_interval_secs: u64) -> ResolvedP2pConfig {
        let mut config = P2pConfig::default();
        config.reannounce_interval_secs = reannounce_interval_secs;
        ResolvedP2pConfig::from_config(&config)
    }

    #[test]
    fn reannounce_interval_defaults_to_six_hours() {
        let config = P2pConfig::default();
        assert_eq!(config.reannounce_interval_secs, 21600);
        assert_eq!(
            resolved(config.reannounce_interval_secs).reannounce_interval,
            Some(Duration::from_secs(21600))
        );
    }

    #[test]
    fn reannounce_interval_zero_disables_periodic_reannouncement() {
        assert_eq!(resolved(0).reannounce_interval, None);
    }

    #[test]
    fn reannounce_interval_is_taken_verbatim_in_seconds() {
        assert_eq!(resolved(10).reannounce_interval, Some(Duration::from_secs(10)));
    }
}
