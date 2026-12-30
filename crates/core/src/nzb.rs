//! Validation of an NZB file before it is uploaded to SABnzbd.

use std::fmt;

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
    let document = roxmltree::Document::parse(text).map_err(|_| NzbError::MalformedXml)?;
    if document.root_element().tag_name().name() != "nzb" {
        return Err(NzbError::NotNzb);
    }
    Ok(())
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
