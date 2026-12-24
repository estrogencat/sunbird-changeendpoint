//! Users, and the typed copying the server and channel converters share.

use serde_json::{Map, Value, json};

use crate::json::{id, items, text};

/// What a field may hold. Anything else is left out, as Phoenix would drop the
/// whole object over it. The `Maybe` kinds also take null.
#[derive(Clone, Copy)]
pub(super) enum Kind {
   Id,
   MaybeId,
   Text,
   MaybeText,
   Bool,
   MaybeBool,
   /// A whole number up to this, also from a string.
   Uint(u64),
   MaybeUint(u64),
   /// Fits an `i32`.
   Int,
}

pub(super) const U8: u64 = 0xFF;
pub(super) const U32: u64 = 0xFFFF_FFFF;

/// `value` as `kind` wants it, `None` when it doesn't fit.
pub(super) fn fitted(value: &Value, kind: Kind) -> Option<Value> {
   match kind {
      Kind::MaybeId | Kind::MaybeText | Kind::MaybeBool | Kind::MaybeUint(_) if value.is_null() => {
         Some(Value::Null)
      },
      Kind::Id | Kind::MaybeId => id(value).map(|id| Value::from(id.to_string())),
      Kind::Text | Kind::MaybeText => value.is_string().then(|| value.clone()),
      Kind::Bool | Kind::MaybeBool => value.is_boolean().then(|| value.clone()),
      Kind::Uint(max) | Kind::MaybeUint(max) => id(value).filter(|number| *number <= max).map(Value::from),
      Kind::Int => value
         .as_i64()
         .or_else(|| value.as_str()?.parse().ok())
         .and_then(|number| i32::try_from(number).ok())
         .map(Value::from),
   }
}

/// The fields of `value` named in `table` that fit.
pub(super) fn fit(value: &Value, table: &[(&str, Kind)]) -> Map<String, Value> {
   table
      .iter()
      .filter_map(|&(key, kind)| Some((key.to_owned(), fitted(value.get(key)?, kind)?)))
      .collect()
}

pub(super) fn put(map: &mut Map<String, Value>, key: &str, value: impl Into<Value>) {
   map.insert(key.to_owned(), value.into());
}

/// The two-factor code Phoenix sends with a change, the way Fluxer takes it.
pub(super) fn second_factor(change: &Value, out: &mut Map<String, Value>) {
   if let Some(code) = text(change, "code").filter(|code| !code.is_empty()) {
      put(out, "mfa_method", "totp");
      put(out, "mfa_code", code);
   }
}

const USER: [(&str, Kind); 10] = [
   ("id", Kind::Id),
   ("username", Kind::Text),
   ("global_name", Kind::MaybeText),
   ("avatar", Kind::MaybeText),
   ("bot", Kind::Bool),
   ("system", Kind::Bool),
   ("banner", Kind::MaybeText),
   ("accent_color", Kind::MaybeUint(U32)),
   ("bio", Kind::MaybeText),
   ("pronouns", Kind::MaybeText),
];

/// Fluxer's public flags that Discord has, each with Discord's bit for it:
/// staff, partner, bug hunter and spammer.
const FLAGS: [(u64, u64); 4] = [(1, 1), (1 << 2, 1 << 1), (1 << 3, 1 << 3), (1 << 6, 1 << 20)];

fn public_flags(flags: u64) -> u64 {
   FLAGS.iter().filter(|(theirs, _)| flags & theirs != 0).fold(0, |all, (_, ours)| all | ours)
}

fn fields(user: &Value) -> Map<String, Value> {
   let mut out = fit(user, &USER);
   // a tag of zeroes means there is none, which Discord writes as one
   if let Some(tag) = text(user, "discriminator") {
      put(&mut out, "discriminator", if tag == "0000" { "0" } else { tag });
   }
   // only something already translated has `public_flags`
   let flags = user
      .get("public_flags")
      .and_then(id)
      .or_else(|| user.get("flags").and_then(id).map(public_flags));
   if let Some(flags) = flags {
      put(&mut out, "public_flags", flags);
   }
   out
}

/// Anyone, as others see them.
#[must_use]
pub fn user(user: &Value) -> Value {
   Value::Object(fields(user))
}

