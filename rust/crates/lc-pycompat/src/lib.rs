//! Python 3.12 numeric, Unicode, and JSON behavior used by the ASR pipeline.

mod floats;
mod json;
mod tables;

pub use floats::{float_repr, py_int, round_half_even, round_half_even_i64, round_ndigits};
pub use json::{JsonDumpError, JsonOptions, json_dumps, json_dumps_float};

fn in_ranges(character: char, ranges: &[(u32, u32)]) -> bool {
    let code = u32::from(character);
    let index = ranges.partition_point(|&(_, last)| last < code);
    ranges.get(index).is_some_and(|&(first, _)| first <= code)
}

pub fn is_space(character: char) -> bool {
    in_ranges(character, tables::SPACE)
}

pub fn is_alnum(character: char) -> bool {
    in_ranges(character, tables::ALNUM)
}

pub fn is_word_char(character: char) -> bool {
    character == '_' || is_alnum(character)
}

/// The Unicode regex boundary between adjacent characters (or string edges).
pub fn is_word_boundary(left: Option<char>, right: Option<char>) -> bool {
    left.is_some_and(is_word_char) != right.is_some_and(is_word_char)
}

pub fn strip(text: &str) -> &str {
    text.trim_matches(is_space)
}

pub fn lstrip(text: &str) -> &str {
    text.trim_start_matches(is_space)
}

pub fn rstrip(text: &str) -> &str {
    text.trim_end_matches(is_space)
}

/// Unicode characters matched by one ASCII letter under Python re.IGNORECASE.
/// Returns an empty set for inputs outside ASCII A–Z and a–z.
pub fn ignorecase_matches(letter: char) -> &'static [char] {
    if letter.is_ascii_alphabetic() {
        tables::IGNORECASE[(letter.to_ascii_lowercase() as usize) - ('a' as usize)]
    } else {
        &[]
    }
}
