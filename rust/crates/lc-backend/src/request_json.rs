use std::fmt;

use serde::de::{DeserializeSeed, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use serde_json::{Map, Value};

pub(crate) fn parse(line: &[u8]) -> serde_json::Result<Value> {
    let raw: &RawValue = serde_json::from_slice(line)?;
    parse_value(raw, 0)
}

// Use deserialize_map on actual objects. With arbitrary_precision,
// Value::deserialize otherwise treats one legal JSON key as a number marker.
fn parse_value(raw: &RawValue, depth: usize) -> serde_json::Result<Value> {
    if depth > 128 {
        return Err(serde::de::Error::custom("JSON nesting limit exceeded"));
    }
    match raw.get().as_bytes()[0] {
        b'{' => ObjectSeed(depth).deserialize(&mut serde_json::Deserializer::from_str(raw.get())),
        b'[' => {
            let items: Vec<&RawValue> = serde_json::from_str(raw.get())?;
            items
                .into_iter()
                .map(|item| parse_value(item, depth + 1))
                .collect()
        }
        _ => Value::deserialize(&mut serde_json::Deserializer::from_str(raw.get())),
    }
}

struct ObjectSeed(usize);

impl<'de> DeserializeSeed<'de> for ObjectSeed {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for ObjectSeed {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut fields: A) -> Result<Value, A::Error> {
        let mut object = Map::new();
        while let Some((key, raw)) = fields.next_entry::<String, &'de RawValue>()? {
            let value = parse_value(raw, self.0 + 1).map_err(serde::de::Error::custom)?;
            object.insert(key, value);
        }
        Ok(Value::Object(object))
    }
}
