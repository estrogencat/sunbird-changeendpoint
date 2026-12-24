//! The account itself, other people, friends, DMs and notes.

use serde_json::{Map, Value, json};

use super::{Ask, Reply, Route, each, ok, said};
use crate::{
   Answer,
   convert::{
      channel::channel,
      people,
      user,
   },
   json::{given, id, id_at, items, kept, text},
};

pub(super) const ROUTES: &[Route] = &[
   ("GET", "/users/@me", |ask| me(ask, "GET", None)),
   ("PATCH", "/users/@me", edit_me),
   ("PATCH", "/users/@me/profile", edit_profile),
   ("GET", "/users/{id}", |ask| Ok(ok(user::user(&ask.get(&ask.call.path)?)))),
   ("GET", "/users/{id}/profile", profile),
   ("GET", "/users/@me/profile", profile),
   ("GET", "/users/{id}/relationships", mutual_friends),
   ("GET", "/users/@me/channels", dms),
   ("POST", "/users/@me/channels", open_dm),
   ("GET", "/users/@me/relationships", friends),
   ("POST", "/users/@me/relationships", add_by_name),
   ("PUT", "/users/@me/relationships/{id}", add_or_block),
   ("PATCH", "/users/@me/relationships/{id}", nickname),
   ("DELETE", "/users/@me/relationships/{id}", |ask| ask.same()),
   ("DELETE", "/users/@me/relationships", turn_down_all),
   ("PUT", "/users/@me/relationships/{id}/ignore", |_| Err(said(NO_IGNORING))),
   ("GET", "/users/@me/notes", |ask| Ok(ok(ask.get("/users/@me/notes")?))),
   ("GET", "/users/@me/notes/{id}", note),
   ("PUT", "/users/@me/notes/{id}", edit_note),
];

const PASSWORD: &str =
   "Change your password on the Fluxer website. You'll have to sign in here again after that.";
const NO_IGNORING: &str = "Fluxer can't ignore people. You can block them instead.";

const BLOCKED: u64 = 2;
const INCOMING: u64 = 3;

/// Asks for something that is answered with the account's own user, and keeps
/// that.
fn own(ask: &Ask, method: &str, body: Option<&Value>) -> Result<Value, Answer> {
   let mut held = ask.send(method, "/users/@me", body)?;
   if let Value::Object(held) = &mut held {
      held.remove("token");
   }
   ask.state().apply("USER_UPDATE", &held);
   Ok(held)
}

fn me(ask: &Ask, method: &str, body: Option<&Value>) -> Reply {
   let mut out = user::me(&own(ask, method, body)?);
   if out.get("locale").is_none()
      && let Some(locale) = text(&ask.state().settings, "locale")
   {
      out["locale"] = json!(locale);
   }
   Ok(ok(out))
}

fn edit_me(ask: &Ask) -> Reply {
   // Fluxer ends every login over it, and the new one couldn't be passed on
   if text(&ask.call.body, "new_password").is_some_and(|new| !new.is_empty()) {
      return Err(Answer::of(400, json!({
         "code": 50_035,
         "message": PASSWORD,
         "errors": { "new_password": { "_errors": [{ "code": "ELSEWHERE", "message": PASSWORD }] } },
      })));
   }
   me(ask, "PATCH", Some(&user::me_up(&ask.call.body)))
}

fn edit_profile(ask: &Ask) -> Reply {
   let held = own(ask, "PATCH", Some(&user::me_up(&ask.call.body)))?;
   let shown = people::profile(&json!({ "user": held, "user_profile": held }), &ask.state());
   Ok(ok(shown.get("user_profile").cloned().unwrap_or_default()))
}

/// Fluxer's profile of `who`. It keeps those of strangers to itself, so they
/// only get a name and a picture.
fn profile_of(ask: &Ask, who: &str, query: &str) -> Result<Value, Answer> {
   match ask.get(&format!("/users/{who}/profile{query}")) {
      Err(refused) if refused.status == 403 => {
         ask.get(&format!("/users/{who}")).map(|user| json!({ "user": user })).map_err(|_| refused)
      },
      other => other,
   }
}

