//! Fluxer's errors in Discord's shape.

use serde_json::{Map, Value, json};

use crate::{Answer, Told, json::text};

/// Discord's "there's a problem with what you filled in".
const INVALID_FORM: u32 = 50_035;

/// Fluxer's error codes and Discord's numbers for the same thing.
const CODES: &[(&str, u32)] = &[
   ("UNKNOWN_CHANNEL", 10_003),
   ("UNKNOWN_GUILD", 10_004),
   ("UNKNOWN_INVITE", 10_006),
   ("UNKNOWN_MEMBER", 10_007),
   ("UNKNOWN_MESSAGE", 10_008),
   ("UNKNOWN_ROLE", 10_011),
   ("UNKNOWN_USER", 10_013),
   ("UNKNOWN_EMOJI", 10_014),
   ("UNKNOWN_WEBHOOK", 10_015),
   ("UNKNOWN_STICKER", 10_060),
   ("UNKNOWN_STAGE_INSTANCE", 10_067),
   ("UNKNOWN_FORUM_TAG", 10_087),
   ("SLOWMODE_RATE_LIMITED", 20_016),
   ("MAX_GUILDS", 30_001),
   ("MAX_FRIENDS", 30_002),
   ("MAX_GROUP_DM_RECIPIENTS", 30_004),
   ("MAX_GUILD_ROLES", 30_005),
   ("MAX_WEBHOOKS_PER_CHANNEL", 30_007),
   ("MAX_EMOJIS", 30_008),
   ("MAX_REACTIONS", 30_010),
   ("MAX_GUILD_CHANNELS", 30_013),
   ("MAX_INVITES", 30_016),
   ("MAX_STICKERS", 30_039),
   ("MAX_PINNED_THREADS_IN_FORUM", 30_047),
   ("MAX_FORUM_TAGS", 30_048),
   ("ACCOUNT_VERIFICATION_REQUIRED", 40_002),
   ("EMAIL_VERIFICATION_REQUIRED", 40_002),
   ("FILE_SIZE_TOO_LARGE", 40_005),
   ("USER_BANNED_FROM_GUILD", 40_007),
   ("FORUM_TAG_NAMES_MUST_BE_UNIQUE", 40_061),
   ("NO_TAGS_AVAILABLE_TO_NON_MODERATORS", 40_066),
   ("FORUM_TAG_REQUIRED", 40_067),
   ("MISSING_ACCESS", 50_001),
   ("CANNOT_EXECUTE_ON_DM", 50_003),
   ("CANNOT_EDIT_OTHER_USER_MESSAGE", 50_005),
   ("CANNOT_SEND_EMPTY_MESSAGE", 50_006),
   ("CANNOT_SEND_MESSAGES_TO_USER", 50_007),
   ("CANNOT_SEND_MESSAGES_IN_NON_TEXT_CHANNEL", 50_008),
   ("ACCESS_DENIED", 50_013),
   ("MISSING_PERMISSIONS", 50_013),
   ("INVALID_CHANNEL_TYPE", 50_024),
   ("INVALID_FORM_BODY", INVALID_FORM),
   ("VALIDATION_ERROR", INVALID_FORM),
   ("THREAD_ARCHIVED", 50_083),
   ("INVALID_THREAD_NOTIFICATION_SETTINGS", 50_084),
   ("FRIEND_REQUEST_BLOCKED", 80_000),
   ("CANNOT_SEND_FRIEND_REQUEST_TO_SELF", 80_003),
   ("NO_USERS_WITH_FLUXERTAG_EXIST", 80_004),
   ("ALREADY_FRIENDS", 80_007),
   ("STAGE_ALREADY_OPEN", 150_006),
   ("THREAD_ALREADY_CREATED_FOR_MESSAGE", 160_004),
   ("THREAD_LOCKED", 160_005),
   ("MAX_ACTIVE_THREADS", 160_006),
];

