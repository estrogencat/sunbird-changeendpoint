//! Servers and their roles.

use serde_json::{Map, Value, json};

use super::{Ask, Reply, Route, each, ok, order};
use crate::{
   Answer,
   convert::guild::{flat, guild_up, role, role_up},
   json::{given, id_at, items, kept, text},
   state::Guild,
};

pub(super) const ROUTES: &[Route] = &[
   ("GET", "/users/@me/guilds", list),
   ("DELETE", "/users/@me/guilds/{id}", |ask| ask.same()),
   ("POST", "/guilds", create),
   ("GET", "/guilds/{id}", |ask| Ok(ok(flat(&ask.get(&ask.call.path)?)))),
   ("PATCH", "/guilds/{id}", edit),
   ("POST", "/guilds/{id}/delete", delete),
   ("DELETE", "/guilds/{id}", delete),
   ("GET", "/guilds/{id}/basic", basic),
   ("GET", "/guilds/{id}/preview", basic),
   ("GET", "/guilds/{id}/profile", card),
   ("GET", "/guilds/{id}/vanity-url", vanity),
   ("PATCH", "/guilds/{id}/vanity-url", edit_vanity),
   ("GET", "/guilds/{id}/roles", |ask| Ok(ok(each(&ask.get(&ask.call.path)?, role)))),
   ("POST", "/guilds/{id}/roles", create_role),
   ("PATCH", "/guilds/{id}/roles", reorder_roles),
   ("GET", "/guilds/{id}/roles/member-counts", |ask| Ok(ok(ask.get(&ask.call.path)?))),
   ("PATCH", "/guilds/{id}/roles/{id}", edit_role),
   ("DELETE", "/guilds/{id}/roles/{id}", |ask| ask.same()),
];

/// Features Phoenix gets to hear of only so that it shows what is there, or
/// that Fluxer doesn't have.
const MADE_UP: [&str; 7] =
   ["ANIMATED_BANNER", "ANIMATED_ICON", "BANNER", "COMMUNITY", "INVITE_SPLASH", "NEWS", "ROLE_ICONS"];

fn list(ask: &Ask) -> Reply {
   let list = ask.get(&format!("/users/@me/guilds{}", ask.query(200, &["before", "after", "with_counts"])))?;
   let own = ask.account.user;
   Ok(ok(each(&list, |held| {
      let mut out = flat(held);
      out["owner"] = json!(id_at(&out, "owner_id") == Some(own));
      out
   })))
}

fn create(ask: &Ask) -> Reply {
   let made = ask.send("POST", "/guilds", Some(&Value::Object(kept(&ask.call.body, &["name", "icon"]))))?;
   Ok(Answer::of(201, flat(&made)))
}

fn edit(ask: &Ask) -> Reply {
   let body = &ask.call.body;
   let mut change = guild_up(body);
   let (owner, features) = ask.state().guilds.get(&ask.id(0)).map_or((None, Value::Null), |held| {
      (held.field("owner_id").and_then(crate::json::id), held.field("features").cloned().unwrap_or_default())
   });
   // Fluxer has a path of its own for giving a server away
   let heir = id_at(body, "owner_id").filter(|&heir| Some(heir) != owner);
   if let Some(heir) = heir {
      let mut up = kept(&change, &["password", "mfa_method", "mfa_code"]);
      up.insert("new_owner_id".to_owned(), json!(heir.to_string()));
      let path = format!("{}/transfer-ownership", ask.call.path);
      return Ok(ok(flat(&ask.send("POST", &path, Some(&Value::Object(up)))?)));
   }
   if let Some(Value::Array(wanted)) = change.get_mut("features") {
      let has = |feature: &Value| features.as_array().is_some_and(|held| held.contains(feature));
      wanted.retain(|feature| has(feature) || !feature.as_str().is_some_and(|name| MADE_UP.contains(&name)));
   }
   Ok(ok(flat(&ask.send("PATCH", &ask.call.path, Some(&change))?)))
}

fn delete(ask: &Ask) -> Reply {
   let proof = kept(&guild_up(&ask.call.body), &["password", "mfa_method", "mfa_code"]);
   ask.send("POST", &format!("/guilds/{}/delete", ask.part(0)), Some(&Value::Object(proof)))?;
   Ok(Answer::empty())
}

/// What `make` says of a server the account is in. Fluxer has nothing for
/// others.
fn known(ask: &Ask, make: impl FnOnce(&Guild) -> Value) -> Reply {
   ask.state().guilds.get(&ask.id(0)).map(|held| ok(make(held))).ok_or_else(Answer::unknown)
}