fn profile(ask: &Ask) -> Reply {
   let who = if ask.parts.is_empty() { ask.account.user.to_string() } else { ask.part(0).to_owned() };
   let guild = ask.call.param("guild_id").and_then(|guild| guild.parse::<u64>().ok());
   let on = |keys: &[&str]| keys.iter().any(|key| ask.call.param(key) == Some("true"));
   let mut wanted: Vec<String> = Vec::new();
   wanted.extend(guild.map(|guild| format!("guild_id={guild}")));
   for (wants, name) in [
      (on(&["with_mutual_guilds"]), "with_mutual_guilds"),
      (on(&["with_mutual_friends", "with_mutual_friends_count"]), "with_mutual_friends"),
   ] {
      if wants {
         wanted.push(format!("{name}=true"));
      }
   }
   let query = if wanted.is_empty() { String::new() } else { format!("?{}", wanted.join("&")) };
   let mut held = profile_of(ask, &who, &query)?;
   // Phoenix needs to know which server these are for
   if let Some(guild) = guild {
      for key in ["guild_member", "guild_member_profile"] {
         if let Some(Value::Object(own)) = held.get_mut(key) {
            own.insert("guild_id".to_owned(), json!(guild.to_string()));
         }
      }
   }
   Ok(ok(people::profile(&held, &ask.state())))
}

fn mutual_friends(ask: &Ask) -> Reply {
   let held = profile_of(ask, ask.part(0), "?with_mutual_friends=true")?;
   let shown = people::profile(&held, &ask.state());
   Ok(ok(shown.get("mutual_friends").cloned().unwrap_or_else(|| json!([]))))
}

fn dms(ask: &Ask) -> Reply {
   let list = ask.get("/users/@me/channels")?;
   let held = list.as_array().map_or(&[][..], Vec::as_slice);
   Ok(ok(ask.with(|state| {
      for dm in held {
         state.apply("CHANNEL_UPDATE", dm);
      }
      held.iter().filter_map(|dm| channel(dm, state)).collect()
   })))
}

fn open_dm(ask: &Ask) -> Reply {
   let body = &ask.call.body;
   let mut who: Vec<u64> = items(body, "recipients").filter_map(id).chain(id_at(body, "recipient_id")).collect();
   who.sort_unstable();
   who.dedup();
   who.retain(|&who| who != ask.account.user);
   // to Fluxer a list always means a group
   let up = match who[..] {
      [one] => json!({ "recipient_id": one.to_string() }),
      _ => json!({ "recipients": who.iter().map(u64::to_string).collect::<Vec<_>>() }),
   };
   let held = ask.send("POST", "/users/@me/channels", Some(&up))?;
   ask.with(|state| {
      state.apply("CHANNEL_CREATE", &held);
      channel(&held, state).map(ok).ok_or_else(Answer::unknown)
   })
}

fn friends(ask: &Ask) -> Reply {
   let list = ask.get("/users/@me/relationships")?;
   Ok(ok(ask.with(|state| each(&list, |held| people::relationship(held, state)))))
}

fn add_by_name(ask: &Ask) -> Reply {
   let body = &ask.call.body;
   let typed = text(body, "username").unwrap_or_default().trim();
   let (name, tag) = typed.rsplit_once('#').map_or((typed, None), |(name, tag)| (name, Some(tag)));
   let mut up = Map::new();
   up.insert("username".to_owned(), json!(name));
   let tag = id_at(body, "discriminator").or_else(|| tag?.parse().ok());
   if let Some(tag) = tag.filter(|&tag| tag > 0) {
      up.insert("discriminator".to_owned(), json!(format!("{tag:04}")));
   }
   ask.send("POST", "/users/@me/relationships", Some(&Value::Object(up)))?;
   Ok(Answer::empty())
}

fn add_or_block(ask: &Ask) -> Reply {
   let path = &ask.call.path;
   if id_at(&ask.call.body, "type") == Some(BLOCKED) {
      ask.send("PUT", path, Some(&json!({ "type": BLOCKED })))?;
      return Ok(Answer::empty());
   }
   let asked = ask.state().relationships.get(&ask.id(0)).and_then(|held| id_at(held, "type")) == Some(INCOMING);
   // Fluxer accepts with one and asks with the other
   ask.send(if asked { "PUT" } else { "POST" }, path, Some(&json!({})))?;
   Ok(Answer::empty())
}

fn nickname(ask: &Ask) -> Reply {
   ask.send("PATCH", &ask.call.path, Some(&Value::Object(given(&ask.call.body, &["nickname"]))))?;
   Ok(Answer::empty())
}

