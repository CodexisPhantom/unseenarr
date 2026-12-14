//! The mount prefix taken from UNSEENARR_BASE_URL.

use std::ffi::OsString;

/// The mount prefix from `UNSEENARR_BASE_URL`; empty at the root.
pub fn from_url(base_url: Option<&str>) -> String {
    let Some(base_url) = base_url else {
        return String::new();
    };
    let Ok(url) = url::Url::parse(base_url) else {
        return String::new();
    };
    let path = url.path();
    if path == "/" || path.is_empty() {
        return String::new();
    }
    // Slash-prefixed, no trailing slash, duplicate slashes collapsed.
    let mut out = String::new();
    for segment in path.split('/').filter(|s| !s.is_empty()) {
        out.push('/');
        out.push_str(segment);
    }
    out
}

/// Checks a `UNSEENARR_BASE_URL` value before it shapes the mount prefix,
/// the auth base URL and the secure-cookie decision.
///
/// Unset is valid and mounts at the root. A set value must parse as an
/// absolute `http` or `https` URL with a host. A relative path such as
/// `/unseenarr` fails here instead of mounting at the root.
pub fn validate(base_url: Option<&str>) -> Result<(), String> {
    let Some(base_url) = base_url else {
        return Ok(());
    };
    let url = url::Url::parse(base_url)
        .map_err(|error| format!("invalid UNSEENARR_BASE_URL {base_url:?}: {error}"))?;
    let scheme_ok = matches!(url.scheme(), "http" | "https");
    let host_ok = url.host_str().is_some_and(|host| !host.is_empty());
    if !scheme_ok || !host_ok {
        return Err(format!(
            "invalid UNSEENARR_BASE_URL {base_url:?}: scheme must be http or https and a host is required"
        ));
    }
    Ok(())
}

/// Converts a raw `UNSEENARR_BASE_URL` environment value to the string
/// form used elsewhere, checking it with [`validate`].
///
/// The value arrives as an `OsString` so a set value that is not valid
/// UTF-8 is an error rather than looking unset, as it would with
/// `std::env::var(...).ok()`. Unset stays valid and mounts at the root.
pub fn from_env_value(value: Option<OsString>) -> Result<Option<String>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    let value = value
        .into_string()
        .map_err(|_| "invalid UNSEENARR_BASE_URL: value is not valid UTF-8".to_owned())?;
    validate(Some(&value))?;
    Ok(Some(value))
}

/// Origin of a base URL: scheme, host and port. Drops path, query, fragment.
pub fn origin(base_url: &str) -> Option<String> {
    let url = url::Url::parse(base_url).ok()?;
    Some(url.origin().ascii_serialization())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_url_cases() {
        assert_eq!(from_url(None), "");
        assert_eq!(from_url(Some("https://unseenarr.example.com")), "");
        assert_eq!(from_url(Some("https://unseenarr.example.com/")), "");
        assert_eq!(
            from_url(Some("https://unseenarr.example.com/unseenarr")),
            "/unseenarr"
        );
        assert_eq!(
            from_url(Some("https://unseenarr.example.com/unseenarr/")),
            "/unseenarr"
        );
        assert_eq!(
            from_url(Some("https://unseenarr.example.com/apps/unseenarr/")),
            "/apps/unseenarr"
        );
        assert_eq!(
            from_url(Some("https://unseenarr.example.com/unseenarr?x=1")),
            "/unseenarr"
        );
        assert_eq!(from_url(Some("not a url")), "");
        assert_eq!(from_url(Some("/unseenarr")), "");
    }

    #[test]
    fn validate_accepts_unset_and_absolute_http_urls() {
        for value in [
            None,
            Some("http://unseenarr.example.com"),
            Some("https://unseenarr.example.com"),
            Some("https://unseenarr.example.com/unseenarr/"),
            Some("HTTPS://unseenarr.example.com/unseenarr"),
            Some("http://host:8080/apps/unseenarr"),
        ] {
            assert!(validate(value).is_ok(), "{value:?}");
        }
    }

    #[test]
    fn validate_rejects_relative_and_non_http_base_urls() {
        for value in [
            Some(""),
            Some("/unseenarr"),
            Some("unseenarr.example.com/unseenarr"),
            Some("//unseenarr.example.com/unseenarr"),
            Some("not a url"),
            Some("ftp://unseenarr.example.com/unseenarr"),
            Some("mailto:owner@unseenarr.example.com"),
            Some("https://"),
        ] {
            let error = validate(value).unwrap_err();
            assert!(error.contains("UNSEENARR_BASE_URL"), "{error}");
        }
    }

    #[cfg(unix)]
    fn non_utf8_os_string() -> OsString {
        use std::os::unix::ffi::OsStringExt;
        OsString::from_vec(vec![0xff])
    }

    #[cfg(windows)]
    fn non_utf8_os_string() -> OsString {
        use std::os::windows::ffi::OsStringExt;
        OsString::from_wide(&[0xd800])
    }

    #[test]
    fn from_env_value_accepts_unset_and_valid_urls() {
        assert_eq!(from_env_value(None).unwrap(), None);
        assert_eq!(
            from_env_value(Some(OsString::from(
                "https://unseenarr.example.com/unseenarr"
            )))
            .unwrap(),
            Some("https://unseenarr.example.com/unseenarr".to_owned())
        );
    }

    #[test]
    fn from_env_value_rejects_invalid_urls() {
        let error = from_env_value(Some(OsString::from("/unseenarr"))).unwrap_err();
        assert!(error.contains("UNSEENARR_BASE_URL"), "{error}");
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn from_env_value_rejects_a_non_utf8_value() {
        let error = from_env_value(Some(non_utf8_os_string())).unwrap_err();
        assert!(error.contains("UNSEENARR_BASE_URL"), "{error}");
        assert!(error.contains("UTF-8"), "{error}");
    }

    #[test]
    fn origin_cases() {
        assert_eq!(
            origin("https://unseenarr.example.com/unseenarr/?q=1"),
            Some("https://unseenarr.example.com".to_owned())
        );
        assert_eq!(
            origin("http://host:8080/base"),
            Some("http://host:8080".to_owned())
        );
        assert_eq!(origin("not a url"), None);
    }
}
