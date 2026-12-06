//! The one HTTP client setup: every request SaveVault makes gives up after [`HTTP_TIMEOUT`].

use std::time::Duration;

pub const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

pub fn http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(HTTP_TIMEOUT))
        .build()
        .into()
}