/// Errors that are better said our way, mostly ones that only Fluxer's own
/// website can sort out.
const OURS: &[(&str, &str)] = &[
   ("DISCRIMINATOR_REQUIRED", "Fluxer needs their number too. Type it like this: name#1234"),
   ("CAPTCHA_REQUIRED", "Fluxer wants a captcha for this. Do it on the Fluxer website instead."),
   ("INVALID_CAPTCHA", "Fluxer wants a captcha for this. Do it on the Fluxer website instead."),
   ("SUDO_MODE_REQUIRED", "Fluxer wants to check it's you. Do this on the Fluxer website instead."),
   ("DATE_OF_BIRTH_REQUIRED", "Finish setting up your account on the Fluxer website first."),
];

/// The answer to a refused request: Discord's number for the code, and the
/// problems of a form nested by field.
#[must_use]
pub fn refused(told: &Told) -> Answer {
   let code = text(&told.body, "code").unwrap_or_default();
   // Discord has slowmode as a rate limit
   let status = if code == "SLOWMODE_RATE_LIMITED" { 429 } else { told.status };
   let number = CODES.iter().find(|(name, _)| *name == code).map_or(0, |&(_, number)| number);
   let message = OURS
      .iter()
      .find(|(name, _)| *name == code)
      .map(|&(_, said)| said)
      .or_else(|| text(&told.body, "message").filter(|said| !said.is_empty()))
      .unwrap_or_else(|| unsaid(status));
   let mut body = json!({ "code": number, "message": message });
   if status == 429 {
      body["retry_after"] = json!(retry_after(&told.body));
      body["global"] = json!(told.body.get("global").and_then(Value::as_bool).unwrap_or(false));
   }
   let problems = nested(&told.body);
   if !problems.is_empty() {
      body["code"] = json!(INVALID_FORM);
      body["errors"] = Value::Object(problems);
   }
   Answer::of(status, body)
}

/// The answer when Fluxer couldn't be reached.
#[must_use]
pub fn unreachable() -> Answer {
   Answer::of(503, serde_json::json!({ "code": 0, "message": "Couldn't reach Fluxer. Try again in a bit." }))
}

/// `message` as a problem with the login form's email field.
#[must_use]
pub fn login(message: &str) -> Value {
   serde_json::json!({
      "code": 50035,
      "message": "Invalid Form Body",
      "errors": { "login": { "_errors": [{ "code": "INVALID_LOGIN", "message": message }] } },
   })
}

/// Seconds to wait. Phoenix needs a number even when none came.
fn retry_after(body: &Value) -> f64 {
   body
      .get("retry_after")
      .and_then(|value| value.as_f64().or_else(|| value.as_str()?.parse().ok()))
      .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
      .unwrap_or(5.0)
}

const fn unsaid(status: u16) -> &'static str {
   match status {
      401 => "401: Unauthorized",
      403 => "You're not allowed to do that.",
      404 => "That couldn't be found.",
      429 => "You're doing that too fast. Wait a moment and try again.",
      500.. => "Fluxer is having trouble right now. Try again in a bit.",
      _ => "That didn't work.",
   }
}

/// Fluxer's flat list of `{path, code, message}` as Discord's tree, where
/// `embeds.0.title` ends in `embeds -> 0 -> title -> _errors`.
fn nested(body: &Value) -> Map<String, Value> {
   let mut tree = Map::new();
   for problem in crate::json::items(body, "errors") {
      let path = text(problem, "path").filter(|&path| path != "root" && path != "body").unwrap_or_default();
      let said = json!({
         "code": text(problem, "code").unwrap_or("INVALID"),
         "message": text(problem, "message").unwrap_or("That doesn't look right."),
      });
      place(&mut tree, path, said);
   }
   tree
}

fn place(tree: &mut Map<String, Value>, path: &str, said: Value) {
   let mut node = tree;
   for part in path.split('.').filter(|&part| !part.is_empty() && part != "_errors") {
      let next = node.entry(part).or_insert_with(|| Value::Object(Map::new()));
      let Value::Object(next) = next else {
         return;
      };
      node = next;
   }
   if let Value::Array(list) = node.entry("_errors").or_insert_with(|| Value::Array(Vec::new())) {
      list.push(said);
   }
}

