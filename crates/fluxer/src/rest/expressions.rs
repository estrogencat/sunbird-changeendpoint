//! Emojis and stickers of servers.

use serde_json::{Map, Value, json};

use super::{Ask, Reply, Route, each, ok, said};
use crate::{
   Answer,
   convert::guild::{emoji, sticker},
   json::{id_at, items, kept, text},
   settings::proto::from_base64,
};

pub(super) const ROUTES: &[Route] = &[
   ("GET", "/guilds/{id}/emojis", |ask| Ok(ok(each(&ask.get(&ask.call.path)?, emoji)))),
   ("POST", "/guilds/{id}/emojis", create_emoji),
   ("PATCH", "/guilds/{id}/emojis/{id}", edit_emoji),
   ("DELETE", "/guilds/{id}/emojis/{id}", |ask| ask.same()),
   ("GET", "/guilds/{id}/stickers", stickers),
   ("POST", "/guilds/{id}/stickers", create_sticker),
   ("PATCH", "/guilds/{id}/stickers/{id}", edit_sticker),
   ("DELETE", "/guilds/{id}/stickers/{id}", |ask| ask.same()),
   ("GET", "/stickers/{id}", one_sticker),
];

const NO_PICTURE: &str = "A sticker on Fluxer has to be a picture (PNG, APNG, GIF or WebP) of up to 512 KB.";
/// For when nothing of Phoenix's form arrives.
const NOT_HERE: &str = "Stickers can't be added to Fluxer from here yet. Add it on the Fluxer website instead.";
/// The biggest sticker Fluxer takes.
const STICKER_BYTES: usize = 512 << 10;

fn create_emoji(ask: &Ask) -> Reply {
   let up = Value::Object(kept(&ask.call.body, &["name", "image"]));
   Ok(Answer::of(201, emoji(&ask.send("POST", &ask.call.path, Some(&up))?)))
}

fn edit_emoji(ask: &Ask) -> Reply {
   let up = Value::Object(kept(&ask.call.body, &["name"]));
   Ok(ok(emoji(&ask.send("PATCH", &ask.call.path, Some(&up))?)))
}

fn stickers(ask: &Ask) -> Reply {
   Ok(ok(each(&ask.get(&ask.call.path)?, |held| sticker(held, ask.id(0)))))
}

/// What Phoenix says about a sticker, with its one line of tags as a list.
fn sticker_up(change: &Value) -> Map<String, Value> {
   let mut out = kept(change, &["name"]);
   if let Some(about) = change.get("description") {
      out.insert("description".to_owned(), json!(about.as_str().filter(|about| !about.is_empty())));
   }
   let tags: Vec<&str> = match change.get("tags") {
      Some(Value::String(tags)) => tags.split(',').collect(),
      _ => items(change, "tags").filter_map(Value::as_str).collect(),
   };
   let tags: Vec<String> = tags
      .into_iter()
      .map(|tag| tag.trim().chars().take(30).collect())
      .filter(|tag: &String| !tag.is_empty())
      .take(10)
      .collect();
   if change.get("tags").is_some() {
      out.insert("tags".to_owned(), json!(tags));
   }
   out
}

