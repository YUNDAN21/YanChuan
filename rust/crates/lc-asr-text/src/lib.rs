//! Text-only grouping and subtitle layout for recognition results.

mod semantic;
mod subtitles;
mod unicode;

pub use semantic::{SemanticGrouper, join_fragments};
pub use subtitles::{SubtitleCue, SubtitleSplitter};

use lc_pycompat::ignorecase_matches;

fn matches_ignorecase(text: &[char], pattern: &str) -> bool {
    text.len() == pattern.len()
        && text.iter().zip(pattern.chars()).all(|(&actual, letter)| {
            if letter.is_ascii_alphabetic() {
                ignorecase_matches(letter).contains(&actual)
            } else {
                actual == letter
            }
        })
}
