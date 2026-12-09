use lc_pycompat::{
    JsonOptions, float_repr, ignorecase_matches, is_alnum, is_space, is_word_boundary,
    is_word_char, json_dumps, json_dumps_float, lstrip, py_int, round_half_even,
    round_half_even_i64, round_ndigits, rstrip, strip,
};
use serde_json::Value;

#[test]
fn integer_rounding_matches_python() {
    let vectors = include_bytes!("fixtures/integer_round.le");
    let (records, remainder) = vectors.as_chunks::<24>();
    assert!(remainder.is_empty());
    for record in records {
        let x = f64::from_le_bytes(record[..8].try_into().unwrap());
        let rounded = f64::from_le_bytes(record[8..16].try_into().unwrap());
        let truncated = i64::from_le_bytes(record[16..].try_into().unwrap());
        assert_eq!(
            round_half_even(x).to_bits(),
            rounded.to_bits(),
            "round({x:?})"
        );
        assert_eq!(round_half_even_i64(x), rounded as i64, "round_i64({x:?})");
        assert_eq!(py_int(x), truncated, "int({x:?})");
    }
}

#[test]
fn decimal_rounding_matches_python_bits() {
    let vectors = include_bytes!("fixtures/round_ndigits.le");
    let (records, remainder) = vectors.as_chunks::<20>();
    assert!(remainder.is_empty());
    for record in records {
        let x = f64::from_le_bytes(record[..8].try_into().unwrap());
        let digits = i32::from_le_bytes(record[8..12].try_into().unwrap());
        let expected = u64::from_le_bytes(record[12..].try_into().unwrap());
        assert_eq!(
            round_ndigits(x, digits).to_bits(),
            expected,
            "round({x:?}, {digits})"
        );
    }
}

#[test]
fn float_repr_matches_python_bytes() {
    let mut vectors = include_bytes!("fixtures/float_repr.le").as_slice();
    while !vectors.is_empty() {
        let x = f64::from_le_bytes(vectors[..8].try_into().unwrap());
        let end = 9 + usize::from(vectors[8]);
        let expected = std::str::from_utf8(&vectors[9..end]).unwrap();
        assert_eq!(float_repr(x), expected, "repr of {:#018x}", x.to_bits());
        vectors = &vectors[end..];
    }
}

#[test]
fn character_predicates_match_python() {
    let vectors = include_bytes!("fixtures/characters.le");
    let (records, remainder) = vectors.as_chunks::<5>();
    assert!(remainder.is_empty());
    for record in records {
        let code = u32::from_le_bytes(record[..4].try_into().unwrap());
        let character = char::from_u32(code).unwrap();
        let actual = u8::from(is_space(character))
            | (u8::from(is_alnum(character)) << 1)
            | (u8::from(is_word_char(character)) << 2);
        assert_eq!(actual, record[4], "U+{code:04X}");
    }
}

#[test]
fn ignorecase_matches_python_for_every_ascii_letter() {
    let expected: Value = serde_json::from_str(include_str!("fixtures/ignorecase.json")).unwrap();
    for (letter, matches) in expected.as_object().unwrap() {
        let letter = letter.chars().next().unwrap();
        let matches: Vec<char> = serde_json::from_value(matches.clone()).unwrap();
        assert_eq!(ignorecase_matches(letter), matches, "letter {letter:?}");
    }
    assert!(ignorecase_matches('0').is_empty());
    assert!(ignorecase_matches('K').is_empty());
}

#[test]
fn strips_match_python() {
    let vectors: Vec<[String; 4]> =
        serde_json::from_str(include_str!("fixtures/strips.json")).unwrap();
    for [text, both, left, right] in vectors {
        assert_eq!(strip(&text), both);
        assert_eq!(lstrip(&text), left);
        assert_eq!(rstrip(&text), right);
    }
}

#[test]
fn word_boundaries_match_python() {
    let vectors: Vec<(String, String, bool)> =
        serde_json::from_str(include_str!("fixtures/boundaries.json")).unwrap();
    for (left, right, expected) in vectors {
        assert_eq!(
            is_word_boundary(left.chars().next(), right.chars().next()),
            expected
        );
    }
}

#[test]
fn json_dumps_matches_python_bytes() {
    let vectors: Value = serde_json::from_str(include_str!("fixtures/dumps.json")).unwrap();
    for case in vectors["cases"].as_array().unwrap() {
        let settings = &case[0];
        let separators = settings["separators"]
            .as_array()
            .map(|items| (items[0].as_str().unwrap(), items[1].as_str().unwrap()));
        let options = JsonOptions {
            ensure_ascii: settings["ensure_ascii"].as_bool().unwrap(),
            indent: settings["indent"].as_i64().map(|indent| indent as i32),
            separators,
            sort_keys: settings["sort_keys"].as_bool().unwrap(),
            allow_nan: settings["allow_nan"].as_bool().unwrap(),
        };
        assert_eq!(
            json_dumps(&vectors["value"], options).unwrap(),
            case[1].as_str().unwrap()
        );
    }
    for case in vectors["scalars"].as_array().unwrap() {
        assert_eq!(
            json_dumps(&case[0], JsonOptions::default()).unwrap(),
            case[1].as_str().unwrap()
        );
    }
}

#[test]
fn json_dumps_checks_nonfinite_floats_before_value_conversion() {
    for (value, token) in [
        (f64::NAN, "NaN"),
        (f64::INFINITY, "Infinity"),
        (f64::NEG_INFINITY, "-Infinity"),
    ] {
        assert_eq!(json_dumps_float(value, true).unwrap(), token);
        assert!(json_dumps_float(value, false).is_err());
    }
    let parsed: Value = serde_json::from_str("[1e9999, -1e9999]").unwrap();
    assert_eq!(
        json_dumps(&parsed, JsonOptions::default()).unwrap(),
        "[Infinity, -Infinity]"
    );
    let strict = JsonOptions {
        allow_nan: false,
        ..JsonOptions::default()
    };
    assert!(json_dumps(&parsed, strict).is_err());
}
