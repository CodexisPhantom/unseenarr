//! Validation of an NZB file before it is uploaded to SABnzbd.

use std::borrow::Cow;
use std::fmt;

/// Caps the XML node count. A 4 MiB body of tiny tags would otherwise create
/// about a million nodes; a real NZB of that size holds far fewer.
const MAX_NODES: u32 = 200_000;

/// Why a body is not an NZB file.
#[derive(Debug, PartialEq, Eq)]
pub enum NzbError {
    Empty,
    NotUtf8,
    MalformedXml,
    NotNzb,
}

impl fmt::Display for NzbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "the answer is empty",
            Self::NotUtf8 => "the answer is not UTF-8 text",
            Self::MalformedXml => "the answer is not well-formed XML",
            Self::NotNzb => "the root element is not <nzb>",
        })
    }
}

impl std::error::Error for NzbError {}

/// Accepts only a well-formed XML document whose root element is `<nzb>`.
pub fn validate(bytes: &[u8]) -> Result<(), NzbError> {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if bytes.trim_ascii().is_empty() {
        return Err(NzbError::Empty);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| NzbError::NotUtf8)?;
    let text = strip_external_nzb_doctype(text);
    let options = roxmltree::ParsingOptions {
        allow_dtd: false,
        nodes_limit: MAX_NODES,
        entity_resolver: None,
    };
    let document = roxmltree::Document::parse_with_options(&text, options)
        .map_err(|_| NzbError::MalformedXml)?;
    if document.root_element().tag_name().name() != "nzb" {
        return Err(NzbError::NotNzb);
    }
    Ok(())
}

/// Removes the standard external-only `<!DOCTYPE nzb ...>` declaration so
/// roxmltree can keep `allow_dtd` false. Any other declaration, including an
/// internal subset, stays in place for roxmltree to reject.
fn strip_external_nzb_doctype(text: &str) -> Cow<'_, str> {
    let mut rest = text;
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace());
        if let Some(after) = rest.strip_prefix("<?") {
            match after.find("?>") {
                Some(end) => {
                    rest = &after[end + 2..];
                    continue;
                }
                None => return Cow::Borrowed(text),
            }
        }
        if let Some(after) = rest.strip_prefix("<!--") {
            match after.find("-->") {
                Some(end) => {
                    rest = &after[end + 3..];
                    continue;
                }
                None => return Cow::Borrowed(text),
            }
        }
        break;
    }
    if !rest.starts_with("<!DOCTYPE") {
        return Cow::Borrowed(text);
    }
    let Some(end) = rest.find('>') else {
        return Cow::Borrowed(text);
    };
    let declaration = &rest[..end];
    if declaration.contains('[') || declaration["<!DOCTYPE".len()..].contains('<') {
        return Cow::Borrowed(text);
    }
    if !is_external_only_nzb_doctype(declaration) {
        return Cow::Borrowed(text);
    }
    let start = text.len() - rest.len();
    let after = start + end + 1;
    if start == 0 {
        return Cow::Borrowed(&text[after..]);
    }
    let mut stripped = String::with_capacity(text.len() - (end + 1));
    stripped.push_str(&text[..start]);
    stripped.push_str(&text[after..]);
    Cow::Owned(stripped)
}

fn is_external_only_nzb_doctype(declaration: &str) -> bool {
    let Some(rest) = declaration.strip_prefix("<!DOCTYPE") else {
        return false;
    };
    let Some(rest) = skip_space(rest) else {
        return false;
    };
    let Some((name, rest)) = token(rest) else {
        return false;
    };
    if name != "nzb" {
        return false;
    }
    let Some(rest) = skip_space(rest) else {
        return false;
    };
    let Some((kind, rest)) = token(rest) else {
        return false;
    };
    match kind {
        "SYSTEM" => quoted(rest).is_some_and(str::is_empty),
        "PUBLIC" => quoted(rest).and_then(quoted).is_some_and(str::is_empty),
        _ => false,
    }
}

fn skip_space(text: &str) -> Option<&str> {
    let rest = text.trim_start_matches(|c: char| c.is_ascii_whitespace());
    (rest.len() < text.len()).then_some(rest)
}

fn token(text: &str) -> Option<(&str, &str)> {
    let text = text.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let end = text
        .find(|c: char| c.is_ascii_whitespace())
        .unwrap_or(text.len());
    (!text[..end].is_empty()).then(|| (&text[..end], &text[end..]))
}

fn quoted(text: &str) -> Option<&str> {
    let text = text.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let quote = text.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let rest = &text[quote.len_utf8()..];
    let end = rest.find(quote)?;
    Some(rest[end + quote.len_utf8()..].trim_start_matches(|c: char| c.is_ascii_whitespace()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_an_nzb_document_with_or_without_a_bom_and_namespace() {
        assert!(validate(b"<?xml version=\"1.0\"?><nzb><file/></nzb>").is_ok());
        assert!(
            validate(b"\xEF\xBB\xBF<nzb xmlns=\"http://www.newzbin.com/DTD/2003/nzb\"></nzb>")
                .is_ok()
        );
    }

    #[test]
    fn accepts_an_external_only_nzb_doctype_and_refuses_an_internal_subset() {
        let standard = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
            <!DOCTYPE nzb PUBLIC \"-//newzBin//DTD NZB 1.1//EN\" \"http://www.newzbin.com/DTD/nzb/nzb-1.1.dtd\">\n\
            <nzb><file/></nzb>";
        assert!(validate(standard.as_bytes()).is_ok());
        let system = "<!DOCTYPE nzb SYSTEM \"nzb-1.1.dtd\"><nzb></nzb>";
        assert!(validate(system.as_bytes()).is_ok());
        let internal = "<!DOCTYPE nzb [<!ENTITY x \"y\">]><nzb><file/></nzb>";
        assert_eq!(validate(internal.as_bytes()), Err(NzbError::MalformedXml));
        let public_internal = "<!DOCTYPE nzb PUBLIC \"-//newzBin//DTD NZB 1.1//EN\" \"http://www.newzbin.com/DTD/nzb/nzb-1.1.dtd\" [<!ENTITY x \"y\">]><nzb><file/></nzb>";
        assert_eq!(
            validate(public_internal.as_bytes()),
            Err(NzbError::MalformedXml)
        );
        assert_eq!(
            validate(b"<!DOCTYPE html><nzb></nzb>"),
            Err(NzbError::MalformedXml)
        );
    }

    #[test]
    fn a_body_of_many_tiny_tags_hits_the_node_limit() {
        let mut document = String::with_capacity(4 * 1024 * 1024 + 16);
        document.push_str("<nzb>");
        while document.len() < 4 * 1024 * 1024 - 8 {
            document.push_str("<a/>");
        }
        document.push_str("</nzb>");
        assert_eq!(validate(document.as_bytes()), Err(NzbError::MalformedXml));
    }

    #[test]
    fn refuses_html_a_login_page_and_broken_xml() {
        assert_eq!(
            validate(b"<html><body>Login</body></html>").unwrap_err(),
            NzbError::NotNzb
        );
        assert_eq!(
            validate(b"<!DOCTYPE html><title>Login</title>").unwrap_err(),
            NzbError::MalformedXml
        );
        assert_eq!(
            validate(b"<error code=\"100\" description=\"bad key\"/>").unwrap_err(),
            NzbError::NotNzb
        );
        assert_eq!(validate(b"").unwrap_err(), NzbError::Empty);
        assert_eq!(validate(b"<nzb>\xFF</nzb>").unwrap_err(), NzbError::NotUtf8);
    }
}
