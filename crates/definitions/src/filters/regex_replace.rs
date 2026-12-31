//! Regular expression helpers for the value filters.

use std::borrow::Cow;
use std::time::Instant;

use fancy_regex::{Captures, Regex};

/// An error while replacing with a regular expression.
#[derive(Debug)]
pub(super) enum ReplaceError {
    /// The regex engine stopped with an error, such as the backtrack limit.
    Regex(fancy_regex::Error),
    /// The result grew past the filter output limit.
    OutputTooLarge,
    /// The filter deadline passed.
    DeadlineExceeded,
}

/// Translates the .NET Unicode property names real definitions use.
///
/// Prowlarr runs filters through .NET regexes. `fancy-regex` accepts Unicode
/// scripts and general categories but not the `Is` prefix .NET uses for named
/// blocks and scripts.
pub(super) fn translate_pattern(pattern: &str) -> Cow<'_, str> {
    const PROPERTIES: &[(&str, &str)] = &[
        ("IsArabic", "Arabic"),
        ("IsArmenian", "Armenian"),
        ("IsCJKUnifiedIdeographs", "Han"),
        ("IsCyrillic", "Cyrillic"),
        ("IsDevanagari", "Devanagari"),
        ("IsGeorgian", "Georgian"),
        ("IsGreek", "Greek"),
        ("IsHan", "Han"),
        ("IsHangulJamo", "Hangul"),
        ("IsHangulSyllables", "Hangul"),
        ("IsHebrew", "Hebrew"),
        ("IsHiragana", "Hiragana"),
        ("IsKatakana", "Katakana"),
        ("IsLatin", "Latin"),
        ("IsThai", "Thai"),
    ];

    let mut output = String::new();
    let mut index = 0;
    let mut changed = false;
    let mut in_class = false;
    let mut class_start = false;
    let mut last_class_escape = false;

    while index < pattern.len() {
        let Some(character) = pattern[index..].chars().next() else {
            break;
        };
        if character == '\\' {
            let rest = &pattern[index + 1..];
            let Some(next) = rest.chars().next() else {
                output.push('\\');
                index += 1;
                continue;
            };
            if next == '\\' {
                output.push_str("\\\\");
                index += 2;
                class_start = false;
                last_class_escape = false;
                continue;
            }
            if matches!(next, 'p' | 'P')
                && let Some(inner) = rest[1..].strip_prefix('{')
                && let Some(close) = inner.find('}')
            {
                let name = &inner[..close];
                let consumed = 2 + 1 + close + 1;
                if let Some((_, mapped)) = PROPERTIES.iter().find(|(from, _)| *from == name) {
                    output.push('\\');
                    output.push(next);
                    output.push('{');
                    output.push_str(mapped);
                    output.push('}');
                    changed = true;
                } else {
                    output.push_str(&pattern[index..index + consumed]);
                }
                index += consumed;
                class_start = false;
                last_class_escape = in_class;
                continue;
            }
            output.push('\\');
            output.push(next);
            index += 1 + next.len_utf8();
            class_start = false;
            last_class_escape =
                in_class && matches!(next, 's' | 'S' | 'd' | 'D' | 'w' | 'W' | 'x' | 'u' | 'U');
            continue;
        }

        if in_class {
            if class_start && character == '^' {
                output.push(character);
            } else if character == ']' && class_start {
                output.push_str("\\]");
                changed = true;
                class_start = false;
            } else if character == ']' {
                in_class = false;
                class_start = false;
                output.push(character);
            } else if character == '[' {
                output.push_str("\\[");
                changed = true;
                class_start = false;
            } else if character == '-' && last_class_escape {
                output.push_str("\\-");
                changed = true;
                class_start = false;
            } else {
                output.push(character);
                class_start = false;
            }
            last_class_escape = false;
        } else if character == '[' {
            in_class = true;
            class_start = true;
            last_class_escape = false;
            output.push(character);
        } else {
            output.push(character);
        }
        index += character.len_utf8();
    }

    if !changed {
        return Cow::Borrowed(pattern);
    }
    Cow::Owned(output)
}

