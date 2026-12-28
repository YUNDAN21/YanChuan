use std::error::Error;
use std::fmt::{self, Write as _};

use serde_json::Value;

use crate::float_repr;

/// Options corresponding to Python json.dumps. Separator order is item, key.
#[derive(Debug, Clone, Copy)]
pub struct JsonOptions<'a> {
    pub ensure_ascii: bool,
    pub indent: Option<i32>,
    pub separators: Option<(&'a str, &'a str)>,
    pub sort_keys: bool,
    pub allow_nan: bool,
}

impl Default for JsonOptions<'_> {
    fn default() -> Self {
        Self {
            ensure_ascii: true,
            indent: None,
            separators: None,
            sort_keys: false,
            allow_nan: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JsonDumpError;

impl fmt::Display for JsonDumpError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Out of range float values are not JSON compliant")
    }
}

impl Error for JsonDumpError {}

/// Encode a JSON value in the style of Python json.dumps. JSON Value cannot
/// store NaN or infinity directly. Check raw floats before constructing a
/// Value when their non-finite state needs to be preserved.
pub fn json_dumps(value: &Value, options: JsonOptions<'_>) -> Result<String, JsonDumpError> {
    let separators = options.separators.unwrap_or(match options.indent {
        Some(_) => (",", ": "),
        None => (", ", ": "),
    });
    let mut encoder = Encoder {
        output: String::new(),
        options,
        separators,
    };
    encoder.value(value, 0)?;
    Ok(encoder.output)
}

/// Encode a float directly, including values outside the JSON Value domain.
pub fn json_dumps_float(value: f64, allow_nan: bool) -> Result<String, JsonDumpError> {
    if value.is_finite() {
        return Ok(float_repr(value));
    }
    if !allow_nan {
        return Err(JsonDumpError);
    }
    Ok(if value.is_nan() {
        "NaN"
    } else if value.is_sign_negative() {
        "-Infinity"
    } else {
        "Infinity"
    }
    .into())
}

struct Encoder<'a> {
    output: String,
    options: JsonOptions<'a>,
    separators: (&'a str, &'a str),
}

impl Encoder<'_> {
    fn value(&mut self, value: &Value, depth: usize) -> Result<(), JsonDumpError> {
        match value {
            Value::Null => self.output.push_str("null"),
            Value::Bool(value) => self.output.push_str(if *value { "true" } else { "false" }),
            Value::Number(number) => {
                let decimal = number.as_str();
                if decimal.contains(['.', 'e', 'E']) {
                    let float: f64 = decimal.parse().expect("valid JSON number");
                    self.output
                        .push_str(&json_dumps_float(float, self.options.allow_nan)?);
                } else {
                    self.output.push_str(decimal);
                }
            }
            Value::String(text) => self.string(text),
            Value::Array(items) => {
                self.output.push('[');
                for (index, item) in items.iter().enumerate() {
                    self.before_item(index, depth);
                    self.value(item, depth + 1)?;
                }
                if !items.is_empty() {
                    self.newline(depth);
                }
                self.output.push(']');
            }
            Value::Object(map) => {
                self.output.push('{');
                if self.options.sort_keys {
                    let mut items: Vec<_> = map.iter().collect();
                    items.sort_unstable_by_key(|&(key, _)| key);
                    for (index, (key, value)) in items.into_iter().enumerate() {
                        self.entry(index, key, value, depth)?;
                    }
                } else {
                    for (index, (key, value)) in map.iter().enumerate() {
                        self.entry(index, key, value, depth)?;
                    }
                }
                if !map.is_empty() {
                    self.newline(depth);
                }
                self.output.push('}');
            }
        }
        Ok(())
    }

    fn entry(
        &mut self,
        index: usize,
        key: &str,
        value: &Value,
        depth: usize,
    ) -> Result<(), JsonDumpError> {
        self.before_item(index, depth);
        self.string(key);
        self.output.push_str(self.separators.1);
        self.value(value, depth + 1)
    }

    fn before_item(&mut self, index: usize, depth: usize) {
        if index != 0 {
            self.output.push_str(self.separators.0);
        }
        self.newline(depth + 1);
    }

    fn newline(&mut self, depth: usize) {
        if let Some(indent) = self.options.indent {
            self.output.push('\n');
            self.output
                .extend(std::iter::repeat_n(' ', depth * indent.max(0) as usize));
        }
    }

    fn string(&mut self, text: &str) {
        self.output.push('"');
        for character in text.chars() {
            match character {
                '"' => self.output.push_str("\\\""),
                '\\' => self.output.push_str("\\\\"),
                '\u{0008}' => self.output.push_str("\\b"),
                '\t' => self.output.push_str("\\t"),
                '\n' => self.output.push_str("\\n"),
                '\u{000c}' => self.output.push_str("\\f"),
                '\r' => self.output.push_str("\\r"),
                character
                    if character < ' ' || (self.options.ensure_ascii && character >= '\u{7f}') =>
                {
                    for unit in character.encode_utf16(&mut [0; 2]) {
                        write!(self.output, "\\u{unit:04x}").expect("write to String");
                    }
                }
                character => self.output.push(character),
            }
        }
        self.output.push('"');
    }
}