#[cfg(test)]
mod tests {
   use serde_json::{Value, json};

   use super::{login, refused, unreachable};
   use crate::Told;

   fn told(status: u16, body: Value) -> Told {
      Told { status, body }
   }

   #[test]
   fn turns_codes_into_numbers() {
      let answer = refused(&told(404, json!({ "code": "UNKNOWN_CHANNEL", "message": "Unknown channel." })));
      assert_eq!((answer.status, answer.body), (404, json!({ "code": 10003, "message": "Unknown channel." })));
      let answer = refused(&told(400, json!({ "code": "SOMETHING_NEW", "message": "Hm." })));
      assert_eq!(answer.body, json!({ "code": 0, "message": "Hm." }));
      let answer = refused(&told(401, json!({ "code": "UNAUTHORIZED", "message": null })));
      assert_eq!(answer.body, json!({ "code": 0, "message": "401: Unauthorized" }));
   }

   #[test]
   fn survives_odd_bodies() {
      for body in [Value::Null, json!("<html>"), json!([]), json!({ "code": 4, "errors": "no" })] {
         let answer = refused(&told(502, body));
         assert_eq!(answer.status, 502);
         assert_eq!(answer.body["code"], 0);
         assert!(answer.body["message"].as_str().unwrap().contains("having trouble"));
         assert!(answer.body.get("errors").is_none());
      }
   }

   #[test]
   fn nests_the_problems_of_a_form() {
      let answer = refused(&told(400, json!({
         "code": "INVALID_FORM_BODY", "message": "Invalid form body",
         "errors": [
            { "path": "embeds.0.title", "code": "TOO_LONG", "message": "Too long." },
            { "path": "embeds.0.title", "message": "Also odd." },
            { "path": "content", "code": "A", "message": "a" },
            { "path": "root", "code": "B", "message": "b" },
            { "code": "C" },
         ],
      })));
      assert_eq!(answer.body["code"], 50035);
      let errors = &answer.body["errors"];
      assert_eq!(errors["embeds"]["0"]["title"]["_errors"][0], json!({ "code": "TOO_LONG", "message": "Too long." }));
      assert_eq!(errors["embeds"]["0"]["title"]["_errors"][1]["code"], "INVALID");
      assert_eq!(errors["content"]["_errors"][0]["message"], "a");
      assert_eq!(errors["_errors"][0]["code"], "B");
      assert_eq!(errors["_errors"][1]["code"], "C");
   }

   #[test]
   fn keeps_rate_limits() {
      let answer = refused(&told(429, json!({
         "code": "RATE_LIMITED", "message": "Slow down.", "retry_after": 0.5, "global": true,
      })));
      assert_eq!(answer.body, json!({ "code": 0, "message": "Slow down.", "retry_after": 0.5, "global": true }));
      let answer = refused(&told(429, Value::Null));
      assert_eq!((&answer.body["retry_after"], &answer.body["global"]), (&json!(5.0), &json!(false)));
      let answer = refused(&told(400, json!({ "code": "SLOWMODE_RATE_LIMITED", "retry_after": "9" })));
      assert_eq!((answer.status, &answer.body["code"], &answer.body["retry_after"]), (429, &json!(20016), &json!(9.0)));
   }

   #[test]
   fn sends_people_to_the_website() {
      let number = refused(&told(400, json!({ "code": "DISCRIMINATOR_REQUIRED", "message": "Discriminator is required." })));
      assert!(number.body["message"].as_str().unwrap().contains("name#1234"));
      let answer = refused(&told(400, json!({
         "code": "CAPTCHA_REQUIRED", "message": "x", "captcha_provider": "altcha", "altcha_challenge": {},
      })));
      assert!(answer.body["message"].as_str().unwrap().contains("Fluxer website"));
      assert!(answer.body.get("captcha_provider").is_none());
   }

   #[test]
   fn has_its_own_answers() {
      assert_eq!(unreachable().status, 503);
      assert_eq!(login("no")["errors"]["login"]["_errors"][0]["message"], "no");
   }
}