fn turn_down_all(ask: &Ask) -> Reply {
   // anything but the requests from others stays
   if ask.call.param("relationship_type").and_then(|kind| kind.parse().ok()) != Some(INCOMING) {
      return Err(Answer::unknown());
   }
   ask.send("POST", "/users/@me/relationships/bulk-ignore", Some(&json!({ "filter": "all" })))?;
   Ok(Answer::empty())
}

fn note(ask: &Ask) -> Reply {
   let held = ask.get(&ask.call.path)?;
   Ok(ok(json!({
      "note": text(&held, "note").unwrap_or_default(),
      "user_id": ask.account.user.to_string(),
      "note_user_id": ask.part(0),
   })))
}

fn edit_note(ask: &Ask) -> Reply {
   let note = kept(&ask.call.body, &["note"]);
   let note = note.get("note").and_then(Value::as_str).filter(|note| !note.is_empty());
   ask.send("PUT", &ask.call.path, Some(&json!({ "note": note })))?;
   Ok(Answer::empty())
}

#[cfg(test)]
mod tests {
   use serde_json::{Value, json};

   use crate::rest::testing::{Fake, call};

   #[test]
   fn shows_and_edits_the_account() {
      let held = json!({ "id": "1", "username": "me", "bio": "new", "token": "flx_not_real", "premium_type": 0, "email": "a@b.test" });
      let fake = Fake::new(&[("GET /users/@me", 200, held.clone()), ("PATCH /users/@me", 200, held)]);
      let out = fake.serve(&call("GET", "/users/@me?with_analytics_token=true", &Value::Null)).body;
      assert_eq!((&out["id"], &out["locale"]), (&json!("1"), &json!("de")));
      let out = fake.serve(&call("PATCH", "/users/@me", &json!({ "bio": "new", "flags": 0 })));
      assert_eq!((out.status, &fake.asked()[1].1), (200, &json!({ "bio": "new" })));
      assert!(out.body.get("token").is_none());
      assert_eq!(fake.account.state().me["bio"], "new");
      assert!(fake.account.state().me.get("token").is_none());
      let out = fake.serve(&call("PATCH", "/users/@me/profile", &json!({ "bio": "new" })));
      assert_eq!((&out.body["bio"], &out.body["pronouns"]), (&json!("new"), &json!("")));
      let password = json!({ "password": "example-old", "new_password": "example-new" });
      assert_eq!(fake.serve(&call("PATCH", "/users/@me", &password)).status, 400);
      assert_eq!(fake.asked().len(), 3);
   }

   #[test]
   fn shows_profiles() {
      let path = "GET /users/2/profile?guild_id=10&with_mutual_guilds=true&with_mutual_friends=true";
      let fake = Fake::new(&[(path, 200, json!({
         "user": { "id": "2" }, "user_profile": { "bio": null }, "guild_member": { "roles": ["12"], "user": { "id": "2" } },
         "guild_member_profile": { "bio": "b" }, "mutual_friends": [{ "id": "3" }], "mutual_guilds": [{ "id": "10", "nick": null }],
      }))]);
      let asked = "/users/2/profile?type=popout&with_mutual_guilds=true&with_mutual_friends=false&with_mutual_friends_count=true&guild_id=10";
      let out = fake.serve(&call("GET", asked, &Value::Null)).body;
      assert_eq!((&out["user"]["username"], &out["mutual_friends_count"]), (&json!("two"), &json!(1)));
      assert_eq!((&out["guild_member_profile"]["guild_id"], &out["guild_member"]["guild_id"]), (&json!("10"), &json!("10")));
   }

   #[test]
   fn shows_strangers() {
      let fake = Fake::new(&[
         ("GET /users/9/profile", 403, json!({ "code": "MISSING_ACCESS" })),
         ("GET /users/9", 200, json!({ "id": "9", "username": "nine" })),
         ("GET /users/9/profile?with_mutual_friends=true", 403, json!({ "code": "MISSING_ACCESS" })),
      ]);
      let out = fake.serve(&call("GET", "/users/9/profile", &Value::Null));
      assert_eq!((out.status, &out.body["user"]["username"], &out.body["badges"]), (200, &json!("nine"), &json!([])));
      assert_eq!(fake.serve(&call("GET", "/users/9/relationships", &Value::Null)).body, json!([]));
      let gone = Fake::new(&[
         ("GET /users/8/profile", 403, json!({ "code": "MISSING_ACCESS" })),
         ("GET /users/8", 404, json!({ "code": "UNKNOWN_USER" })),
      ]);
      assert_eq!(gone.serve(&call("GET", "/users/8/profile", &Value::Null)).status, 403);
   }

