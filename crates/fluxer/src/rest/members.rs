//! Members of a server, and bans.

use serde_json::{Map, Value, json};

use super::{Ask, Reply, Route, each, ok};
use crate::{
   Answer,
   convert::{guild, people, user},
   json::{given, id, id_at, items, text},
   login::time,
};

pub(super) const ROUTES: &[Route] = &[
   ("GET", "/guilds/{id}/members", list),
   ("GET", "/guilds/{id}/members/@me", |ask| shown(ask, "GET", "@me", None).map(ok)),
   ("GET", "/guilds/{id}/members/{id}", |ask| shown(ask, "GET", ask.part(1), None).map(ok)),
   ("PATCH", "/guilds/{id}/members/{id}", |ask| shown(ask, "PATCH", ask.part(1), Some(&member_up(&ask.call.body, true))).map(ok)),
   ("PATCH", "/guilds/{id}/members/@me", edit_own),
   ("PATCH", "/guilds/{id}/members/@me/nick", edit_own),
   ("PATCH", "/guilds/{id}/profile/@me", edit_own_profile),
   ("DELETE", "/guilds/{id}/members/{id}", |ask| ask.same()),
   ("PUT", "/guilds/{id}/members/{id}/roles/{id}", |ask| ask.same()),
   ("DELETE", "/guilds/{id}/members/{id}/roles/{id}", |ask| ask.same()),
   ("PATCH", "/guilds/{id}/roles/{id}/members", add_to_role),
   ("GET", "/guilds/{id}/roles/{id}/member-ids", in_role),
   ("GET", "/guilds/{id}/members/search", search_by_name),
   ("POST", "/guilds/{id}/members-search", search),
   ("GET", "/guilds/{id}/bans", |ask| Ok(ok(bans(ask)?))),
   ("GET", "/guilds/{id}/bans/search", search_bans),
   ("GET", "/guilds/{id}/bans/{id}", |ask| Ok(ok(ban(&ask.get(&ask.call.path)?)))),
   ("PUT", "/guilds/{id}/bans/{id}", ban_one),
   ("DELETE", "/guilds/{id}/bans/{id}", |ask| ask.same()),
   ("POST", "/guilds/{id}/bulk-ban", ban_many),
];

/// The most results Fluxer gives at once.
const MOST: u64 = 100;

fn member(held: &Value, ask: &Ask) -> Value {
   let mut held = held.clone();
   if held.is_object() {
      held["guild_id"] = json!(ask.part(0));
   }
   guild::member(&held, &ask.state())
}

/// Asks for something about `who` that is answered with a member.
fn shown(ask: &Ask, method: &str, who: &str, body: Option<&Value>) -> Result<Value, Answer> {
   let held = ask.send(method, &format!("/guilds/{}/members/{who}", ask.part(0)), body)?;
   Ok(member(&held, ask))
}

fn list(ask: &Ask) -> Reply {
   let list = ask.get(&format!("{}{}", ask.call.path, ask.query(1000, &["after"])))?;
   Ok(ok(each(&list, |held| member(held, ask))))
}

/// A change to a member. Only someone else's roles can be set.
fn member_up(change: &Value, roles: bool) -> Value {
   let mut out = given(change, &[
      "nick",
      "avatar",
      "banner",
      "bio",
      "pronouns",
      "accent_color",
      "communication_disabled_until",
      "channel_id",
   ]);
   for key in ["mute", "deaf"] {
      if let Some(on) = change.get(key).filter(|on| on.is_boolean()) {
         out.insert(key.to_owned(), on.clone());
      }
   }
   if roles && change.get("roles").is_some_and(Value::is_array) {
      let all = items(change, "roles").filter_map(id).map(|role| json!(role.to_string())).collect();
      out.insert("roles".to_owned(), all);
   }
   Value::Object(out)
}

fn edit_own(ask: &Ask) -> Reply {
   shown(ask, "PATCH", "@me", Some(&member_up(&ask.call.body, false))).map(ok)
}

fn edit_own_profile(ask: &Ask) -> Reply {
   let path = format!("/guilds/{}/members/@me", ask.part(0));
   let mut held = ask.send("PATCH", &path, Some(&member_up(&ask.call.body, false)))?;
   // Fluxer may leave out what it only shows in profiles
   if let (Value::Object(held), Value::Object(sent)) = (&mut held, given(&ask.call.body, &["bio", "pronouns", "accent_color"]).into()) {
      for (key, value) in sent {
         held.entry(key).or_insert(value);
      }
      held.insert("guild_id".to_owned(), json!(ask.part(0)));
   }
   let shown = people::profile(&json!({ "guild_member_profile": held }), &ask.state());
   Ok(ok(shown.get("guild_member_profile").cloned().unwrap_or_default()))
}

