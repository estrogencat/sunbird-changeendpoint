//! Whose server a picture is on.
//!
//! Every account's pictures have addresses on Discord's CDN, and with several
//! windows open no single account is the one on screen. Their addresses name
//! people, servers, channels, emoji and stickers by id, which an account's
//! cache has if it knows them. What none has, as someone's new avatar, goes by
//! what else the same fetcher loads, since each account has its own.

use std::{
   collections::HashMap,
   path::Path,
   sync::{
      Mutex,
      MutexGuard,
      PoisonError,
   },
   time::{
      Duration,
      Instant,
   },
};

use crate::{
   account_servers,
   servers::{
      self,
      Identity,
   },
};

/// How long the caches are taken to know no more than when they were read.
const REREAD: Duration = Duration::from_secs(10);
/// Every id a picture's address may name, each kind in one row, as a query
/// answers only so many.
const IDS: [&str; 5] = [
   "SELECT group_concat(k) FROM users",
   "SELECT group_concat(k) FROM guilds",
   "SELECT group_concat(substr(k, -20)) FROM channels",
   "SELECT group_concat(json_extract(e.value, '$.id')) FROM guild_emojis, json_each(CAST(v AS TEXT)) e",
   "SELECT group_concat(json_extract(e.value, '$.id')) FROM guild_stickers, json_each(CAST(v AS TEXT)) e",
];
/// Numbers under this are no ids, as in the default avatars' addresses.
const LEAST_ID: u64 = 1 << 32;

struct Known {
   read:     Option<Instant>,
   owners:   Option<HashMap<u64, Identity>>,
   /// How many pictures of each server a fetcher loaded.
   fetchers: Option<HashMap<usize, Vec<(Identity, u32)>>>,
}

static KNOWN: Mutex<Known> = Mutex::new(Known {
   read:     None,
   owners:   None,
   fetchers: None,
});

fn known() -> MutexGuard<'static, Known> {
   KNOWN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The account whose server has the picture at `url`, which `fetcher` loads.
pub fn owner(url: &str, fetcher: usize) -> Option<Identity> {
   known().owner(&ids_in(url), fetcher)
}

impl Known {
   fn owner(&mut self, ids: &[u64], fetcher: usize) -> Option<Identity> {
      let mut found = self.find(ids);
      let old = self.read.is_none_or(|at| at.elapsed() >= REREAD);
      if found.is_none() && !ids.is_empty() && old {
         // the others wait for it, as they would only ask the wrong server.
         self.owners = read();
         self.read = Some(Instant::now());
         found = self.find(ids);
      }
      let loads = self.fetchers.get_or_insert_default().entry(fetcher).or_default();
      let Some(found) = found else {
         return mostly(loads);
      };
      match loads.iter_mut().find(|(held, _)| *held == found) {
         Some((_, count)) => *count = count.saturating_add(1),
         None => loads.push((found, 1)),
      }
      Some(found)
   }

   fn find(&self, ids: &[u64]) -> Option<Identity> {
      let owners = self.owners.as_ref()?;
      ids.iter().find_map(|id| owners.get(id).copied())
   }
}

/// The server most of a fetcher's pictures are on.
fn mostly(loads: &[(Identity, u32)]) -> Option<Identity> {
   loads.iter().max_by_key(|(_, count)| *count).map(|&(held, _)| held)
}

/// The ids in the path of a picture on Discord's CDN, in order.
fn ids_in(url: &str) -> Vec<u64> {
   let path = ["https://cdn.discordapp.com/", "https://media.discordapp.net/"]
      .into_iter()
      .find_map(|host| url.strip_prefix(host));
   path
      .unwrap_or_default()
      .split(['?', '#'])
      .next()
      .unwrap_or_default()
      .split('/')
      .skip(1)
      .filter_map(|part| part.split('.').next()?.parse().ok())
      .filter(|&id| id >= LEAST_ID)
      .collect()
}

fn read() -> Option<HashMap<u64, Identity>> {
   let (_, accounts) = account_servers::signed_in()?;
   let mut owners = HashMap::new();
   for (user, db) in accounts {
      let identity = servers::identity_of_user(user).unwrap_or(Identity::Discord);
      for sql in IDS {
         for id in ids_of(&db, sql) {
            owners.entry(id).or_insert(identity);
         }
      }
   }
   Some(owners)
}

fn ids_of(db: &Path, sql: &str) -> Vec<u64> {
   phoenix_runtime::store::query(db, sql, &[]).map_or_else(
      |_| Vec::new(),
      |rows| {
         let ids = rows.rows.first().and_then(|row| row.first()?.text()).unwrap_or_default();
         ids.split(',').filter_map(|id| id.parse().ok()).collect()
      },
   )
}

#[cfg(test)]
mod tests {
   use super::{
      Identity,
      ids_in,
      mostly,
   };

   #[test]
   fn reads_the_ids_of_an_address() {
      let ids = |path: &str| ids_in(&format!("https://cdn.discordapp.com/{path}"));
      let (one, two) = (1_006_649_183_970_562_092, 913_099_571_993_923_654);
      assert_eq!(ids(&format!("avatars/{one}/abc.png?size=64")), [one]);
      assert_eq!(ids(&format!("stickers/{two}.webp")), [two]);
      assert_eq!(ids(&format!("guilds/{one}/users/{two}/avatars/a.png")), [one, two]);
      assert_eq!(ids("embed/avatars/3.png"), [] as [u64; 0]);
      assert_eq!(ids_in(&format!("https://example.org/avatars/{one}/a.png")), [] as [u64; 0]);
   }

   #[test]
   fn a_fetcher_goes_by_most_of_its_pictures() {
      assert!(mostly(&[]).is_none());
      let loads = [(Identity::Discord, 2), (Identity::Jwt(7), 9)];
      assert_eq!(mostly(&loads), Some(Identity::Jwt(7)));
   }
}
