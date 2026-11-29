//! Allowlisted external URL opener for desktop builds.
//!
//! Pangkas Byte stays local-only and least-privileged: instead of exposing a
//! generic opener permission to the webview, this command permits only the
//! official Expertition360 website.

use tauri::AppHandle;
use tauri_plugin_opener::OpenerExt as _;

pub const EXPERTITION360_URL: &str = "https://expertition360.com";

pub fn validate_external_url(url: &str) -> Result<&'static str, String> {
    match url.trim() {
        "https://expertition360.com" | "https://expertition360.com/" => Ok(EXPERTITION360_URL),
        _ => Err("external URL is not on the allowlist".to_string()),
    }
}

#[tauri::command]
pub fn open_external_url(app: AppHandle, url: String) -> Result<(), String> {
    let allowed = validate_external_url(&url)?;
    app.opener()
        .open_url(allowed, None::<&str>)
        .map_err(|err| format!("failed to open external URL: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_only_expertition360_homepage() {
        assert_eq!(
            validate_external_url("https://expertition360.com"),
            Ok(EXPERTITION360_URL)
        );
        assert_eq!(
            validate_external_url("https://expertition360.com/"),
            Ok(EXPERTITION360_URL)
        );
    }

    #[test]
    fn rejects_non_allowlisted_urls_and_schemes() {
        for candidate in [
            "",
            "http://expertition360.com",
            "https://expertition360.com/arbitrary",
            "https://expertition360.com.evil.example",
            "https://example.com",
            "file:///etc/passwd",
            "javascript:alert(1)",
        ] {
            assert!(
                validate_external_url(candidate).is_err(),
                "expected rejection for {candidate}"
            );
        }
    }
}
