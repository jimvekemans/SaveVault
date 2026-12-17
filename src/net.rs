//! The one HTTP client setup: every request SaveVault makes gives up after [`HTTP_TIMEOUT`].

use std::time::Duration;

pub const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

pub fn http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(HTTP_TIMEOUT))
        .build()
        .into()
}

/// How long the "is this repository private?" question may take: it runs before every sync
/// and must not hold up starting a game when the network is down.
pub const VISIBILITY_TIMEOUT: Duration = Duration::from_secs(6);

pub fn quick_http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(VISIBILITY_TIMEOUT))
        .build()
        .into()
}