const OWN: [(&str, Kind); 4] = [
   ("email", Kind::MaybeText),
   ("mfa_enabled", Kind::Bool),
   ("nsfw_allowed", Kind::MaybeBool),
   ("locale", Kind::MaybeText),
];

fn without_email(user: &Value) -> bool {
   user.get("claimed") == Some(&Value::Bool(true)) && user.get("email") == Some(&Value::Null)
}

/// Fluxer also counts an account as set up when it has no email to confirm.
fn verified(user: &Value) -> Option<bool> {
   if without_email(user) || text(user, "account_tier") == Some("verified") {
      return Some(true);
   }
   user.get("verified")?.as_bool()
}

/// Whether the account has Fluxer's paid perks. A self-hosted server may give
/// them to everyone, which only shows among the traits.
#[must_use]
pub fn paid(user: &Value) -> Option<bool> {
   let kind = user.get("premium_type");
   if kind.is_none() && user.get("traits").is_none() {
      return None;
   }
   Some(
      kind.and_then(id).is_some_and(|kind| kind > 0)
         || items(user, "traits").any(|held| held.as_str() == Some("premium")),
   )
}

/// Discord's number for Fluxer's kind of second factor: an authenticator app or
/// a security key.
fn authenticator(kind: &Value) -> Option<Value> {
   match id(kind)? {
      0 => Some(Value::from(2)),
      2 => Some(Value::from(1)),
      _ => None,
   }
}

/// What stands in for an email that the account doesn't need. Phoenix asks
/// people without one to claim their account.
const NO_EMAIL: &str = "no-email@fluxer.invalid";

/// The account's own user, for READY, `USER_UPDATE` and `/users/@me`.
#[must_use]
pub fn me(user: &Value) -> Value {
   let mut out = fields(user);
   out.extend(fit(user, &OWN));
   for key in ["bio", "pronouns"] {
      if user.get(key) == Some(&Value::Null) {
         put(&mut out, key, "");
      }
   }
   if let Some(flags) = out.get("public_flags").cloned() {
      put(&mut out, "flags", flags);
   }
   if let Some(verified) = verified(user) {
      put(&mut out, "verified", verified);
   }
   if without_email(user) {
      put(&mut out, "email", NO_EMAIL);
   }
   if let Some(paid) = paid(user) {
      // 2 is the tier with every perk
      put(&mut out, "premium_type", if paid { 2 } else { 0 });
      put(&mut out, "premium", paid);
   }
   if let Some(kinds) = user.get("authenticator_types").and_then(Value::as_array) {
      put(&mut out, "authenticator_types", kinds.iter().filter_map(authenticator).collect::<Vec<_>>());
   }
   for (key, value) in [
      ("phone", Value::Null),
      ("desktop", Value::Bool(true)),
      ("mobile", Value::Bool(false)),
      ("purchased_flags", Value::from(0)),
      ("linked_users", json!([])),
   ] {
      put(&mut out, key, value);
   }
   Value::Object(out)
}

const CHANGES: [(&str, Kind); 9] = [
   ("username", Kind::Text),
   ("password", Kind::Text),
   ("new_password", Kind::Text),
   ("global_name", Kind::MaybeText),
   ("avatar", Kind::MaybeText),
   ("banner", Kind::MaybeText),
   ("bio", Kind::MaybeText),
   ("pronouns", Kind::MaybeText),
   ("accent_color", Kind::MaybeUint(0xFF_FFFF)),
];

/// A change to the own profile or account, for `PATCH /users/@me`.
#[must_use]
pub fn me_up(change: &Value) -> Value {
   let mut out = fit(change, &CHANGES);
   if let Some(tag) = change.get("discriminator").and_then(id).filter(|tag| *tag > 0) {
      put(&mut out, "discriminator", format!("{tag:04}"));
   }
   second_factor(change, &mut out);
   // Fluxer turns down any email here, so it only goes along when it is all
   // there is to change, and the person hears why
   if let Some(email) = text(change, "email")
      && out.keys().all(|key| matches!(key.as_str(), "password" | "mfa_method" | "mfa_code"))
   {
      put(&mut out, "email", email);
   }
   Value::Object(out)
}

#[cfg(test)]
mod tests {
   use serde_json::{Value, json};

   use super::{Kind, fitted, me, me_up, user};

