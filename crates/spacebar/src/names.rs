//! Gives the files of one message names of their own.
//!
//! Spacebar keeps the files of a message under nothing but their names, so the
//! second `image.png`, which every pasted picture is called, replaces the
//! first. Phoenix may open each file's upload in a request of its own, so the
//! names stay taken until their message goes out.

use std::sync::{
   Mutex,
   PoisonError,
};

use serde_json::Value;

/// How many names are remembered, for messages that never go out.
const MOST: usize = 256;

/// A channel's address and a name taken in it.
static TAKEN: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// What Spacebar makes of a file's name.
fn kept(name: &str) -> String {
   name
      .chars()
      .map(|letter| if letter == ' ' { '_' } else { letter })
      .filter(|letter| letter.is_ascii_alphanumeric() || matches!(letter, '.' | '_'))
      .collect()
}

fn numbered(name: &str, number: usize) -> String {
   match name.rsplit_once('.') {
      Some((stem, kind)) => format!("{stem}_{number}.{kind}"),
      None => format!("{name}_{number}"),
   }
}

/// The request at `path` to open uploads, with other names for the files whose
/// own are taken.
pub fn distinct(path: &str, body: &[u8]) -> Option<Vec<u8>> {
   let channel = path.strip_suffix("/attachments")?;
   let mut value = serde_json::from_slice::<Value>(body).ok()?;
   let mut changed = false;
   let mut taken = TAKEN.lock().unwrap_or_else(PoisonError::into_inner);
   for file in value.get_mut("files")?.as_array_mut()? {
      let Some(Value::String(name)) = file.get_mut("filename") else {
         continue;
      };
      let is_free = |name: &str| !taken.iter().any(|(at, other)| at == channel && *other == kept(name));
      if !is_free(name)
         && let Some(free) = (2..=MOST + 2).map(|number| numbered(name, number)).find(|name| is_free(name))
      {
         *name = free;
         changed = true;
      }
      taken.push((channel.to_owned(), kept(name)));
   }
   let old = taken.len().saturating_sub(MOST);
   taken.drain(..old);
   drop(taken);
   changed.then(|| serde_json::to_vec(&value).ok()).flatten()
}

/// Frees the names of a message's files, which goes out to `path`.
pub fn free(path: &str, body: &[u8]) {
   if memchr::memmem::find(body, b"\"uploaded_filename\"").is_none() {
      return;
   }
   let Some((channel, _)) = path.rsplit_once('/') else {
      return;
   };
   let Ok(value) = serde_json::from_slice::<Value>(body) else {
      return;
   };
   let files = value.get("attachments").or_else(|| value.pointer("/message/attachments"));
   let sent: Vec<&str> = files
      .and_then(Value::as_array)
      .into_iter()
      .flatten()
      .filter_map(|file| file.get("uploaded_filename")?.as_str()?.rsplit('/').next())
      .collect();
   TAKEN
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .retain(|(at, name)| at != channel || !sent.contains(&name.as_str()));
}

#[cfg(test)]
mod tests {
   use serde_json::{
      Value,
      json,
   };

   use super::{
      distinct,
      free,
   };

   fn opened(path: &str, names: &[&str]) -> Vec<String> {
      let files: Vec<Value> = names.iter().map(|name| json!({ "filename": name, "file_size": 1 })).collect();
      let body = json!({ "files": files });
      let sent = distinct(path, body.to_string().as_bytes()).map_or(body, |sent| serde_json::from_slice(&sent).unwrap());
      sent["files"].as_array().unwrap().iter().map(|file| file["filename"].as_str().unwrap().to_owned()).collect()
   }

   #[test]
   fn pasted_pictures_get_their_own_names() {
      let path = "https://names.test/api/v9/channels/1/attachments";
      assert_eq!(opened(path, &["image.png", "image.png", "a b.png"]), ["image.png", "image_2.png", "a b.png"]);
      assert_eq!(opened(path, &["image.png"]), ["image_3.png"]);
      assert_eq!(opened(path, &["a_b.png", "é.png", "ö.png"]), ["a_b_2.png", "é.png", "ö_2.png"]);
      assert_eq!(opened("https://names.test/api/v9/channels/2/attachments", &["image.png"]), ["image.png"]);

      let message = json!({ "attachments": [
         { "id": "0", "uploaded_filename": "1/CLOUD_9/0/image.png" },
         { "id": "1", "uploaded_filename": "1/CLOUD_9/1/image_2.png" },
      ] });
      free("https://names.test/api/v9/channels/1/messages", message.to_string().as_bytes());
      assert_eq!(opened(path, &["image.png", "image.png"]), ["image.png", "image_2.png"]);
   }
}
