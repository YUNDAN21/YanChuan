//! Differential tests against the Python 3.12 Unicode 15.0.0 fixtures.

#[allow(dead_code)]
#[path = "../src/unicode_data.rs"]
mod unicode_data;

use unicode_data::{is_printable, nfkc, nfkc_casefold};

const SCALARS: &str = include_str!("fixtures/step3/unicode_scalars.txt");
const SEQUENCES: &str = include_str!("fixtures/step3/unicode_sequences.txt");
const NONPRINTABLE: &str = include_str!("fixtures/step3/unicode_nonprintable.txt");
const SCALAR_COUNT: usize = 1_112_064;

fn rows(fixture: &str) -> impl Iterator<Item = &str> {
    fixture.lines().filter(|line| !line.starts_with('#'))
}

fn codepoint(hex: &str) -> u32 {
    u32::from_str_radix(hex, 16).unwrap()
}

fn decode(sequence: &str) -> String {
    sequence
        .split_whitespace()
        .map(|hex| char::from_u32(codepoint(hex)).unwrap())
        .collect()
}

fn scalars() -> impl Iterator<Item = char> {
    (0..=0x10_FFFF).filter_map(char::from_u32)
}

#[test]
fn all_unicode_scalars_match_python_normalization() {
    let mut changes = rows(SCALARS)
        .map(|line| {
            let [code, normalized, folded] =
                line.split(';').collect::<Vec<_>>().try_into().unwrap();
            (codepoint(code), decode(normalized), decode(folded))
        })
        .peekable();

    for character in scalars() {
        let mut buffer = [0; 4];
        let input: &str = character.encode_utf8(&mut buffer);
        if changes
            .peek()
            .is_some_and(|(code, _, _)| *code == u32::from(character))
        {
            let (_, normalized, folded) = changes.next().unwrap();
            assert!(
                normalized != input || folded != input,
                "identity row for U+{:04X}",
                u32::from(character)
            );
            assert_eq!(
                nfkc(input),
                normalized,
                "NFKC U+{:04X}",
                u32::from(character)
            );
            assert_eq!(
                nfkc_casefold(input),
                folded,
                "NFKC + casefold U+{:04X}",
                u32::from(character)
            );
        } else {
            assert_eq!(nfkc(input), input, "NFKC U+{:04X}", u32::from(character));
            assert_eq!(
                nfkc_casefold(input),
                input,
                "NFKC + casefold U+{:04X}",
                u32::from(character)
            );
        }
    }
    assert!(changes.next().is_none(), "unexpected scalar fixture row");
    assert_eq!(scalars().count(), SCALAR_COUNT);
}

#[test]
fn all_unicode_scalars_match_python_printability() {
    let mut ranges = rows(NONPRINTABLE)
        .map(|line| {
            let (start, end) = line.split_once(';').unwrap();
            codepoint(start)..=codepoint(end)
        })
        .peekable();
    for character in scalars() {
        let code = u32::from(character);
        while ranges.peek().is_some_and(|range| *range.end() < code) {
            ranges.next();
        }
        let expected = !ranges.peek().is_some_and(|range| range.contains(&code));
        let mut buffer = [0; 4];
        assert_eq!(
            is_printable(character.encode_utf8(&mut buffer)),
            expected,
            "isprintable U+{code:04X}"
        );
    }
}

#[test]
fn unicode_sequences_match_python() {
    for line in rows(SEQUENCES) {
        let [label, input, normalized, folded, printable] =
            line.split(';').collect::<Vec<_>>().try_into().unwrap();
        let input = decode(input);
        assert_eq!(nfkc(&input), decode(normalized), "NFKC {label} {input:?}");
        assert_eq!(
            nfkc_casefold(&input),
            decode(folded),
            "NFKC + casefold {label} {input:?}"
        );
        assert_eq!(
            is_printable(&input),
            printable == "1",
            "isprintable {label} {input:?}"
        );
    }
}
