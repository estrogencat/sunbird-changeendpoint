//! A right click on the Read All plugin's button, which marks every server
//! read on every signed-in account. A left click stays the plugin's own and
//! only reads the account on screen.
//!
//! The account on screen goes through Discord's own Mark As Read. The others
//! send the request that ends in, each to its own server with its own session,
//! and the plugin's settings count for all of them.

use std::{
   collections::{BTreeMap, BTreeSet},
   path::Path,
   sync::atomic::{AtomicBool, Ordering},
   thread,
   time::Duration,
};

use phoenix_runtime::{Control, fetch::Request};
use serde_json::json;

use crate::{
   account_dms, account_servers, clients, read_state, relay,
   servers::{self, Identity},
};

pub const PLUGIN: &str = "read-all";

/// The most channels one request reads.
const AT_ONCE: usize = 100;
/// The wait between two requests of an account.
const PAUSE: Duration = Duration::from_millis(500);

static BUSY: AtomicBool = AtomicBool::new(false);

/// What the plugin's settings page says.
struct Options {
   muted:   bool,
   skipped: BTreeSet<u64>,
}

impl Options {
   fn load() -> Self {
      let mut options = Self {
         muted:   true,
         skipped: BTreeSet::new(),
      };
      let settings = phoenix_runtime::plugins()
         .into_iter()
         .find(|plugin| plugin.name == PLUGIN)
         .map(|plugin| plugin.settings)
         .unwrap_or_default();
      for setting in settings {
         match (setting.key.as_str(), setting.control) {
            ("includeMuted", Control::Switch(on)) => options.muted = on,
            ("blacklistedGuildIds", Control::Text(ids)) => {
               options.skipped = ids.split(',').filter_map(|id| id.trim().parse().ok()).collect();
            },
            _ => {},
         }
      }
      options
   }
}

/// Reads every account's servers in the background, one run at a time.
pub fn run() {
   if BUSY.swap(true, Ordering::AcqRel) {
      return;
   }
   let spawned = thread::Builder::new()
      .name("sunbird-read-everywhere".to_owned())
      .spawn(|| {
         let _ = std::panic::catch_unwind(read_accounts);
         BUSY.store(false, Ordering::Release);
      });
   if let Err(err) = spawned {
      log::warn!("read everywhere: {err}");
      BUSY.store(false, Ordering::Release);
   }
}

/// Reads one server of an account that isn't on screen.
pub fn read_server(user: u64, guild: u64) {
   read_one(user, "Couldn't mark this server as read", move || {
      let (_, accounts) = account_servers::signed_in()?;
      let (_, db) = accounts.iter().find(|(held, _)| *held == user)?;
      account_servers::unread_channels(db, user, true)?.remove(&guild)
   });
}

/// Reads one DM of an account that isn't on screen.
pub fn read_dm(user: u64, channel: u64) {
   read_one(user, "Couldn't mark this DM as read", move || {
      Some(vec![(channel, account_dms::newest(user, channel)?)])
   });
}

/// Reads the channels `unread` finds as `user`, each up to a message, or says
/// `failed`.
fn read_one(
   user: u64,
   failed: &'static str,
   unread: impl FnOnce() -> Option<Vec<(u64, u64)>> + Send + 'static,
) {
   let spawned = thread::Builder::new()
      .name("sunbird-read-one".to_owned())
      .spawn(move || {
         let Some(channels) = unread() else {
            return;
         };
         if let Err(err) = acknowledge(user, &BTreeMap::from([(0, channels)])) {
            log::warn!("read everywhere: a server or DM of account {user}: {err}");
            phoenix_ui_desktop::toast(failed);
         }
         account_dms::reread();
      });
   if let Err(err) = spawned {
      log::warn!("read everywhere: {err}");
   }
}

fn read_accounts() {
   let Some((front, accounts)) = account_servers::signed_in() else {
      phoenix_ui_desktop::toast("Couldn't mark servers as read");
      return;
   };
   let options = Options::load();
   phoenix_ui_desktop::toast("Marking servers as read on every account");
   #[expect(clippy::needless_collect, reason = "starts every account before waiting on one")]
   let results: Vec<Result<usize, String>> = thread::scope(|scope| {
      let running: Vec<_> = accounts
         .iter()
         .map(|(user, db)| scope.spawn(|| read_account(*user, db, *user == front, &options)))
         .collect();
      running
         .into_iter()
         .map(|account| account.join().unwrap_or_else(|_| Err("panicked".to_owned())))
         .collect()
   });
   for ((user, _), result) in accounts.iter().zip(&results) {
      match result {
         Ok(servers) => log::info!("read everywhere: account {user}: {servers} servers"),
         Err(err) => log::warn!("read everywhere: account {user}: {err}"),
      }
   }
   phoenix_ui_desktop::toast(&summary(&results));
}