fn add_to_role(ask: &Ask) -> Reply {
   let mut out = Map::new();
   for who in items(&ask.call.body, "member_ids").filter_map(id) {
      let path = format!("/guilds/{}/members/{who}", ask.part(0));
      ask.send("PUT", &format!("{path}/roles/{}", ask.part(1)), None)?;
      if let Ok(held) = ask.get(&path) {
         out.insert(who.to_string(), member(&held, ask));
      }
   }
   Ok(ok(Value::Object(out)))
}

fn found(ask: &Ask, wanted: &Value) -> Result<Value, Answer> {
   ask.send("POST", &format!("/guilds/{}/members-search", ask.part(0)), Some(wanted))
}

fn in_role(ask: &Ask) -> Reply {
   let found = found(ask, &json!({ "role_ids": [ask.part(1)], "limit": MOST }))?;
   Ok(ok(items(&found, "members").filter_map(|hit| id_at(hit, "user_id")).map(|who| json!(who.to_string())).collect()))
}

/// A search result as a member. Fluxer leaves out the picture.
fn hit(held: &Value, ask: &Ask) -> Option<Value> {
   let who = id_at(held, "user_id")?;
   let mut user = json!({ "id": who.to_string() });
   for key in ["username", "discriminator", "global_name"] {
      if let Some(text) = text(held, key) {
         user[key] = json!(text);
      }
   }
   if held.get("is_bot").and_then(Value::as_bool) == Some(true) {
      user["bot"] = json!(true);
   }
   let known = ask.state().user(who).and_then(|user| user.get("avatar")).cloned();
   if let Some(avatar) = known {
      user["avatar"] = avatar;
   }
   let mut out = json!({
      "user": user,
      "nick": text(held, "nickname"),
      "roles": items(held, "role_ids").cloned().collect::<Vec<_>>(),
      "mute": false,
      "deaf": false,
   });
   if let Some(joined) = id_at(held, "joined_at") {
      out["joined_at"] = json!(time::iso(joined.saturating_mul(1000)));
   }
   Some(member(&out, ask))
}

fn search_by_name(ask: &Ask) -> Reply {
   let limit = ask.call.param("limit").and_then(|limit| limit.parse::<u64>().ok()).unwrap_or(1).clamp(1, MOST);
   let mut wanted = json!({ "limit": limit });
   if let Some(name) = ask.call.param("query").filter(|name| !name.is_empty()) {
      wanted["query"] = json!(name.chars().take(100).collect::<String>());
   }
   let found = found(ask, &wanted)?;
   Ok(ok(items(&found, "members").filter_map(|held| hit(held, ask)).collect()))
}

/// The values of one of Discord's filters, whether any or all of them have to
/// fit.
fn filter<'a>(body: &'a Value, key: &'a str) -> impl Iterator<Item = &'a Value> {
   ["or_query", "and_query"]
      .into_iter()
      .filter_map(move |kind| body.get(kind)?.get(key))
      .flat_map(|filter| items(filter, "or_query").chain(items(filter, "and_query")))
}

fn search(ask: &Ask) -> Reply {
   let body = &ask.call.body;
   // Discord's orders are newest and oldest member, then newest and oldest account
   let order = if matches!(id_at(body, "sort"), Some(2 | 4)) { "asc" } else { "desc" };
   let mut wanted = json!({
      "limit": id_at(body, "limit").unwrap_or(25).clamp(1, MOST),
      "sort_by": "joinedAt",
      "sort_order": order,
   });
   if let Some(name) = filter(body, "usernames").chain(filter(body, "user_id")).find_map(Value::as_str) {
      wanted["query"] = json!(name);
   }
   let roles: Vec<&Value> = filter(body, "role_ids").take(10).collect();
   if !roles.is_empty() {
      wanted["role_ids"] = json!(roles);
   }
   // the next page starts at the last member of the one before
   let last = body.get("after").and_then(|after| Some((id_at(after, "guild_joined_at")?, id_at(after, "user_id")?)));
   if let Some((joined, _)) = last {
      let bound = if order == "asc" { "joined_at_gte" } else { "joined_at_lte" };
      wanted[bound] = json!(joined / 1000);
   }
   let found = found(ask, &wanted)?;
   let members: Vec<Value> = items(&found, "members")
      .filter(|held| last.is_none_or(|(_, who)| id_at(held, "user_id") != Some(who)))
      .filter_map(|held| {
         let more = held.get("supplemental");
         Some(json!({
            "member": hit(held, ask)?,
            "source_invite_code": more.and_then(|more| text(more, "source_invite_code")),
            "join_source_type": more.and_then(|more| id_at(more, "join_source_type")).unwrap_or(0),
            "inviter_id": more.and_then(|more| id_at(more, "inviter_id")).map(|who| who.to_string()),
         }))
      })
      .collect();
   Ok(ok(json!({
      "guild_id": ask.part(0),
      "page_result_count": members.len(),
      "total_result_count": id_at(&found, "total_result_count").unwrap_or(0),
      "members": members,
   })))
}

