//! Names that may carry a secret value.

/// True when a setting or query parameter name may carry a secret that error
/// text must hide.
#[must_use]
pub fn is_secret_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        "password", "passwd", "passkey", "apikey", "api_key", "api-key", "rsskey", "token",
        "cookie", "secret", "auth", "session",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
        || lower == "key"
        || lower.ends_with("_key")
        || lower.ends_with("-key")
}
