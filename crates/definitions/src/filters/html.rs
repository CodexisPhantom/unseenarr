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
                u32::from_str_radix(&entity[2..], 16).ok()
            } else {
                entity[1..].parse::<u32>().ok()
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
pub(super) fn encode(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    for character in input.chars() {
        match character {
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '"' => output.push_str("&quot;"),
            '\'' => output.push_str("&#39;"),
            '&' => output.push_str("&amp;"),
            character
                if ('\u{a0}'..='\u{ff}').contains(&character) || u32::from(character) > 0xffff =>
            {
                output.push_str("&#");
                output.push_str(&u32::from(character).to_string());
                output.push(';');
            }
            character => output.push(character),
        }
    }
    output
}