fn ban(held: &Value) -> Value {
   json!({ "user": held.get("user").map(user::user), "reason": text(held, "reason") })
}

fn bans(ask: &Ask) -> Result<Value, Answer> {
   let list = ask.get(&format!("/guilds/{}/bans", ask.part(0)))?;
   Ok(list
      .as_array()
      .into_iter()
      .flatten()
      .filter(|held| held.get("user").and_then(|who| id_at(who, "id")).is_some())
      .map(ban)
      .collect())
}

fn search_bans(ask: &Ask) -> Reply {
   let wanted = ask.call.param("query").unwrap_or_default().to_lowercase();
   let all = bans(ask)?;
   let fits = |ban: &&Value| {
      ["id", "username", "global_name"]
         .iter()
         .any(|key| text(&ban["user"], key).is_some_and(|held| held.to_lowercase().contains(&wanted)))
   };
   Ok(ok(all.as_array().into_iter().flatten().filter(fits).cloned().collect()))
}

/// How a ban is made: whose messages go, and why.
fn ban_up(body: &Value) -> Value {
   let mut up = json!({});
   if let Some(seconds) = id_at(body, "delete_message_seconds") {
      up["delete_message_seconds"] = json!(seconds.min(604_800));
   } else if let Some(days) = id_at(body, "delete_message_days") {
      up["delete_message_days"] = json!(days.min(7));
   }
   if let Some(reason) = text(body, "reason").filter(|reason| !reason.is_empty()) {
      up["reason"] = json!(reason);
   }
   up
}

fn ban_one(ask: &Ask) -> Reply {
   ask.send("PUT", &ask.call.path, Some(&ban_up(&ask.call.body)))?;
   Ok(Answer::empty())
}

fn ban_many(ask: &Ask) -> Reply {
   let up = ban_up(&ask.call.body);
   let (mut done, mut failed, mut refused) = (Vec::new(), Vec::new(), None);
   for who in items(&ask.call.body, "user_ids").filter_map(id) {
      match ask.send("PUT", &format!("/guilds/{}/bans/{who}", ask.part(0)), Some(&up)) {
         Ok(_) => done.push(who.to_string()),
         Err(answer) => {
            failed.push(who.to_string());
            refused = Some(answer);
         },
      }
   }
   match refused {
      Some(answer) if done.is_empty() => Err(answer),
      _ => Ok(ok(json!({ "banned_users": done, "failed_users": failed }))),
   }
}

#[cfg(test)]
mod tests {
   use serde_json::{Value, json};

   use crate::rest::testing::{Fake, call};

   #[test]
   fn edits_members() {
      let held = json!({ "user": { "id": "2" }, "nick": "n", "roles": ["12"], "mute": false, "deaf": false, "profile_flags": 1 });
      let fake = Fake::new(&[
         ("PATCH /guilds/10/members/2", 200, held.clone()),
         ("PATCH /guilds/10/members/@me", 200, held.clone()),
         ("GET /guilds/10/members/2", 200, held),
      ]);
      let out = fake.serve(&call("PATCH", "/guilds/10/members/2", &json!({ "nick": null, "roles": ["12", null], "mute": null, "flags": 1 })));
      assert_eq!((&out.body["guild_id"], &out.body["user"]["username"]), (&json!("10"), &json!("two")));
      assert_eq!(fake.only().1, json!({ "nick": null, "roles": ["12"] }));
      fake.serve(&call("PATCH", "/guilds/10/members/@me", &json!({ "nick": "n", "roles": [] })));
      assert_eq!(fake.asked()[1].1, json!({ "nick": "n" }));
      let out = fake.serve(&call("PATCH", "/guilds/10/profile/@me", &json!({ "bio": "b" }))).body;
      assert_eq!((&out["bio"], &out["guild_id"], &out["pronouns"]), (&json!("b"), &json!("10"), &json!("")));
      let out = fake.serve(&call("PATCH", "/guilds/10/roles/12/members", &json!({ "member_ids": ["2"] }))).body;
      assert_eq!(out["2"]["roles"], json!(["12"]));
      assert_eq!(fake.asked()[3].0, "PUT /guilds/10/members/2/roles/12");
      assert_eq!(fake.serve(&call("DELETE", "/guilds/10/members/2", &Value::Null)).status, 204);
   }