fn online(held: &Guild) -> u64 {
   held.field("online_count").and_then(Value::as_u64).unwrap_or(0)
}

fn basic(ask: &Ask) -> Reply {
   known(ask, |held| {
      let mut out = flat(&held.fields);
      out["approximate_member_count"] = json!(held.members());
      out["approximate_presence_count"] = json!(online(held));
      out
   })
}

/// The card with a server's name, pictures and numbers.
fn card(ask: &Ask) -> Reply {
   known(ask, |held| {
      let shown = flat(&held.fields);
      json!({
         "id": shown["id"],
         "name": text(&shown, "name").unwrap_or_default(),
         "icon_hash": text(&shown, "icon"),
         "description": null,
         "online_count": online(held),
         "member_count": held.members(),
         "custom_banner_hash": text(&shown, "banner"),
         "banner_hash": null,
         "brand_color_primary": null,
         "features": shown["features"],
         "premium_tier": shown["premium_tier"],
         "premium_subscription_count": shown["premium_subscription_count"],
         "visibility": 1,
         "traits": [],
         "game_application_ids": [],
         "game_activity": {},
         "tag": null,
         "badge": 0,
         "badge_hash": "",
         "badge_color_primary": "#FF0000",
         "badge_color_secondary": "#800000",
      })
   })
}

fn vanity_shown(held: &Value) -> Answer {
   ok(json!({ "code": text(held, "code"), "uses": id_at(held, "uses").unwrap_or(0) }))
}

fn vanity(ask: &Ask) -> Reply {
   Ok(vanity_shown(&ask.get(&ask.call.path)?))
}

fn edit_vanity(ask: &Ask) -> Reply {
   let code = Value::Object(given(&ask.call.body, &["code"]));
   Ok(vanity_shown(&ask.send("PATCH", &ask.call.path, Some(&code))?))
}

fn create_role(ask: &Ask) -> Reply {
   let mut up = role_up(&ask.call.body, None);
   let mut later = Map::new();
   if let Value::Object(up) = &mut up {
      up.entry("name").or_insert_with(|| json!("new role"));
      // a new role doesn't take these
      for key in ["hoist", "mentionable"] {
         if up.remove(key) == Some(Value::Bool(true)) {
            later.insert(key.to_owned(), json!(true));
         }
      }
   }
   let mut made = ask.send("POST", &ask.call.path, Some(&up))?;
   if let Some(id) = id_at(&made, "id").filter(|_| !later.is_empty())
      && let Ok(changed) = ask.send("PATCH", &format!("{}/{id}", ask.call.path), Some(&Value::Object(later)))
   {
      made = changed;
   }
   Ok(ok(role(&made)))
}

fn edit_role(ask: &Ask) -> Reply {
   let change = ask.with(|state| {
      role_up(&ask.call.body, state.guilds.get(&ask.id(0)).and_then(|guild| guild.roles.get(&ask.id(1))))
   });
   Ok(ok(role(&ask.send("PATCH", &ask.call.path, Some(&change))?)))
}

fn reorder_roles(ask: &Ask) -> Reply {
   let wrapped = json!({ "roles": ask.call.body });
   let moves: Vec<Value> = items(&wrapped, "roles")
      // everyone's role is always the last
      .filter(|change| id_at(change, "id") != Some(ask.id(0)))
      .filter(|change| change.get("position").is_some_and(Value::is_u64))
      .map(|change| Value::Object(kept(change, &["id", "position"])))
      .collect();
   let moves = Value::Array(moves);
   ask.send("PATCH", &ask.call.path, Some(&moves))?;
   let roles = ask
      .with(|state| state.guilds.get(&ask.id(0)).map(|guild| order::roles(&moves, &guild.roles)))
      .unwrap_or_default();
   Ok(ok(roles.iter().map(role).collect()))
}

#[cfg(test)]
mod tests {
   use serde_json::{Value, json};

   use crate::rest::testing::{Fake, call};

   #[test]
   fn lists_and_creates_servers() {
      let fake = Fake::new(&[
         ("GET /users/@me/guilds?with_counts=true", 200, json!([{ "id": "10", "name": "ten", "owner_id": "1", "permissions": "8" }])),
         ("POST /guilds", 200, json!({ "id": "50", "name": "new" })),
      ]);
      let out = fake.serve(&call("GET", "/users/@me/guilds?with_counts=true", &Value::Null)).body;
      assert_eq!((&out[0]["owner"], &out[0]["permissions"]), (&json!(true), &json!("8")));
      let body = json!({ "name": "new", "icon": null, "channels": [], "guild_template_code": "x" });
      let out = fake.serve(&call("POST", "/guilds", &body));
      assert_eq!((out.status, &out.body["id"], &fake.asked()[1].1), (201, &json!("50"), &json!({ "name": "new" })));
   }