/// The picture of a new sticker as a data address, from the base64 of the file
/// in Phoenix's form.
fn picture_up(body: &Value) -> Option<String> {
   let file = text(body, "file")?;
   let bytes = from_base64(file)?;
   let kind = match bytes.as_slice() {
      [0x89, b'P', b'N', b'G', ..] => "image/png",
      [b'G', b'I', b'F', b'8', ..] => "image/gif",
      [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => "image/webp",
      [0xFF, 0xD8, 0xFF, ..] => "image/jpeg",
      _ => return None,
   };
   (bytes.len() <= STICKER_BYTES).then(|| format!("data:{kind};base64,{file}"))
}

fn create_sticker(ask: &Ask) -> Reply {
   if !ask.call.body.is_object() {
      return Err(said(NOT_HERE));
   }
   let picture = picture_up(&ask.call.body).ok_or_else(|| said(NO_PICTURE))?;
   let mut up = sticker_up(&ask.call.body);
   up.insert("image".to_owned(), json!(picture));
   up.entry("tags").or_insert_with(|| json!([]));
   let made = ask.send("POST", &ask.call.path, Some(&Value::Object(up)))?;
   Ok(Answer::of(201, sticker(&made, ask.id(0))))
}

/// The server and what is known of sticker `id`.
fn known(ask: &Ask, id: u64) -> Option<(u64, Value)> {
   ask.state().guilds.iter().find_map(|(&guild, held)| {
      let held = held.stickers.iter().find(|held| id_at(held, "id") == Some(id))?;
      Some((guild, held.clone()))
   })
}

fn edit_sticker(ask: &Ask) -> Reply {
   let mut up = sticker_up(&ask.call.body);
   // Fluxer wants all of it with every change
   if let Some((_, held)) = known(ask, ask.id(1)) {
      for key in ["name", "description", "tags"] {
         if let Some(now) = held.get(key).filter(|now| now.as_str() != Some("")) {
            up.entry(key).or_insert_with(|| now.clone());
         }
      }
   }
   Ok(ok(sticker(&ask.send("PATCH", &ask.call.path, Some(&Value::Object(up)))?, ask.id(0))))
}

fn one_sticker(ask: &Ask) -> Reply {
   if let Some((guild, held)) = known(ask, ask.id(0)) {
      return Ok(ok(sticker(&held, guild)));
   }
   Ok(ok(sticker(&ask.get(&format!("/stickers/{}/metadata", ask.part(0)))?, 0)))
}

#[cfg(test)]
mod tests {
   use serde_json::{Value, json};

   use crate::rest::testing::{Fake, call};

   #[test]
   fn manages_emojis() {
      let held = json!({ "id": "13", "name": "blob", "animated": false, "nsfw": false });
      let fake = Fake::new(&[
         ("GET /guilds/10/emojis", 200, json!([held])),
         ("POST /guilds/10/emojis", 200, held.clone()),
         ("PATCH /guilds/10/emojis/13", 200, held),
      ]);
      assert_eq!(fake.serve(&call("GET", "/guilds/10/emojis", &Value::Null)).body[0]["available"], true);
      let body = json!({ "name": "blob", "image": "data:image/png;base64,AA", "roles": [] });
      assert_eq!(fake.serve(&call("POST", "/guilds/10/emojis", &body)).status, 201);
      assert_eq!(fake.asked()[1].1, json!({ "name": "blob", "image": "data:image/png;base64,AA" }));
      fake.serve(&call("PATCH", "/guilds/10/emojis/13", &json!({ "name": "x", "roles": [] })));
      assert_eq!(fake.asked()[2].1, json!({ "name": "x" }));
      assert_eq!(fake.serve(&call("DELETE", "/guilds/10/emojis/13", &Value::Null)).status, 204);
   }

   #[test]
   fn adds_a_sticker_from_a_form() {
      let made = json!({ "id": "31", "name": "hi", "description": "", "tags": ["wave"], "animated": false });
      let fake = Fake::new(&[("POST /guilds/10/stickers", 200, made)]);
      let form = "--m\r\nContent-Disposition: form-data; name=\"name\"\r\n\r\nhi\r\n\
         --m\r\nContent-Disposition: form-data; name=\"tags\"\r\n\r\nwave\r\n\
         --m\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.gif\"\r\n\r\nGIF89a\r\n--m--\r\n";
      let answer = fake.serve(&crate::Call::of("POST", "/guilds/10/stickers", form.as_bytes()));
      assert_eq!((answer.status, &answer.body["tags"], &answer.body["guild_id"]), (201, &json!("wave"), &json!("10")));
      assert_eq!(fake.only().1, json!({ "name": "hi", "tags": ["wave"], "image": "data:image/gif;base64,R0lGODlh" }));
      // not a picture
      let odd = json!({ "name": "x", "tags": "a", "file": "eyJ2IjoxfQ==" });
      let refused = fake.serve(&call("POST", "/guilds/10/stickers", &odd));
      assert!(refused.status == 400 && refused.body["message"].as_str().unwrap().contains("512 KB"));
      let unseen = fake.serve(&call("POST", "/guilds/10/stickers", &Value::Null));
      assert!(unseen.body["message"].as_str().unwrap().contains("website"));
      assert_eq!(fake.asked().len(), 1);
   }

   #[test]
   fn manages_stickers() {
      let held = json!({ "id": "30", "name": "wave", "description": "", "tags": ["a", "b"], "animated": false });
      let fake = Fake::new(&[
         ("GET /guilds/10/stickers", 200, json!([held])),
         ("PATCH /guilds/10/stickers/30", 200, held),
         ("GET /stickers/31/metadata", 200, json!({ "id": "31", "guild_id": "9", "name": "s", "animated": true, "allow_cloning": true })),
      ]);
      let out = fake.serve(&call("GET", "/guilds/10/stickers", &Value::Null)).body;
      assert_eq!((&out[0]["tags"], &out[0]["guild_id"]), (&json!("a,b"), &json!("10")));
      fake.serve(&call("PATCH", "/guilds/10/stickers/30", &json!({ "description": "", "tags": "c, d,," })));
      assert_eq!(fake.asked()[1].1, json!({ "name": "wave", "description": null, "tags": ["c", "d"] }));
      assert_eq!(fake.serve(&call("POST", "/guilds/10/stickers", &Value::Null)).status, 400);
      assert_eq!(fake.serve(&call("GET", "/stickers/30", &Value::Null)).body["guild_id"], "10");
      assert_eq!(fake.asked().len(), 2);
      let other = fake.serve(&call("GET", "/stickers/31", &Value::Null)).body;
      assert_eq!((&other["guild_id"], &other["format_type"]), (&json!("9"), &json!(4)));
   }
}