   #[test]
   fn searches_members() {
      let fake = Fake::new(&[("POST /guilds/10/members-search", 200, json!({
         "members": [{
            "id": "10_2", "user_id": "2", "username": "two", "discriminator": "0002", "nickname": "n", "role_ids": ["12"],
            "joined_at": 1_767_225_600, "supplemental": { "join_source_type": 1, "source_invite_code": "x", "inviter_id": null },
            "is_bot": false,
         }],
         "total_result_count": 1, "indexing": false,
      }))]);
      let out = fake.serve(&call("GET", "/guilds/10/members/search?query=tw&limit=1000", &Value::Null)).body;
      assert_eq!((&out[0]["user"]["username"], &out[0]["nick"]), (&json!("two"), &json!("n")));
      assert_eq!(out[0]["joined_at"], "2026-01-01T00:00:00.000Z");
      assert_eq!(fake.only().1, json!({ "query": "tw", "limit": 100 }));
      let body = json!({
         "limit": 250, "sort": 1, "or_query": { "usernames": { "or_query": ["tw"] } },
         "and_query": { "role_ids": { "and_query": ["12"] } },
      });
      let out = fake.serve(&call("POST", "/guilds/10/members-search", &body)).body;
      assert_eq!((&out["members"][0]["source_invite_code"], &out["total_result_count"]), (&json!("x"), &json!(1)));
      let up = &fake.asked()[1].1;
      assert_eq!((&up["query"], &up["role_ids"], &up["limit"]), (&json!("tw"), &json!(["12"]), &json!(100)));
      let next = json!({ "after": { "guild_joined_at": 1_767_225_600_000_u64, "user_id": "2" } });
      let out = fake.serve(&call("POST", "/guilds/10/members-search", &next)).body;
      assert_eq!((&out["members"], &fake.asked()[2].1["joined_at_lte"]), (&json!([]), &json!(1_767_225_600)));
      let out = fake.serve(&call("GET", "/guilds/10/roles/12/member-ids", &Value::Null)).body;
      assert_eq!(out, json!(["2"]));
   }

   #[test]
   fn bans() {
      let list = json!([
         { "user": { "id": "2", "username": "Two" }, "reason": null, "moderator_id": "1", "banned_at": "x" },
         { "user": { "id": "3", "username": "three" }, "reason": "r" },
         { "user": null },
      ]);
      let fake = Fake::new(&[
         ("GET /guilds/10/bans", 200, list),
         ("PUT /guilds/10/bans/9", 403, json!({ "code": "MISSING_PERMISSIONS" })),
      ]);
      let out = fake.serve(&call("GET", "/guilds/10/bans?limit=1000", &Value::Null)).body;
      assert_eq!(out[0], json!({ "user": { "id": "2", "username": "Two" }, "reason": null }));
      assert_eq!(out.as_array().unwrap().len(), 2);
      let out = fake.serve(&call("GET", "/guilds/10/bans/search?query=two", &Value::Null)).body;
      assert_eq!(out.as_array().unwrap().len(), 1);
      fake.serve(&call("PUT", "/guilds/10/bans/2", &json!({ "delete_message_seconds": 9_999_999, "reason": "" })));
      assert_eq!(fake.asked()[2].1, json!({ "delete_message_seconds": 604_800 }));
      let out = fake.serve(&call("POST", "/guilds/10/bulk-ban", &json!({ "user_ids": ["2", "9"] })));
      assert_eq!(out.body, json!({ "banned_users": ["2"], "failed_users": ["9"] }));
      assert_eq!(fake.serve(&call("POST", "/guilds/10/bulk-ban", &json!({ "user_ids": ["9"] }))).status, 403);
   }
}
