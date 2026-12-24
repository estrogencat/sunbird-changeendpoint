//! Logging in as a bot, on any server but Discord.
//!
//! A Spacebar bot is an account that only has a token, so while the log in
//! page's switch is on, the email field takes one. Sunbird checks it with the
//! server and answers the login itself, so the token never leaves as an email.
//!
//! Discord doesn't allow this. The switch is off whenever new logins go to
//! Discord, and a Discord token is refused without being sent anywhere.

use std::sync::atomic::{AtomicBool, Ordering};

use phoenix_runtime::fetch::Request;
use serde_json::{Value, json};

use crate::servers::{self, Identity, Kind};

static ON: AtomicBool = AtomicBool::new(false);

/// Whether the log in page takes a bot's token.
pub fn on() -> bool {
   ON.load(Ordering::Relaxed) && offered()
}

/// Whether new logins go to a server that lets bots log in.
#[must_use]
pub fn offered() -> bool {
   let routes = servers::routes();
   let key = routes.login_key();
   key != "discord" && routes.server(&key).is_some_and(|server| server.kind == Kind::Spacebar)
}

pub fn set(on: bool) {
   ON.store(on && offered(), Ordering::Relaxed);
}

pub struct Bot {
   id:    u64,
   token: String,
}

const TRY_AGAIN: &str = "Something went wrong. Try again in a bit.";

/// The bot token typed into the email field.
pub fn typed(body: &[u8]) -> Result<Bot, String> {
   #[derive(serde::Deserialize)]
   struct Login {
      login: String,
   }
   let Ok(Login { login }) = serde_json::from_slice::<Login>(body) else {
      return Err(TRY_AGAIN.to_owned());
   };
   let token = servers::bare_token(login.trim());
   match servers::identity(token) {
      Identity::Jwt(id) => {
         Ok(Bot {
            id,
            token: token.to_owned(),
         })
      },
      Identity::Discord if servers::discord_user_id(token).is_some() => {
         Err("Discord bots can't log in here. Use a bot from this server.".to_owned())
      },
      Identity::Discord | Identity::Fluxer(_) | Identity::Unreadable => {
         Err("This isn't a bot token. Copy it from your bot's page and paste it here.".to_owned())
      },
   }
}

/// Asks `server` whose token this is.
pub fn ask(bot: Bot, server: &str) -> Result<Bot, String> {
   let routes = servers::routes();
   let Some(found) = routes.server(server) else {
      return Err(TRY_AGAIN.to_owned());
   };
   let name = found.name.as_deref().unwrap_or(server);
   let host = crate::host().ok_or_else(|| TRY_AGAIN.to_owned())?;
   let answer = (host.fetch)(&Request {
      url: format!("{}/users/@me", found.api),
      method: "GET".to_owned(),
      headers: vec![
         ("Accept".to_owned(), "application/json".to_owned()),
         ("Authorization".to_owned(), bot.token.clone()),
      ],
      body: None,
      follow_redirects: false,
   });
   let answer = match answer {
      Ok(answer) => answer,
      Err(err) => {
         log::warn!("bot login: {server}: {err}");
         return Err(format!("Couldn't reach {name}. Try again in a bit."));
      },
   };
   log::info!("bot login: {server} answered {}", answer.status);
   verdict(answer.status, &answer.body, bot, name)
}

fn verdict(status: i32, body: &[u8], bot: Bot, name: &str) -> Result<Bot, String> {
   #[derive(serde::Deserialize)]
   struct Me {
      id:  String,
      bot: Option<bool>,
   }
   match status {
      200..300 => {},
      400..500 if status != 429 => {
         return Err(format!("{name} didn't accept this token. Check it and try again."));
      },
      _ => return Err(format!("Couldn't reach {name}. Try again in a bit.")),
   }
   let me = serde_json::from_slice::<Me>(body)
      .ok()
      .filter(|me| me.id == bot.id.to_string())
      .ok_or_else(|| TRY_AGAIN.to_owned())?;
   if me.bot == Some(false) {
      return Err("This token isn't a bot's. Turn off the bot switch and log in with your email.".to_owned());
   }
   Ok(bot)
}

/// The answer to a login as `bot`, or why it can't be.
#[must_use]
pub fn answer(bot: Result<Bot, String>) -> (u16, Value) {
   match bot {
      Ok(bot) => (200, json!({ "user_id": bot.id.to_string(), "token": bot.token })),
      // Discord's shape for a wrong field, which the page shows at the email.
      Err(message) => {
         (
            400,
            json!({
               "code": 50035,
               "message": "Invalid Form Body",
               "errors": { "login": { "_errors": [{ "code": "INVALID_LOGIN", "message": message }] } },
            }),
         )
      },
   }
}

#[cfg(test)]
mod tests {
   use super::{Bot, typed, verdict};

   const HEADER: &str = "eyJhbGciOiJFUzUxMiIsInR5cCI6IkpXVCJ9";

   fn login(token: &str) -> Vec<u8> {
      serde_json::to_vec(&serde_json::json!({ "login": token, "password": "" })).unwrap()
   }

   #[test]
   fn takes_only_spacebar_tokens() {
      // {"id":"1234","iat":1}
      let token = format!("{HEADER}.eyJpZCI6IjEyMzQiLCJpYXQiOjF9.sig");
      for text in [token.clone(), format!(" Bot {token}\n")] {
         let bot = typed(&login(&text)).ok().unwrap();
         assert_eq!((bot.id, bot.token), (1234, token.clone()));
      }
      // "80351110224678912" in base64, how Discord's tokens start.
      let discord = typed(&login("Bot ODAzNTExMTAyMjQ2Nzg5MTI.abc.def")).err().unwrap();
      assert!(discord.starts_with("Discord bots"));
      assert!(typed(&login("someone@example.com")).is_err());
      assert!(typed(b"").is_err());
   }

   #[test]
   fn takes_only_the_bot_itself() {
      let check = |status, body: &str| {
         let bot = Bot {
            id:    1234,
            token: String::new(),
         };
         verdict(status, body.as_bytes(), bot, "Spacebar").is_ok()
      };
      assert!(check(200, r#"{"id":"1234","bot":true}"#));
      assert!(check(200, r#"{"id":"1234"}"#));
      assert!(!check(200, r#"{"id":"1234","bot":false}"#));
      assert!(!check(200, r#"{"id":"5","bot":true}"#));
      assert!(!check(401, r#"{"id":"1234","bot":true}"#));
      assert!(!check(502, ""));
   }
}
