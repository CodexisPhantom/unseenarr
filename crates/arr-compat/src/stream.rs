//! Incremental reader for a top-level JSON array, so import clients can handle
//! one element at a time instead of buffering the whole response (issue #370,
//! docs/08-integrations.md).

use std::collections::VecDeque;
use std::marker::PhantomData;

use reqwest::Response;
use serde::de::DeserializeOwned;

/// Why reading one streamed element failed.
pub(crate) enum StreamError {
    /// The connection or response body could not be read.
    Unavailable(String),
    /// The answer was not a valid JSON array of the expected elements.
    Invalid(String),
}

enum ArrayState {
    Start,
    BeforeItem,
    InItem,
    AfterItem,
    Done,
}

enum ItemKind {
    Compound,
    String,
    Primitive,
}

/// Splits a JSON array into raw element bytes as chunks arrive.
struct ArraySplitter {
    state: ArrayState,
    kind: ItemKind,
    item: Vec<u8>,
    ready: VecDeque<Vec<u8>>,
    in_string: bool,
    escape: bool,
    depth: usize,
    after_comma: bool,
}

impl ArraySplitter {
    fn new() -> Self {
        Self {
            state: ArrayState::Start,
            kind: ItemKind::Primitive,
            item: Vec::new(),
            ready: VecDeque::new(),
            in_string: false,
            escape: false,
            depth: 0,
            after_comma: false,
        }
    }

    fn finish_item(&mut self) {
        self.ready.push_back(std::mem::take(&mut self.item));
        self.state = ArrayState::AfterItem;
        self.kind = ItemKind::Primitive;
        self.in_string = false;
        self.escape = false;
        self.depth = 0;
    }

    fn feed(&mut self, chunk: &[u8]) -> Result<(), String> {
        let mut index = 0;
        while index < chunk.len() {
            let byte = chunk[index];
            match self.state {
                ArrayState::Start => {
                    if byte.is_ascii_whitespace() {
                        index += 1;
                    } else if byte == b'[' {
                        self.state = ArrayState::BeforeItem;
                        index += 1;
                    } else {
                        return Err("expected a JSON array".to_owned());
                    }
                }
                ArrayState::BeforeItem => {
                    if byte.is_ascii_whitespace() {
                        index += 1;
                    } else if byte == b']' {
                        if self.after_comma {
                            return Err("trailing comma in JSON array".to_owned());
                        }
                        self.state = ArrayState::Done;
                        index += 1;
                    } else if byte == b',' {
                        return Err("unexpected comma in JSON array".to_owned());
                    } else {
                        self.item.clear();
                        self.in_string = false;
                        self.escape = false;
                        self.depth = 0;
                        self.after_comma = false;
                        if byte == b'{' || byte == b'[' {
                            self.kind = ItemKind::Compound;
                            self.depth = 1;
                        } else if byte == b'"' {
                            self.kind = ItemKind::String;
                            self.in_string = true;
                        } else {
                            self.kind = ItemKind::Primitive;
                        }
                        self.item.push(byte);
                        self.state = ArrayState::InItem;
                        index += 1;
                    }
                }
                ArrayState::InItem => match self.kind {
                    ItemKind::Compound => {
                        self.item.push(byte);
                        if self.in_string {
                            if self.escape {
                                self.escape = false;
                            } else if byte == b'\\' {
                                self.escape = true;
                            } else if byte == b'"' {
                                self.in_string = false;
                            }
                        } else if byte == b'"' {
                            self.in_string = true;
                        } else if byte == b'{' || byte == b'[' {
                            self.depth += 1;
                        } else if byte == b'}' || byte == b']' {
                            self.depth = self.depth.saturating_sub(1);
                            if self.depth == 0 {
                                self.finish_item();
                            }
                        }
                        index += 1;
                    }
                    ItemKind::String => {
                        self.item.push(byte);
                        if self.escape {
                            self.escape = false;
                        } else if byte == b'\\' {
                            self.escape = true;
                        } else if byte == b'"' {
                            self.finish_item();
                        }
                        index += 1;
                    }
                    ItemKind::Primitive => {
                        if byte.is_ascii_whitespace() || byte == b',' || byte == b']' {
                            self.finish_item();
                        } else {
                            self.item.push(byte);
                            index += 1;
                        }
                    }
                },
                ArrayState::AfterItem => {
                    if byte.is_ascii_whitespace() {
                        index += 1;
                    } else if byte == b',' {
                        self.state = ArrayState::BeforeItem;
                        self.after_comma = true;
                        index += 1;
                    } else if byte == b']' {
                        self.state = ArrayState::Done;
                        index += 1;
                    } else {
                        return Err("expected a comma or closing bracket in JSON array".to_owned());
                    }
                }
                ArrayState::Done => {
                    if byte.is_ascii_whitespace() {
                        index += 1;
                    } else {
                        return Err("trailing data after JSON array".to_owned());
                    }
                }
            }
        }
        Ok(())
    }
}

