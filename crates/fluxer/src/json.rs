//! Small helpers for payloads.

use serde_json::{Map, Value};

/// The id in `value`, which may be a string or a number.
#[must_use]
pub fn id(value: &Value) -> Option<u64> {
   value.as_str().map_or_else(|| value.as_u64(), |text| text.parse().ok())
}

/// The id at `key` of `value`.
#[must_use]
pub fn id_at(value: &Value, key: &str) -> Option<u64> {
   id(value.get(key)?)
}

#[must_use]
pub fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
   value.get(key)?.as_str()
}

/// The items of the list at `key`, none when there is no list.
pub fn items<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
   value.get(key).and_then(Value::as_array).into_iter().flatten()
}

/// The items of the list at `key`, each through `change`.
#[must_use]
pub fn mapped(value: &Value, key: &str, change: impl FnMut(&Value) -> Value) -> Value {
   Value::Array(items(value, key).map(change).collect())
}

/// `keys` of `value` that are there and not null.
#[must_use]
pub fn kept(value: &Value, keys: &[&str]) -> Map<String, Value> {
   keys
      .iter()
      .filter_map(|key| {
         value.get(key).filter(|found| !found.is_null()).map(|found| ((*key).to_owned(), found.clone()))
      })
      .collect()
}

/// `keys` of `value` that are there, null included.
#[must_use]
pub fn given(value: &Value, keys: &[&str]) -> Map<String, Value> {
   keys
      .iter()
      .filter_map(|key| value.get(key).map(|found| ((*key).to_owned(), found.clone())))
      .collect()
}

/// A decoded part of a query.
#[must_use]
pub fn unescape(text: &str) -> String {
   let bytes = text.as_bytes();
   let mut out = Vec::with_capacity(bytes.len());
   let mut at = 0;
   while at < bytes.len() {
      let coded = (bytes[at] == b'%')
         .then(|| text.get(at + 1..at + 3))
         .flatten()
         .and_then(|hex| u8::from_str_radix(hex, 16).ok());
      if let Some(byte) = coded {
         out.push(byte);
         at += 3;
      } else {
         out.push(if bytes[at] == b'+' { b' ' } else { bytes[at] });
         at += 1;
      }
   }
   String::from_utf8_lossy(&out).into_owned()
}

/// `text` for a query or a part of a path.
#[must_use]
pub fn escape(text: &str) -> String {
   use std::fmt::Write as _;
   let mut out = String::with_capacity(text.len());
   for byte in text.bytes() {
      if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
         out.push(char::from(byte));
      } else {
         let _ = write!(out, "%{byte:02X}");
      }
   }
   out
}

#[cfg(test)]
mod tests {
   use super::{escape, unescape};

   #[test]
   fn escapes_and_back() {
      let text = "añ b/c?&=+%41";
      assert_eq!(unescape(&escape(text)), text);
      assert_eq!(unescape("100%"), "100%");
   }
}
