use std::fs;
use std::path::Path;

fn check_test_code(path: &Path, code: &str) {
    let compact: String = code
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect();
    for method in ["Initialize", "Start", "open_input", "open_timed_input"] {
        for prefix in [".", "::"] {
            assert!(
                !compact.contains(&format!("{prefix}{method}(")),
                "real stream call in test code: {} ({method})",
                path.display()
            );
        }
    }
}

fn check_source(path: &Path, source: &str) {
    // Check inline test items too. Out-of-line test modules live in tests.rs.
    for item in source.split("#[cfg(test)]").skip(1) {
        for (index, character) in item.char_indices() {
            if character == ';' {
                check_test_code(path, &item[..=index]);
                break;
            }
            if character == '{' {
                let mut depth = 1;
                let end = item[index + 1..]
                    .char_indices()
                    .find_map(|(offset, character)| {
                        match character {
                            '{' => depth += 1,
                            '}' => depth -= 1,
                            _ => {}
                        }
                        (depth == 0).then_some(index + 1 + offset)
                    })
                    .expect("unclosed #[cfg(test)] block");
                check_test_code(path, &item[..=end]);
                break;
            }
        }
    }
}

fn scan(path: &Path, test_tree: bool) {
    for entry in fs::read_dir(path).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            scan(&path, test_tree || path.ends_with("tests"));
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            let source = fs::read_to_string(&path).unwrap();
            if test_tree || path.ends_with("tests.rs") {
                check_test_code(&path, &source);
            } else {
                check_source(&path, &source);
            }
        }
    }
}

#[test]
fn tests_do_not_open_or_start_real_streams() {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    scan(&crate_dir.join("tests"), true);
    scan(&crate_dir.join("src"), false);
}

#[test]
#[should_panic(expected = "open_timed_input")]
fn rejects_timed_device_entry() {
    check_test_code(Path::new("sample.rs"), concat!("host . ", "open_timed_input (callback)"));
}
