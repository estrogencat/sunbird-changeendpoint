//! Whose server a picture is on.
//!
//! Every account's pictures have addresses on Discord's CDN, and with several
//! windows open no single account is the one on screen. Their addresses name
//! people, servers, channels, emoji and stickers by id, which an account's
//! cache has if it knows them. What none has, as someone's new avatar, goes by
//! what else the same fetcher loads, since each account has its own. So does
//! who is in several, as Phoenix puts some people in every account's.

use std::{
   collections::{
      HashMap,
      hash_map::Entry,
   },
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
   owners:   Option<Owners>,
   /// How many pictures of each server a fetcher loaded.
   fetchers: Option<HashMap<usize, Vec<(Identity, u32)>>>,
}

#[derive(Default)]
struct Owners {
   first: HashMap<u64, Identity>,
   /// Every account that knows an id, when it isn't only one.
   all:   HashMap<u64, Vec<Identity>>,
}

impl Owners {
   fn add(&mut self, id: u64, identity: Identity) {
      match self.first.entry(id) {
         Entry::Vacant(entry) => {
            entry.insert(identity);
         },
         Entry::Occupied(entry) => {
            let all = self.all.entry(id).or_insert_with(|| vec![*entry.get()]);
            if !all.contains(&identity) {
               all.push(identity);
            }
         },
      }
   }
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
   known().owner(&ids_in(url), fetcher, servers::viewing())
}

impl Known {
   fn owner(&mut self, ids: &[u64], fetcher: usize, viewer: Option<Identity>) -> Option<Identity> {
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
      if let Some(all) = ids.iter().find_map(|id| self.owners.as_ref()?.all.get(id)) {
         let held = loads.iter().copied().filter(|(held, _)| all.contains(held)).collect::<Vec<_>>();
         return mostly(&held).or_else(|| viewer.filter(|viewer| all.contains(viewer))).or(Some(found));
      }
      match loads.iter_mut().find(|(held, _)| *held == found) {
         Some((_, count)) => *count = count.saturating_add(1),
         None => loads.push((found, 1)),
      }
      Some(found)
   }

   fn find(&self, ids: &[u64]) -> Option<Identity> {
      let owners = self.owners.as_ref()?;
      ids.iter().find_map(|id| owners.first.get(id).copied())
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

fn read() -> Option<Owners> {
   let (_, accounts) = account_servers::signed_in()?;
   let mut owners = Owners::default();
   for (user, db) in accounts {
      let identity = servers::identity_of_user(user).unwrap_or(Identity::Discord);
      for sql in IDS {
         for id in ids_of(&db, sql) {
            owners.add(id, identity);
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
      Known,
      Owners,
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
   fn who_is_in_several_accounts_goes_by_the_fetcher() {
      let (one, two) = (Identity::Jwt(1), Identity::Jwt(2));
      let mut owners = Owners::default();
      for (id, identity) in [(71, one), (72, two), (73, one), (73, two), (73, two)] {
         owners.add(id, identity);
      }
      let mut known = Known {
         read:     Some(std::time::Instant::now()),
         owners:   Some(owners),
         fetchers: None,
      };
      // nothing to go by yet but the account on screen
      assert_eq!(known.owner(&[73], 9, Some(two)), Some(two));
      assert_eq!(known.owner(&[73], 9, Some(Identity::Discord)), Some(one));
      assert_eq!(known.owner(&[72], 9, Some(one)), Some(two));
      assert_eq!(known.owner(&[73], 9, Some(one)), Some(two));
      assert_eq!(known.owner(&[73], 8, Some(one)), Some(one));
   }

   #[test]
   fn a_fetcher_goes_by_most_of_its_pictures() {
      assert!(mostly(&[]).is_none());
      let loads = [(Identity::Discord, 2), (Identity::Jwt(7), 9)];
      assert_eq!(mostly(&loads), Some(Identity::Jwt(7)));
   }
}
