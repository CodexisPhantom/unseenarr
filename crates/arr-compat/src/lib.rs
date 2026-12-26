pub mod prowlarr;
pub mod radarr;
pub mod sonarr;
mod stream;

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
