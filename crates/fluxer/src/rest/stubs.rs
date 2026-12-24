//! Requests for what only Discord has. They are answered here and never go
//! out.

use std::{
   collections::BTreeSet,
   sync::{Mutex, PoisonError},
};

use serde_json::{Value, json};

use super::{ok, said};
use crate::{Answer, Call, json::given};

/// What a request gets.
#[derive(Clone, Copy)]
enum Shape {
   /// Done, with nothing to say.
   Done,
   /// An empty list.
   List,
   /// This JSON.
   Json(&'static str),
   /// Discord's own "not found".
   Missing,
   /// Not possible, and why.
   Say(&'static str),
}

use Shape::{Done, Json, List, Missing, Say};

const WEBSITE: Shape = Say("Change this on the Fluxer website instead.");
const NO_CALLS: Shape = Say("Calls on Fluxer don't work here yet.");
const NO_THREADS: Shape = Say("Threads on Fluxer don't work here yet.");
const NO_APPS: Shape = Say("Fluxer doesn't have apps and commands.");
const NO_FRIEND_INVITES: Shape = Say("Fluxer doesn't have friend invites. Share your username instead.");
const NO_REPORTS: Shape = Say("Report this on the Fluxer website instead.");
const NO_COMMANDS: Shape = Json(r#"{"applications":[],"application_commands":[]}"#);
const THREADS: Shape = Json(r#"{"threads":[],"members":[],"has_more":false,"total_results":0,"first_messages":[]}"#);
const FLAGS: Shape = Json(r#"{"flags":0}"#);

/// A method, a path and what it gets. The first that fits counts. `*` stands
/// for any one part, or method, and `**` at the end for whatever follows.
const STUBS: &[(&str, &str, Shape)] = &[
   // what Discord counts
   ("POST", "/science", Done),
   ("POST", "/track", Done),
   ("POST", "/metrics/**", Done),
   ("POST", "/error-reporting-proxy/**", Done),
   ("GET", "/experiments", Json(r#"{"assignments":[],"guild_experiments":[]}"#)),
   ("POST", "/users/@me/*/*/ack", Json(r#"{"token":null}"#)),
   ("POST", "/guilds/*/ack/**", Json(r#"{"token":null}"#)),
   ("GET", "/users/@me/affinities/users", Json(r#"{"user_affinities":[]}"#)),
   ("GET", "/users/@me/affinities/v2/users", Json(r#"{"user_affinities":[]}"#)),
   ("GET", "/users/@me/affinities/v2/channels", Json(r#"{"channel_affinities":[]}"#)),
   ("GET", "/users/@me/affinities/guilds", Json(r#"{"guild_affinities":[]}"#)),
   // apps and games
   ("GET", "/users/@me/application-command-index", NO_COMMANDS),
   ("GET", "/guilds/*/application-command-index", NO_COMMANDS),
   ("GET", "/channels/*/application-command-index", NO_COMMANDS),
   ("POST", "/interactions", NO_APPS),
   ("GET", "/applications/detectable", List),
   ("GET", "/applications/public", List),
   ("GET", "/guilds/*/integrations", List),
   ("GET", "/oauth2/tokens", List),
   ("GET", "/users/@me/game-relationships", List),
   ("GET", "/users/@me/library", List),
   ("GET", "/users/@me/connections", List),
   ("POST", "/users/@me/activities/**", Done),
   ("GET", "/sticker-packs", Json(r#"{"sticker_packs":[]}"#)),
   // things to buy
   ("GET", "/users/@me/entitlements", List),
   ("GET", "/users/@me/entitlements/gifts", List),
   ("GET", "/users/@me/guilds/premium/subscription-slots", List),
   ("GET", "/users/@me/guilds/premium/subscriptions", List),
   ("GET", "/guilds/*/premium/subscriptions", List),
   ("GET", "/users/@me/billing/subscriptions", List),
   ("GET", "/users/@me/billing/payment-sources", List),
   ("GET", "/users/@me/billing/payments", List),
   ("GET", "/users/@me/outbound-promotions/codes", List),
   ("GET", "/quests/@me", Json(r#"{"quests":[],"excluded_quests":[]}"#)),
   // sounds, stages and events
   ("GET", "/soundboard-default-sounds", List),
   ("GET", "/guilds/*/soundboard-sounds", Json(r#"{"items":[]}"#)),
   ("GET", "/voice/regions", List),
   ("GET", "/guilds/*/regions", List),
   ("GET", "/channels/*/call", Json(r#"{"ringable":false}"#)),
   ("*", "/channels/*/call/**", NO_CALLS),
   ("GET", "/guilds/*/scheduled-events", List),
   ("GET", "/users/@me/scheduled-events", List),
   // threads
   ("GET", "/guilds/*/threads/active", THREADS),
   ("GET", "/channels/*/threads/**", THREADS),
   ("GET", "/channels/*/users/@me/threads/**", THREADS),
   ("POST", "/channels/*/threads", NO_THREADS),
   ("POST", "/channels/*/messages/*/threads", NO_THREADS),
   // discovery
   ("GET", "/discoverable-guilds", Json(r#"{"guilds":[],"total":0,"offset":0,"limit":0}"#)),
   ("GET", "/discovery/categories", List),
   ("GET", "/users/@me/join-request-guilds", List),
   ("GET", "/friend-suggestions", List),
   ("GET", "/users/@me/invites", List),
   ("POST", "/users/@me/invites", NO_FRIEND_INVITES),
   // the account
   ("GET", "/users/@me/notification-settings", FLAGS),
   ("PATCH", "/users/@me/notification-settings", FLAGS),
   ("GET", "/users/@me/consent", Json(r#"{"usage_statistics":{"consented":false},"personalization":{"consented":false}}"#)),
   ("GET", "/users/@me/linked-users", Json(r#"{"linked_users":[],"users":[]}"#)),
   ("GET", "/users/@me/survey", Json(r#"{"survey":null}"#)),
   ("GET", "/users/@me/saved-messages", Json(r#"{"saved_messages":[],"has_more":false}"#)),
   ("GET", "/users/@me/scheduled-messages", List),
   ("GET", "/users/@me/message-requests/supplemental-data", List),
   ("GET", "/users/@me/notification-center/items", Json(r#"{"items":[],"has_more":false}"#)),
   ("GET", "/users/@me/mfa/webauthn/credentials", List),
   ("*", "/users/@me/mfa/**", WEBSITE),
   ("PUT", "/users/@me/email", WEBSITE),
   ("PATCH", "/users/@me/email-settings", WEBSITE),
   ("*", "/users/@me/phone/**", WEBSITE),
   ("POST", "/users/@me/disable", WEBSITE),
   ("POST", "/users/@me/delete", WEBSITE),
   ("POST", "/users/@me/harvest", WEBSITE),
   ("*", "/users/@me/remote-auth/**", WEBSITE),
   ("POST", "/users/@me/devices", Done),
   ("DELETE", "/users/@me/devices", Done),
   ("GET", "/tutorial", Json(r#"{"indicators_suppressed":true,"indicators_confirmed":[]}"#)),
   ("PUT", "/tutorial/**", Done),
   ("POST", "/tutorial/**", Done),
   ("GET", "/auth/location-metadata", Json(r#"{"consent_required":false}"#)),
   ("*", "/auth/mfa/**", WEBSITE),
   ("*", "/auth/verify/**", WEBSITE),
   ("*", "/reporting/**", NO_REPORTS),
   ("POST", "/reports", NO_REPORTS),
   ("POST", "/unfurler/embed-urls", Json(r#"{"embeds":[]}"#)),
   // all else of these
   ("*", "/activities/**", Missing),
   ("*", "/age-verification/**", Missing),
   ("*", "/apex/**", Missing),
   ("*", "/applications/**", Missing),
   ("*", "/application-directory-static/**", Missing),
   ("*", "/billing/**", Missing),
   ("*", "/collectibles-categories/**", Missing),
   ("*", "/collectibles-products/**", Missing),
   ("*", "/collectibles-shop/**", Missing),
   ("*", "/connections/**", Missing),
   ("*", "/consoles/**", Missing),
   ("*", "/content-inventory/**", Missing),
   ("*", "/creator-monetization/**", Missing),
   ("*", "/discoverable-guilds/**", Missing),
   ("*", "/entitlements/**", Missing),
   ("*", "/experiments/**", Missing),
   ("*", "/family-center/**", Missing),
   ("*", "/friend-suggestions/**", Missing),
   ("*", "/guilds/automations/**", Missing),
   ("*", "/guilds/templates/**", Missing),
   ("*", "/guilds/*/member-verification/**", Missing),
   ("*", "/guilds/*/new-member-welcome/**", Missing),
   ("*", "/guilds/*/onboarding/**", Missing),
   ("*", "/guilds/*/onboarding-responses/**", Missing),
   ("*", "/guilds/*/powerups/**", Missing),
   ("*", "/guilds/*/premium/**", Missing),
   ("*", "/guilds/*/soundboard-sounds/**", Missing),
   ("*", "/guilds/*/welcome-screen/**", Missing),
   ("*", "/hub-waitlist/**", Missing),
   ("*", "/integrations/**", Missing),
   ("*", "/networking/**", Missing),
   ("*", "/oauth2/**", Missing),
   ("*", "/partners/**", Missing),
   ("*", "/premium/**", Missing),
   ("*", "/premium-marketing/**", Missing),
   ("*", "/promotions/**", Missing),
   ("*", "/quests/**", Missing),
   ("*", "/safety-flows/**", Missing),
   ("*", "/safety-hub/**", Missing),
   ("*", "/soundboard-sounds/**", Missing),
   ("*", "/stage-instances/**", Missing),
   ("*", "/sticker-packs/**", Missing),
   ("*", "/store/**", Missing),
   ("*", "/storefront/**", Missing),
   ("*", "/storefronts/**", Missing),
   ("*", "/streams/**", Missing),
   ("*", "/unique-username/**", Missing),
   ("*", "/users/@me/achievements/**", Missing),
   ("*", "/users/@me/age-verification/**", Missing),
   ("*", "/users/@me/agreements/**", Missing),
   ("*", "/users/@me/application-identities/**", Missing),
   ("*", "/users/@me/applications/**", Missing),
   ("*", "/users/@me/badges/**", Missing),
   ("*", "/users/@me/billing/**", Missing),
   ("*", "/users/@me/collectibles-marketing/**", Missing),
   ("*", "/users/@me/collectibles-purchases/**", Missing),
   ("*", "/users/@me/connections/**", Missing),
   ("*", "/users/@me/embedded-survey/**", Missing),
   ("*", "/users/@me/embedded-surveys/**", Missing),
   ("*", "/users/@me/entitlements/**", Missing),
   ("*", "/users/@me/game-servers/**", Missing),
   ("*", "/users/@me/gift-intents/**", Missing),
   ("*", "/users/@me/notification-settings/**", Missing),
   ("*", "/users/@me/partner-perks/**", Missing),
   ("*", "/users/@me/premium-group/**", Missing),
   ("*", "/users/@me/profile-read-states/**", Missing),
   ("*", "/users/@me/referrals/**", Missing),
   ("*", "/users/@me/video-filters/**", Missing),
   ("*", "/users/@me/virtual-currency/**", Missing),
   ("*", "/users/@me/widgets/**", Missing),
   ("*", "/users/@me/wishlist/**", Missing),
   ("*", "/users/@me/wishlists/**", Missing),
   ("*", "/voice-hangout/**", Missing),
   ("*", "/voice-hangouts/**", Missing),
];

const REGISTER: Shape = Say("Make your account on the Fluxer website, then sign in here.");
const FORGOT: Shape = Say("Reset your password on the Fluxer website, then sign in here.");

/// Those from the login screen.
const SIGNED_OUT: &[(&str, &str, Shape)] = &[
   ("POST", "/auth/register", REGISTER),
   ("POST", "/auth/forgot", FORGOT),
   ("POST", "/auth/reset", FORGOT),
   ("POST", "/auth/logout", Done),
];

fn fits(pattern: &str, path: &[&str]) -> bool {
   let mut path = path.iter();
   for wanted in pattern.split('/').skip(1) {
      if wanted == "**" {
         return true;
      }
      if path.next().is_none_or(|part| wanted != "*" && *part != wanted) {
         return false;
      }
   }
   path.next().is_none()
}

fn find(table: &[(&str, &str, Shape)], call: &Call) -> Option<Shape> {
   let path = call.parts();
   table
      .iter()
      .find(|(method, pattern, _)| (*method == "*" || *method == call.method) && fits(pattern, &path))
      .map(|&(.., shape)| shape)
}

fn shaped(shape: Shape, call: &Call) -> Answer {
   match shape {
      Done => Answer::empty(),
      List => ok(json!([])),
      Json(text) => {
         let mut body: Value = serde_json::from_str(text).unwrap_or_else(|_| json!({}));
         // what was just set comes back
         if call.method == "PATCH"
            && let Value::Object(body) = &mut body
         {
            let keys: Vec<String> = body.keys().cloned().collect();
            body.extend(given(&call.body, &keys.iter().map(String::as_str).collect::<Vec<_>>()));
         }
         ok(body)
      },
      Missing => Answer::unknown(),
      Say(why) => said(why),
   }
}

/// `method path` with everything that could name someone or something as `*`.
fn outline(call: &Call) -> String {
   /// What comes after these is a name or a code.
   const NAMES: [&str; 6] = ["attachments", "gift-codes", "invites", "reactions", "templates", "webhooks"];
   let mut out = format!("{} ", call.method);
   let mut before = "";
   for part in call.parts() {
      let plain = part.bytes().all(|byte| byte.is_ascii_lowercase() || b"-@".contains(&byte));
      let known = part == "@me" || (plain && part.len() <= 40 && !part.contains('@') && !NAMES.contains(&before));
      out.push('/');
      out.push_str(if known { part } else { "*" });
      before = part;
   }
   out
}

/// Says once that nothing here knows `call`, so that it can be added.
fn unknown(call: &Call) -> Answer {
   static SEEN: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
   let outline = outline(call);
   if SEEN.lock().unwrap_or_else(PoisonError::into_inner).insert(outline.clone()) {
      log::info!("fluxer: nothing answers {outline}");
   }
   Answer::unknown()
}

/// The answer to a request that isn't for Fluxer.
pub fn answer(call: &Call) -> Answer {
   find(STUBS, call).map_or_else(|| unknown(call), |shape| shaped(shape, call))
}

/// The answer to a request from the login screen.
pub fn signed_out(call: &Call) -> Answer {
   find(SIGNED_OUT, call).map_or_else(|| answer(call), |shape| shaped(shape, call))
}

#[cfg(test)]
mod tests {
   use serde_json::{Value, json};

   use super::{Json, SIGNED_OUT, STUBS, answer, outline, signed_out};
   use crate::{Answer, rest::testing::call};

   fn get(path: &str) -> Answer {
      answer(&call("GET", path, &Value::Null))
   }

   #[test]
   fn holds_only_good_json() {
      for (method, path, shape) in STUBS.iter().chain(SIGNED_OUT) {
         if let Json(text) = shape {
            assert!(serde_json::from_str::<Value>(text).is_ok(), "{method} {path}");
         }
         assert!(!path.trim_end_matches("**").contains("**"), "{path}");
      }
   }

   #[test]
   fn answers_what_only_discord_has() {
      assert_eq!(answer(&call("POST", "/science", &json!({ "events": [] }))), Answer::empty());
      assert_eq!(get("/sticker-packs?locale=de").body, json!({ "sticker_packs": [] }));
      assert_eq!(get("/users/@me/billing/subscriptions").body, json!([]));
      assert_eq!(get("/users/@me/billing/country-code"), Answer::unknown());
      assert_eq!(get("/store/published-listings/skus/1").status, 404);
      assert_eq!(get("/guilds/10/onboarding").status, 404);
      assert_eq!(get("/channels/11/threads/archived/public").body["threads"], json!([]));
      let flags = answer(&call("PATCH", "/users/@me/notification-settings", &json!({ "flags": 16, "x": 1 })));
      assert_eq!(flags.body, json!({ "flags": 16 }));
      assert_eq!(answer(&call("POST", "/channels/20/call/ring", &json!({}))).status, 400);
   }

   #[test]
   fn answers_the_login_screen() {
      assert_eq!(signed_out(&call("POST", "/auth/register", &json!({}))).status, 400);
      assert_eq!(signed_out(&call("GET", "/experiments", &Value::Null)).status, 200);
      assert_eq!(signed_out(&call("GET", "/invites/abc", &Value::Null)), Answer::unknown());
   }

   #[test]
   fn names_nobody_in_the_log() {
      for (path, expected) in [
         ("/guilds/10/new-thing/aBc", "GET /guilds/*/new-thing/*"),
         ("/invites/lowercase", "GET /invites/*"),
         ("/users/@me/x", "GET /users/@me/x"),
         ("/a/some@one", "GET /a/*"),
      ] {
         assert_eq!(outline(&call("GET", path, &Value::Null)), expected);
      }
   }
}