   #[test]
   fn edits_a_server() {
      let fake = Fake::new(&[
         ("PATCH /guilds/10", 200, json!({ "id": "10", "name": "x" })),
         ("POST /guilds/10/transfer-ownership", 200, json!({ "id": "10", "owner_id": "2" })),
      ]);
      let body = json!({ "name": "x", "owner_id": "1", "features": ["INVITES_DISABLED", "BANNER", "NEWS", "DISCOVERABLE"] });
      assert_eq!(fake.serve(&call("PATCH", "/guilds/10", &body)).body["name"], "x");
      assert_eq!(fake.only().1, json!({ "name": "x", "features": ["INVITES_DISABLED", "DISCOVERABLE"] }));
      let out = fake.serve(&call("PATCH", "/guilds/10", &json!({ "owner_id": "2", "code": "123456" })));
      assert_eq!(out.body["owner_id"], "2");
      assert_eq!(fake.asked()[1].1, json!({ "new_owner_id": "2", "mfa_method": "totp", "mfa_code": "123456" }));
   }

   #[test]
   fn leaves_and_deletes() {
      let fake = Fake::new(&[]);
      assert_eq!(fake.serve(&call("DELETE", "/users/@me/guilds/10", &json!({ "lurking": false }))).status, 204);
      assert_eq!(fake.serve(&call("DELETE", "/guilds/10", &Value::Null)).status, 204);
      assert_eq!(fake.serve(&call("POST", "/guilds/10/delete", &json!({}))).status, 204);
      let asked: Vec<String> = fake.asked().into_iter().map(|(what, _)| what).collect();
      assert_eq!(asked, ["DELETE /users/@me/guilds/10", "POST /guilds/10/delete", "POST /guilds/10/delete"]);
   }

   #[test]
   fn describes_known_servers() {
      let fake = Fake::new(&[]);
      let out = fake.serve(&call("GET", "/guilds/10/profile", &Value::Null)).body;
      assert_eq!((&out["name"], &out["member_count"], &out["custom_banner_hash"]), (&json!("ten"), &json!(3), &json!("abcd")));
      let out = fake.serve(&call("GET", "/guilds/10/basic", &Value::Null)).body;
      assert_eq!((&out["name"], &out["approximate_presence_count"]), (&json!("ten"), &json!(2)));
      assert_eq!(fake.serve(&call("GET", "/guilds/99/basic", &Value::Null)).status, 404);
      assert_eq!(fake.asked().len(), 0);
   }

   #[test]
   fn makes_and_changes_roles() {
      let made = json!({ "id": "14", "name": "new role", "color": 0, "permissions": "0", "hoist": false });
      let fake = Fake::new(&[
         ("POST /guilds/10/roles", 200, made),
         ("PATCH /guilds/10/roles/14", 200, json!({ "id": "14", "hoist": true })),
         ("PATCH /guilds/10/roles/12", 200, json!({ "id": "12", "name": "mod" })),
      ]);
      let out = fake.serve(&call("POST", "/guilds/10/roles", &json!({ "hoist": true, "mentionable": false }))).body;
      assert_eq!(out["hoist"], true);
      assert_eq!(fake.asked()[0].1, json!({ "name": "new role" }));
      assert_eq!(fake.asked()[1].1, json!({ "hoist": true }));
      fake.serve(&call("PATCH", "/guilds/10/roles/12", &json!({ "permissions": "8" })));
      assert_eq!(fake.asked()[2].1, json!({ "permissions": (8_u64 | 1 << 54).to_string() }));
   }

   #[test]
   fn reorders_roles() {
      let fake = Fake::new(&[]);
      let body = json!([{ "id": "10", "position": 0 }, { "id": "12", "position": 2 }, { "id": "13", "position": 1 }, { "id": "x" }]);
      let out = fake.serve(&call("PATCH", "/guilds/10/roles", &body));
      let ids: Vec<&Value> = out.body.as_array().unwrap().iter().map(|role| &role["id"]).collect();
      assert_eq!((out.status, json!(ids)), (200, json!(["10", "13", "12"])));
      assert_eq!(fake.only().1, json!([{ "id": "12", "position": 2 }, { "id": "13", "position": 1 }]));
   }
}
