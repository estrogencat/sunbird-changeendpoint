//! Logging in as a bot, on any server but Discord. A Spacebar bot is an
//! account that only has a token, so while the login form's switch is on, the
//! email field takes one. Sunbird checks it with the server and answers the
//! login itself, so the token never leaves as an email.
//!
//! Discord doesn't allow this. The switch is off whenever new logins go to
//! Discord, and a Discord token is refused without being sent anywhere.

use std::{
   panic,
   sync::{
      Arc,
      Mutex,
      OnceLock,
      PoisonError,
      atomic::{AtomicBool, Ordering},
   },
   task::Waker,
   thread,
};

use phoenix_hook::image::Image;
use phoenix_runtime::{discord::RequestAction, fetch::Request};
use phoenix_sigs::locate::sunbird;
use serde_json::{Value, json};

use crate::servers::{self, Identity};

/// `fn(login: &str, password: &str) -> u8`, a Rust ABI function whose pointer
/// pairs sit in registers on Win64 and System V alike.
type FilledFn = unsafe extern "C" fn(*const u8, usize, *const u8, usize) -> u8;

const LOGIN_EMPTY: u8 = 0;
const FILLED: u8 = 2;

static ORIGINAL: OnceLock<FilledFn> = OnceLock::new();
static ON: AtomicBool = AtomicBool::new(false);

pub fn install(image: &Image<'static>) {
   let func = match sunbird::login_filled(image) {
      Ok(func) => func,
      Err(err) => {
         log::warn!("bot login: {err}, the password can't stay empty");
         return;
      },
   };
   // SAFETY: runs from `prepare` before Discord's threads, and `detour` has the
   // check's four-argument ABI.
   match unsafe { image.hook_entry(func, detour as *const () as usize) } {
      Ok(trampoline) => {
         // SAFETY: the trampoline replays the entry and jumps back into `func`.
         let _ = ORIGINAL.set(unsafe { std::mem::transmute::<usize, FilledFn>(trampoline) });
         log::info!("bot login: hooked the empty field check @ {func:#x}");
      },
      Err(err) => log::warn!("bot login: hook failed: {err}, the password can't stay empty"),
   }
}

unsafe extern "C" fn detour(
   login: *const u8,
   login_len: usize,
   password: *const u8,
   password_len: usize,
) -> u8 {
   if panic::catch_unwind(on).unwrap_or(false) {
      return if login_len == 0 { LOGIN_EMPTY } else { FILLED };
   }
   // SAFETY: forwards every argument to the original check.
   unsafe { ORIGINAL.wait()(login, login_len, password, password_len) }
}

/// Whether the login form takes a bot's token.
pub fn on() -> bool {
   ON.load(Ordering::Relaxed) && offered()
}

/// Whether new logins go to a server that lets bots log in.
pub fn offered() -> bool {
   let routes = servers::routes();
   let key = routes.login_key();
   key != "discord" && routes.server(&key).is_some()
}

pub fn set(on: bool) {
   ON.store(on && offered(), Ordering::Relaxed);
}

/// Whether the password can stay empty.
pub fn skips_password() -> bool {
   ORIGINAL.get().is_some()
}

/// A login waiting for the server's word on its token.
pub struct Check {
   server: String,
   state:  Mutex<State>,
}

#[derive(Default)]
struct State {
   verdict: Option<Result<Bot, String>>,
   waker:   Option<Waker>,
}

struct Bot {
   id:    u64,
   token: String,
}

impl Check {
   fn settle(&self, verdict: Result<Bot, String>) {
      let waker = {
         let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
         state.verdict = Some(verdict);
         state.waker.take()
      };
      if let Some(waker) = waker {
         waker.wake();
      }
   }

   /// The login's answer once the server had its say, else `None`, and
   /// `waker` is woken when it did.
   pub fn poll(&self, waker: &Waker) -> Option<RequestAction> {
      let verdict = {
         let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
         let Some(verdict) = state.verdict.take() else {
            state.waker = Some(waker.clone());
            return None;
         };
         drop(state);
         verdict
      };
      Some(match verdict {
         Ok(bot) => {
            servers::record_login(&bot.token, &self.server);
            accepted(&bot)
         },
         Err(message) => refused(&message),
      })
   }
}

/// The check a login request waits for while the switch is on, `None` for any
/// other request.
pub fn asked(method: &str, url: &str, authorization: Option<&str>, body: &[u8]) -> Option<Arc<Check>> {
   if !ON.load(Ordering::Relaxed) || !url.split('?').next()?.ends_with("/auth/login") {
      return None;
   }
   let server = servers::login_target(method, url, authorization)?;
   let check = Arc::new(Check {
      server,
      state: Mutex::default(),
   });
   let token = match typed(body) {
      Ok(token) => token,
      Err(message) => {
         check.settle(Err(message));
         return Some(check);
      },
   };
   let asking = Arc::clone(&check);
   let started = thread::Builder::new()
      .name("sunbird-bot-login".to_owned())
      .spawn(move || {
         // The login waits until this settles, so a panic must not skip it.
         let verdict = panic::catch_unwind(|| ask(token, &asking.server))
            .unwrap_or_else(|_| Err(TRY_AGAIN.to_owned()));
         asking.settle(verdict);
      });
   if let Err(err) = started {
      log::warn!("bot login: {err}");
      check.settle(Err(TRY_AGAIN.to_owned()));
   }
   Some(check)
}

const TRY_AGAIN: &str = "Something went wrong. Try again in a bit.";

/// The bot token typed into the email field.
fn typed(body: &[u8]) -> Result<Bot, String> {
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
      Identity::Discord | Identity::Unreadable => {
         Err("This isn't a bot token. Copy it from your bot's page and paste it here.".to_owned())
      },
   }
}

/// Asks `server` whose token this is.
fn ask(bot: Bot, server: &str) -> Result<Bot, String> {
   let routes = servers::routes();
   let Some(found) = routes.server(server) else {
      return Err(TRY_AGAIN.to_owned());
   };
   let name = found.name.as_deref().unwrap_or(server);
   let answer = crate::fetch::send(&Request {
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

fn respond(status: u16, body: &Value) -> RequestAction {
   RequestAction::Respond {
      status,
      body: body.to_string().into_bytes(),
   }
}

fn accepted(bot: &Bot) -> RequestAction {
   respond(200, &json!({ "user_id": bot.id.to_string(), "token": bot.token }))
}

/// Discord's shape for a wrong field, which the form shows at the email.
fn refused(message: &str) -> RequestAction {
   respond(
      400,
      &json!({
         "code": 50035,
         "message": "Invalid Form Body",
         "errors": { "login": { "_errors": [{ "code": "INVALID_LOGIN", "message": message }] } },
      }),
   )
}

/// The answer to a login that can't wait for its check.
pub fn unavailable() -> RequestAction {
   refused(TRY_AGAIN)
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
