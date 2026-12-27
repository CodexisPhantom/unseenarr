pub mod prowlarr;
pub mod radarr;
pub mod sonarr;
mod stream;

use serde::{Deserialize, Deserializer};

/// Default of the three indexer search switches.
pub(crate) fn default_true() -> bool {
    true
}

/// Deserializes a null switch as `true`, like a missing one.
pub(crate) fn null_as_true<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<bool>::deserialize(deserializer)?.unwrap_or(true))
}

/// Whether a stored file path is absolute on POSIX or Windows, so joining it
/// to a folder must keep it as it is.
pub(crate) fn is_absolute_path(path: &str) -> bool {
    if path.starts_with('/') || path.starts_with('\\') {
        return true;
    }
    let bytes = path.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
}

#[cfg(test)]
mod tests {
    #[test]
    fn placeholder() {}
}