fn plural(count: usize, word: &str) -> String {
   let ending = if count == 1 { "" } else { "s" };
   format!("{count} {word}{ending}")
}

fn summary(results: &[Result<usize, String>]) -> String {
   let read: Vec<usize> = results
      .iter()
      .filter_map(|result| result.as_ref().ok().copied())
      .filter(|&servers| servers > 0)
      .collect();
   let failed = results.iter().filter(|result| result.is_err()).count();
   let told = if read.is_empty() {
      "No servers marked as read".to_owned()
   } else {
      format!(
         "Marked {} as read on {}",
         plural(read.iter().sum(), "server"),
         plural(read.len(), "account")
      )
   };
   match failed {
      0 if read.is_empty() => "No unread servers on any account".to_owned(),
      0 => told,
      _ => format!("{told} ({} didn't work)", plural(failed, "account")),
   }
}

/// Reads one account's servers, and how many there were.
fn read_account(user: u64, db: &Path, front: bool, options: &Options) -> Result<usize, String> {
   let mut unread = account_servers::unread_channels(db, user, options.muted)
      .ok_or("its servers could not be read")?;
   unread.retain(|guild, _| !options.skipped.contains(guild));
   if unread.is_empty() {
      return Ok(0);
   }
   if front {
      let guilds: Vec<u64> = unread.keys().copied().collect();
      read_state::mark_read(&guilds).map_err(|err| err.to_string())?;
   } else {
      acknowledge(user, &unread)?;
   }
   Ok(unread.len())
}

/// Sends the reads as `user`, to the server the account is on.
fn acknowledge(user: u64, unread: &BTreeMap<u64, Vec<(u64, u64)>>) -> Result<(), String> {
   let own = clients::credentials_of(&user.to_string());
   let credential = own
      .iter()
      .find_map(|bytes| std::str::from_utf8(bytes).ok())
      .ok_or("it is not signed in")?;
   let channels: Vec<(u64, u64)> = unread.values().flatten().copied().collect();
   for (at, chunk) in channels.chunks(AT_ONCE).enumerate() {
      if at > 0 {
         thread::sleep(PAUSE);
      }
      let channels: Vec<_> = chunk
         .iter()
         .map(|(channel, message)| {
            json!({
               "channel_id": channel.to_string(),
               "message_id": message.to_string(),
               "read_state_type": 0,
            })
         })
         .collect();
      let body = json!({ "read_states": channels }).to_string().into_bytes();
      let status = post(user, credential, body)?;
      if !(200..300).contains(&status) {
         return Err(format!("its server answered {status}"));
      }
      relay::announce_read(user, chunk);
   }
   Ok(())
}

fn post(user: u64, credential: &str, body: Vec<u8>) -> Result<i32, String> {
   const PATH: &str = "/read-states/ack-bulk";
   let json = ("Content-Type".to_owned(), "application/json".to_owned());
   match servers::identity(credential) {
      Identity::Discord => {
         let holds = |other: &str| other == credential;
         crate::discord::send_holding(
            &holds,
            "POST",
            &format!("{}{PATH}", servers::DISCORD_API),
            vec![json],
            body,
         )
         .map(|answer| answer.status)
         .map_err(|err| err.to_string())
      },
      Identity::Jwt(id) if id == user => {
         let routes = servers::routes();
         let server = routes
            .home(user)
            .ok_or("no known server holds it")?;
         crate::fetch::send(&Request {
            url: format!("{}{PATH}", server.api),
            method: "POST".to_owned(),
            headers: vec![json, ("Authorization".to_owned(), credential.to_owned())],
            body: Some(body),
            follow_redirects: false,
         })
         .map(|answer| answer.status)
         .map_err(|err| err.to_string())
      },
      Identity::Fluxer(id) if id == user => {
         let headers = [json, ("Authorization".to_owned(), credential.to_owned())];
         phoenix_spacebar::fluxer::claim("POST", &format!("{}{PATH}", servers::DISCORD_API), &headers, &body)
            .map(|claim| claim.respond().status)
            .ok_or_else(|| "no known server holds it".to_owned())
      },
      Identity::Jwt(_) | Identity::Fluxer(_) | Identity::Unreadable => Err("its session is unreadable".to_owned()),
   }
}

#[cfg(test)]
mod tests {
   use super::summary;

   #[test]
   fn sums_up_every_account() {
      let failed = || Err(String::new());
      assert_eq!(summary(&[Ok(0), Ok(0)]), "No unread servers on any account");
      assert_eq!(summary(&[Ok(1), Ok(0)]), "Marked 1 server as read on 1 account");
      assert_eq!(
         summary(&[Ok(5), Ok(2), failed()]),
         "Marked 7 servers as read on 2 accounts (1 account didn't work)"
      );
      assert_eq!(summary(&[Ok(0), failed()]), "No servers marked as read (1 account didn't work)");
   }
}