/// One JSON array element at a time from an HTTP response body.
pub(crate) struct JsonArrayStream<T> {
    response: Response,
    splitter: ArraySplitter,
    _marker: PhantomData<fn() -> T>,
}

impl<T: DeserializeOwned> JsonArrayStream<T> {
    pub(crate) fn new(response: Response) -> Self {
        Self {
            response,
            splitter: ArraySplitter::new(),
            _marker: PhantomData,
        }
    }

    /// The next element, or `None` at the closing bracket.
    pub(crate) async fn next(&mut self) -> Result<Option<T>, StreamError> {
        loop {
            if let Some(raw) = self.splitter.ready.pop_front() {
                let item = serde_json::from_slice(&raw)
                    .map_err(|error| StreamError::Invalid(error.to_string()))?;
                return Ok(Some(item));
            }
            if matches!(self.splitter.state, ArrayState::Done) {
                return Ok(None);
            }
            match self.response.chunk().await {
                Ok(Some(chunk)) => self.splitter.feed(&chunk).map_err(StreamError::Invalid)?,
                Ok(None) => {
                    return Err(StreamError::Invalid(
                        "unexpected end of JSON array".to_owned(),
                    ));
                }
                Err(error) => {
                    return Err(StreamError::Unavailable(error.without_url().to_string()));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed_all(splitter: &mut ArraySplitter, text: &str, chunk_size: usize) -> Result<(), String> {
        for chunk in text.as_bytes().chunks(chunk_size) {
            splitter.feed(chunk)?;
        }
        Ok(())
    }

    fn drained(splitter: &mut ArraySplitter) -> Vec<String> {
        splitter
            .ready
            .drain(..)
            .map(|raw| String::from_utf8(raw).unwrap())
            .collect()
    }

    #[test]
    fn splits_objects_and_hands_across_any_chunk_boundary() {
        let text = r#" [ { "name": "A ] \" \\", "items": [1, {"x": "}"}] }, {"name":"B"} ] "#;
        for chunk_size in 1..=text.len() {
            let mut splitter = ArraySplitter::new();
            feed_all(&mut splitter, text, chunk_size).unwrap();
            assert!(matches!(splitter.state, ArrayState::Done), "{chunk_size}");
            assert_eq!(
                drained(&mut splitter),
                vec![
                    r#"{ "name": "A ] \" \\", "items": [1, {"x": "}"}] }"#.to_owned(),
                    r#"{"name":"B"}"#.to_owned(),
                ],
                "chunk size {chunk_size}"
            );
        }
    }

    #[test]
    fn handles_empty_arrays_primitives_and_strings() {
        let mut splitter = ArraySplitter::new();
        feed_all(&mut splitter, " [ ] ", 1).unwrap();
        assert!(matches!(splitter.state, ArrayState::Done));
        assert!(drained(&mut splitter).is_empty());

        let mut splitter = ArraySplitter::new();
        feed_all(&mut splitter, r#" [1, "a, ]", true, null] "#, 2).unwrap();
        assert_eq!(
            drained(&mut splitter),
            vec!["1", r#""a, ]""#, "true", "null"]
        );
    }

    #[test]
    fn rejects_trailing_data_and_malformed_arrays() {
        for bad in [
            "not json",
            "[1 2]",
            "[,1]",
            "[1,]",
            "[1] trailing",
            "{\"a\": 1}",
        ] {
            let mut splitter = ArraySplitter::new();
            let result = feed_all(&mut splitter, bad, 1);
            assert!(result.is_err(), "{bad}");
        }
    }
}
