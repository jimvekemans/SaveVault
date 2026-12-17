//! Opening a web page in the player's own browser.

/// Ensures an outbound browser URL uses HTTP(S) without control chars or shell metacharacters.
pub fn validate_external_url(url: &str) -> anyhow::Result<&str> {
    if url.is_empty()
        || (!url.starts_with("https://") && !url.starts_with("http://"))
        || url.chars().any(|c| {
            c.is_control()
                || c.is_whitespace()
                || matches!(c, '&' | '|' | '^' | '%' | '<' | '>' | '"' | '`')
        })
    {
        anyhow::bail!("Refusing unsafe external URL: {url}");
    }
    Ok(url)
}

/// Opens `url` in the player's browser.
pub fn open_external_url(url: &str) {
    let Ok(safe_url) = validate_external_url(url) else {
        crate::log::warn("ui", &format!("Blocked unsafe external URL: {url}"));
        return;
    };
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open").arg(safe_url).spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(safe_url).spawn();
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("cmd")
        .args(["/c", "start", "", safe_url])
        .spawn();
}