   #[test]
   fn leaves_out_what_does_not_fit() {
      assert_eq!(fitted(&json!(12), Kind::Id), Some(json!("12")));
      assert_eq!(fitted(&json!("12"), Kind::Uint(255)), Some(json!(12)));
      assert_eq!(fitted(&json!("-3"), Kind::Int), Some(json!(-3)));
      for (value, kind) in [
         (json!(null), Kind::Id),
         (json!(""), Kind::Id),
         (json!(-1), Kind::Uint(255)),
         (json!(256), Kind::Uint(255)),
         (json!(1.5), Kind::Int),
         (json!(null), Kind::Text),
         (json!(1), Kind::Bool),
         (json!([]), Kind::MaybeText),
      ] {
         assert_eq!(fitted(&value, kind), None, "{value}");
      }
   }

   #[test]
   fn translates_a_partial_user() {
      let out = user(&json!({
         "id": "200000000000000002", "username": "bob", "discriminator": "0042", "global_name": null,
         "avatar": "a_1234abcd", "avatar_color": 5, "flags": 1 | 4 | 8 | 16 | 32 | 64, "mention_flags": 1,
      }));
      assert_eq!(out, json!({
         "id": "200000000000000002", "username": "bob", "discriminator": "0042", "global_name": null,
         "avatar": "a_1234abcd", "public_flags": 1 | 2 | 8 | (1 << 20),
      }));
      assert_eq!(user(&out), out);
      // an id is all a READY member has
      assert_eq!(user(&json!({ "id": 7 })), json!({ "id": "7" }));
      assert_eq!(user(&json!({ "id": "7", "discriminator": "0000" }))["discriminator"], "0");
      let odd = user(&json!({ "id": "7", "username": null, "bot": null, "flags": "4", "discriminator": 12 }));
      assert_eq!(odd, json!({ "id": "7", "public_flags": 2 }));
   }

   #[test]
   fn translates_the_own_user() {
      let out = me(&json!({
         "id": "1", "username": "me", "discriminator": "1234", "email": null, "verified": false,
         "account_tier": "verified", "claimed": true, "bio": null, "pronouns": null, "accent_color": null,
         "mfa_enabled": true, "authenticator_types": [0, 2, 9], "premium_type": 0, "traits": ["premium"],
         "nsfw_allowed": true, "flags": 4, "acls": [], "banner_color": 3, "phone": "x",
      }));
      assert_eq!(out["verified"], true);
      assert_eq!((&out["premium_type"], &out["premium"]), (&json!(2), &json!(true)));
      assert_eq!(out["authenticator_types"], json!([2, 1]));
      assert_eq!((&out["flags"], &out["public_flags"]), (&json!(2), &json!(2)));
      assert_eq!((&out["bio"], &out["phone"], &out["email"]), (&json!(""), &Value::Null, &json!(super::NO_EMAIL)));
      assert!(out.get("acls").is_none() && out.get("banner_color").is_none() && out.get("traits").is_none());

      let free = me(&json!({ "id": "1", "email": "a@b.test", "verified": false, "account_tier": "unverified", "premium_type": 0 }));
      assert_eq!((&free["verified"], &free["premium_type"]), (&json!(false), &json!(0)));
      assert_eq!(me(&json!({ "id": "1", "premium_type": 1 }))["premium_type"], 2);
      let bare = me(&json!({ "id": "1" }));
      assert!(bare.get("premium_type").is_none() && bare.get("verified").is_none());
   }

   #[test]
   fn sends_a_change() {
      let out = me_up(&json!({
         "username": "new", "password": "pw", "discriminator": "0042", "code": "123456",
         "global_name": null, "avatar": null, "email": "same@b.test", "avatar_decoration_id": "1",
         "new_password": null,
      }));
      assert_eq!(out, json!({
         "username": "new", "password": "pw", "discriminator": "0042", "mfa_method": "totp",
         "mfa_code": "123456", "global_name": null, "avatar": null,
      }));
      assert_eq!(
         me_up(&json!({ "email": "new@b.test", "password": "pw" })),
         json!({ "email": "new@b.test", "password": "pw" }),
      );
      assert_eq!(me_up(&json!({ "discriminator": null, "bio": "hi" })), json!({ "bio": "hi" }));
      assert_eq!(me_up(&Value::Null), json!({}));
   }
}