   #[test]
   fn opens_dms_and_groups() {
      let dm = json!({ "id": "22", "type": 1, "last_message_id": null, "recipients": [{ "id": "3", "username": "three" }] });
      let fake = Fake::new(&[
         ("POST /users/@me/channels", 200, dm.clone()),
         ("GET /users/@me/channels", 200, json!([dm, { "id": "1", "type": 999 }])),
      ]);
      let out = fake.serve(&call("POST", "/users/@me/channels", &json!({ "recipients": ["3"] })));
      assert_eq!((&out.body["id"], &fake.only().1), (&json!("22"), &json!({ "recipient_id": "3" })));
      assert!(fake.account.state().dms.contains_key(&22));
      fake.serve(&call("POST", "/users/@me/channels", &json!({ "recipients": ["3", "2", "1", "3"] })));
      assert_eq!(fake.asked()[1].1, json!({ "recipients": ["2", "3"] }));
      fake.serve(&call("POST", "/users/@me/channels", &json!({ "recipient_id": "3" })));
      assert_eq!(fake.asked()[2].1, json!({ "recipient_id": "3" }));
      let list = fake.serve(&call("GET", "/users/@me/channels", &Value::Null)).body;
      assert_eq!(list.as_array().unwrap().len(), 1);
   }

   #[test]
   fn makes_friends() {
      let fake = Fake::new(&[]);
      for (body, up) in [
         (json!({ "username": "two", "discriminator": null }), json!({ "username": "two" })),
         (json!({ "username": "two#0042", "discriminator": null }), json!({ "username": "two", "discriminator": "0042" })),
         (json!({ "username": "two", "discriminator": 42 }), json!({ "username": "two", "discriminator": "0042" })),
      ] {
         assert_eq!(fake.serve(&call("POST", "/users/@me/relationships", &body)).status, 204);
         assert_eq!(fake.asked().last().unwrap().1, up);
      }
      for (who, body, method, up) in [
         ("3", json!({}), "PUT", json!({})),
         ("2", json!({ "confirm_stranger_request": true }), "POST", json!({})),
         ("2", json!({ "type": 2 }), "PUT", json!({ "type": 2 })),
         ("3", json!({ "type": 2 }), "PUT", json!({ "type": 2 })),
      ] {
         fake.serve(&call("PUT", &format!("/users/@me/relationships/{who}"), &body));
         assert_eq!(*fake.asked().last().unwrap(), (format!("{method} /users/@me/relationships/{who}"), up));
      }
      fake.serve(&call("PATCH", "/users/@me/relationships/2", &json!({ "nickname": null })));
      assert_eq!(fake.asked().last().unwrap().1, json!({ "nickname": null }));
      let before = fake.asked().len();
      assert_eq!(fake.serve(&call("PUT", "/users/@me/relationships/2/ignore", &json!({}))).status, 400);
      assert_eq!(fake.serve(&call("DELETE", "/users/@me/relationships?relationship_type=1", &Value::Null)).status, 404);
      assert_eq!(fake.asked().len(), before);
      fake.serve(&call("DELETE", "/users/@me/relationships?relationship_type=3", &Value::Null));
      assert_eq!(fake.asked().last().unwrap().1, json!({ "filter": "all" }));
   }

   #[test]
   fn keeps_notes() {
      let fake = Fake::new(&[("GET /users/@me/notes/2", 200, json!({ "note": "hi" })), ("GET /users/@me/notes/3", 404, json!({ "code": "UNKNOWN_USER" }))]);
      let out = fake.serve(&call("GET", "/users/@me/notes/2", &Value::Null)).body;
      assert_eq!(out, json!({ "note": "hi", "user_id": "1", "note_user_id": "2" }));
      let none = fake.serve(&call("GET", "/users/@me/notes/3", &Value::Null));
      assert_eq!((none.status, &none.body["code"]), (404, &json!(10013)));
      fake.serve(&call("PUT", "/users/@me/notes/2", &json!({ "note": "" })));
      assert_eq!(fake.asked()[2].1, json!({ "note": null }));
   }
}
