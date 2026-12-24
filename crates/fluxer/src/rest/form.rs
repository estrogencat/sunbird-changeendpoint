//! Phoenix adds a sticker with a form, the way a file is uploaded.

use serde_json::{Map, Value, json};

use crate::settings::proto::to_base64;

/// The form Phoenix adds a sticker with, as `{name, description, tags, file}`
/// with the picture in base64. `None` for any other body.
#[must_use]
pub fn sticker_form(body: &[u8]) -> Option<Value> {
   let line = find(body, b"\r\n")?;
   let mark = body.get(..line).filter(|mark| mark.len() > 2 && mark.starts_with(b"--"))?;
   // every part ends where a line starts with the mark
   let end = [b"\r\n", mark].concat();
   let mut rest = body.get(line + 2..)?;
   let mut out = Map::new();
   loop {
      let head = find(rest, b"\r\n\r\n")?;
      let content = rest.get(head + 4..)?;
      let length = find(content, &end)?;
      let value = &content[..length];
      match part_name(&rest[..head])? {
         "file" => out.insert("file".to_owned(), json!(to_base64(value))),
         name @ ("name" | "description" | "tags") => {
            out.insert(name.to_owned(), json!(String::from_utf8_lossy(value)))
         },
         _ => None,
      };
      rest = &content[length + end.len()..];
      // the last mark has two more dashes
      if rest.starts_with(b"--") {
         break;
      }
      rest = rest.strip_prefix(b"\r\n")?;
   }
   (out.contains_key("name") && out.contains_key("file")).then_some(Value::Object(out))
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
   hay.windows(needle.len()).position(|found| found == needle)
}

/// The `name` in a part's headers.
fn part_name(head: &[u8]) -> Option<&str> {
   std::str::from_utf8(head)
      .ok()?
      .split([';', '\n'])
      .find_map(|piece| piece.trim().strip_prefix("name=\"")?.split('"').next())
}

#[cfg(test)]
mod tests {
   use serde_json::json;

   use super::sticker_form;

   #[test]
   fn reads_a_sticker_form() {
      let body = "--xyz\r\nContent-Disposition: form-data; name=\"name\"\r\n\r\nwave\r\n\
         --xyz\r\nContent-Disposition: form-data; name=\"tags\"\r\n\r\nhi\r\n\
         --xyz\r\nContent-Disposition: form-data; name=\"description\"\r\n\r\n\r\n\
         --xyz\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.png\"\r\nContent-Type: image/png\r\n\r\n\
         a\r\nb\r\n--xyz--\r\n";
      let read = sticker_form(body.as_bytes());
      assert_eq!(read, Some(json!({ "name": "wave", "tags": "hi", "description": "", "file": "YQ0KYg==" })));
   }

   #[test]
   fn leaves_other_bodies_alone() {
      let message = "--xyz\r\nContent-Disposition: form-data; name=\"payload_json\"\r\n\r\n{}\r\n--xyz--\r\n";
      for body in [message, "", "{\"a\":1}", "--xyz", "--xyz\r\n", "--xyz\r\n\r\n\r\n", "--\r\n\r\n\r\n--"] {
         assert_eq!(sticker_form(body.as_bytes()), None, "{body}");
      }
   }
}
