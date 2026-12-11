//! Add advice to common deserialization errors without changing what parses.

use anyhow::Result;
use serde::de::DeserializeOwned;

pub(super) fn parse<T: DeserializeOwned>(text: &str) -> Result<T> {
    toml::from_str(text).map_err(|error| {
        let hint = suggestion(error.message());
        let error = anyhow::Error::new(error);
        match hint {
            Some(hint) => error.context(hint),
            None => error,
        }
    })
}

// TOML exposes Serde's message, but not its expected fields or types as data.
// Match only the forms we recognize; any other diagnostic passes through.
fn suggestion(message: &str) -> Option<String> {
    if let Some(field) = message.strip_prefix("unknown field `") {
        let (field, expected) = field.split_once("`, expected ")?;
        let key = closest_key(field, expected)?;
        return Some(format!("try the key `{key}`"));
    }
    let (_, expected) = message
        .strip_prefix("invalid type: ")?
        .rsplit_once(", expected ")?;
    let example = match expected {
        "u8" | "u16" | "u32" | "u64" | "usize" => "integer such as `5` (without quotes)",
        "a boolean" => "boolean such as `true` (without quotes)",
        "a string" | "path string" => "string such as `\"text\"`",
        "a sequence" => "array such as `[]`",
        _ => return None,
    };
    Some(format!("try a TOML {example}"))
}

fn closest_key<'a>(field: &str, expected: &'a str) -> Option<&'a str> {
    const MAX_EDITS: usize = 2;
    let bare_key = |key: &str| {
        !key.is_empty()
            && key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    };
    if !bare_key(field) {
        return None;
    }
    let (keys, separator) = match expected.strip_prefix("one of ") {
        Some(keys) => (keys, "`, `"),
        None => (expected, "` or `"),
    };
    let keys = keys.strip_prefix('`')?.strip_suffix('`')?;
    let mut closest = None;
    let mut best = MAX_EDITS + 1;
    for key in keys.split(separator) {
        if !bare_key(key) {
            return None;
        }
        // Don't compute edit distance on an arbitrarily long misspelling.
        if field.len().abs_diff(key.len()) > MAX_EDITS {
            continue;
        }
        let edits = strsim::osa_distance(field, key);
        if edits < best {
            best = edits;
            closest = Some(key);
        } else if edits == best {
            closest = None;
        }
    }
    closest
}