/// Replaces every match, stopping when the output would pass `limit` bytes.
pub(super) fn replace_all_bounded(
    regex: &Regex,
    input: &str,
    replacement: &str,
    limit: usize,
    deadline: Option<Instant>,
) -> Result<String, ReplaceError> {
    let mut output = String::new();
    let mut last_end = 0;

    for captures in regex.captures_iter(input) {
        check_deadline(deadline)?;
        let captures = captures.map_err(ReplaceError::Regex)?;
        let Some(full) = captures.get(0) else {
            continue;
        };
        let start = full.start();
        let end = full.end();
        if start < last_end {
            continue;
        }
        append_limited(&mut output, &input[last_end..start], limit)?;
        append_replacement(regex, &mut output, replacement, &captures, limit)?;
        last_end = end;
    }

    check_deadline(deadline)?;
    append_limited(&mut output, &input[last_end..], limit)?;
    Ok(output)
}

fn check_deadline(deadline: Option<Instant>) -> Result<(), ReplaceError> {
    if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
        return Err(ReplaceError::DeadlineExceeded);
    }
    Ok(())
}

/// Expands a .NET replacement template into `output`.
///
/// Unlike `fancy-regex`'s own expansion, .NET reads `$1S` as group 1 followed
/// by `S`. Definitions use that form in titles such as `$1S$2E$3`.
fn append_replacement(
    regex: &Regex,
    output: &mut String,
    template: &str,
    captures: &Captures<'_, str>,
    limit: usize,
) -> Result<(), ReplaceError> {
    let mut rest = template;
    while let Some(first) = rest.chars().next() {
        if first != '$' {
            let end = first.len_utf8();
            append_limited(output, &rest[..end], limit)?;
            rest = &rest[end..];
            continue;
        }

        let after = &rest[1..];
        if let Some(remaining) = after.strip_prefix('$') {
            append_limited(output, "$", limit)?;
            rest = remaining;
            continue;
        }

        if let Some(inner) = after.strip_prefix('{')
            && let Some(close) = inner.find('}')
        {
            let name = &inner[..close];
            let consumed = 1 + 1 + close + 1;
            if let Some(value) = group_value(regex, captures, name) {
                append_limited(output, value, limit)?;
            } else {
                append_limited(output, &rest[..consumed], limit)?;
            }
            rest = &rest[consumed..];
            continue;
        }

        let digit_count = after
            .bytes()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        if digit_count > 0 {
            let consumed = 1 + digit_count;
            let digits = &after[..digit_count];
            if let Ok(index) = digits.parse::<usize>() {
                if index < captures.len() {
                    let value = captures.get(index).map_or("", |matched| matched.as_str());
                    append_limited(output, value, limit)?;
                } else {
                    append_limited(output, &rest[..consumed], limit)?;
                }
            } else {
                append_limited(output, &rest[..consumed], limit)?;
            }
            rest = &rest[consumed..];
            continue;
        }

        if let Some(remaining) = after.strip_prefix('&') {
            if let Some(value) = captures.get(0).map(|matched| matched.as_str()) {
                append_limited(output, value, limit)?;
            }
            rest = remaining;
            continue;
        }

        append_limited(output, "$", limit)?;
        rest = after;
    }
    Ok(())
}

fn group_value<'c>(regex: &Regex, captures: &'c Captures<'_, str>, name: &str) -> Option<&'c str> {
    if let Ok(index) = name.parse::<usize>() {
        if index >= captures.len() {
            return None;
        }
        return Some(captures.get(index).map_or("", |matched| matched.as_str()));
    }
    if !regex
        .capture_names()
        .any(|candidate| candidate == Some(name))
    {
        return None;
    }
    Some(captures.name(name).map_or("", |matched| matched.as_str()))
}

fn append_limited(output: &mut String, text: &str, limit: usize) -> Result<(), ReplaceError> {
    if output.len().saturating_add(text.len()) > limit {
        return Err(ReplaceError::OutputTooLarge);
    }
    output.push_str(text);
    Ok(())
}
