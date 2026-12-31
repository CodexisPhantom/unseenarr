//! HTML entity encode and decode filters matching .NET `WebUtility`.

use super::html_entities::ENTITIES;

/// Decodes named and numeric HTML entities.
pub(super) fn decode(input: &str) -> String {
    if !input.contains('&') {
        return input.to_owned();
    }

    let mut output = String::with_capacity(input.len());
    let mut index = 0;

    while index < input.len() {
        let Some(character) = input[index..].chars().next() else {
            break;
        };
        if character != '&' {
            output.push(character);
            index += character.len_utf8();
            continue;
        }

        let rest = &input[index + 1..];
        let entity_length = rest
            .char_indices()
            .find_map(|(offset, ch)| match ch {
                ';' => Some(Some(offset)),
                '&' => Some(None),
                _ => None,
            })
            .flatten();

        let Some(entity_length) = entity_length else {
            output.push('&');
            index += 1;
            continue;
        };

        let entity = &rest[..entity_length];
        let consumed = 1 + entity_length + 1;

        if entity_length > 1 && entity.starts_with('#') {
            let number = if entity.as_bytes().get(1) == Some(&b'x')
                || entity.as_bytes().get(1) == Some(&b'X')
            {
                let digits = &entity[2..];
                (digits.bytes().all(|byte| byte.is_ascii_hexdigit()))
                    .then(|| u32::from_str_radix(digits, 16).ok())
                    .flatten()
            } else {
                let digits = &entity[1..];
                (digits.bytes().all(|byte| byte.is_ascii_digit()))
                    .then(|| digits.parse::<u32>().ok())
                    .flatten()
            };
            if let Some(character) = number.and_then(char::from_u32) {
                output.push(character);
                index += consumed;
                continue;
            }
        } else {
            match ENTITIES.binary_search_by(|(name, _)| (*name).cmp(entity)) {
                Ok(position) => {
                    output.push(ENTITIES[position].1);
                    index += consumed;
                    continue;
                }
                Err(_) => {
                    output.push_str(&input[index..index + consumed]);
                    index += consumed;
                    continue;
                }
            }
        }

        output.push('&');
        index += 1;
    }

    output
}

/// Encodes the characters `WebUtility.HtmlEncode` encodes.
pub(super) fn encode(input: &str, limit: usize) -> Result<String, ()> {
    let mut output = String::new();
    for character in input.chars() {
        match character {
            '<' => push_bounded(&mut output, "&lt;", limit)?,
            '>' => push_bounded(&mut output, "&gt;", limit)?,
            '"' => push_bounded(&mut output, "&quot;", limit)?,
            '\'' => push_bounded(&mut output, "&#39;", limit)?,
            '&' => push_bounded(&mut output, "&amp;", limit)?,
            character
                if ('\u{a0}'..='\u{ff}').contains(&character) || u32::from(character) > 0xffff =>
            {
                let numeric = u32::from(character).to_string();
                push_bounded(&mut output, "&#", limit)?;
                push_bounded(&mut output, &numeric, limit)?;
                push_bounded(&mut output, ";", limit)?;
            }
            character => {
                if output.len().saturating_add(character.len_utf8()) > limit {
                    return Err(());
                }
                output.push(character);
            }
        }
    }
    Ok(output)
}

fn push_bounded(output: &mut String, text: &str, limit: usize) -> Result<(), ()> {
    if output.len().saturating_add(text.len()) > limit {
        return Err(());
    }
    output.push_str(text);
    Ok(())
}
