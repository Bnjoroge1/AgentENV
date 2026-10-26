/// Address where the `envd` under test is listening.
///
/// `scripts/tests/test_envd.sh` overrides this through `ENVD_TEST_ADDR` when
/// the default control port is already owned by another process — inside an
/// AgentENV guest the guest's own envd owns 127.0.0.1:49983.
pub(super) fn test_envd_addr() -> String {
    std::env::var("ENVD_TEST_ADDR").unwrap_or_else(|_| "http://127.0.0.1:49983".to_string())
}
