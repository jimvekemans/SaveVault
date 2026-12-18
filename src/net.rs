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

/// Downloads of program files: a slow line may take minutes, but a server that does not answer
/// is given up on as quickly as any other request.
pub fn download_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(HTTP_TIMEOUT))
        .timeout_recv_response(Some(HTTP_TIMEOUT))
        .timeout_global(Some(Duration::from_secs(600)))
        .build()
        .into()
}
