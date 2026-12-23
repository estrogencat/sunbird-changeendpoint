//! Unread DMs of the accounts that aren't on screen, which the server list
//! shows under Home the way Discord shows those of the one that is.
//!
//! A thread reads them from each account's own cache, whether the list is
//! drawn or not, as nothing redraws it for a message to another account.

use std::{
   collections::{
      BTreeMap,
      BTreeSet,
   },
   path::Path,
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
   },
   thread::{
      self,
      Thread,
   },
   time::{
      Duration,
      Instant,
   },
};

use phoenix_runtime::store::{
   self,
   Cell,
};

use crate::{
   account_servers,
   tween::Tween,
};

const REREAD: Duration = Duration::from_secs(3);
/// How long a DM takes to come or go.
const TIME: Duration = Duration::from_millis(200);
/// `Channel.type` of a DM and a group.
const DM: u8 = 1;
const GROUP: u8 = 3;
/// `Relationship.type` of a blocked user.
const BLOCKED: u8 = 2;
/// The most people a group is named after.
const NAMED: usize = 4;

/// A DM or group with unread messages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dm {
   pub user:     u64,
   pub channel:  u64,
   pub name:     String,
   /// Its picture's address, without a size.
   pub picture:  Option<String>,
   /// Whose id that address has, the person's or the group's.
   pub pictured: u64,
   pub unread:   u32,
   /// Its newest message.
   pub newest:   u64,
}

/// A DM in the list, and how much of its room it takes, from 0 to 1.
#[derive(Clone)]
struct Tile {
   dm:    Dm,
   share: Tween,
   going: bool,
}

struct Known {
   /// The account on screen the tiles are for.
   front: u64,
   /// Every account's, newest first, or `None` before they were read.
   all:   Option<Vec<Dm>>,
   tiles: Vec<Tile>,
}

/// A window's own tiles, see [`crate::rail_views`].
#[derive(Default)]
pub struct View {
   front: u64,
   tiles: Vec<Tile>,
}

/// Trades the tiles held here for `view`'s.
pub fn swap(view: &mut View) {
   let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
   std::mem::swap(&mut known.front, &mut view.front);
   std::mem::swap(&mut known.tiles, &mut view.tiles);
}

static KNOWN: Mutex<Known> = Mutex::new(Known {
   front: 0,
   all:   None,
   tiles: Vec::new(),
});
/// The DMs read last, for the next frame to take.
static READ: Mutex<Option<Vec<Dm>>> = Mutex::new(None);

/// Brings the tiles up to date for a frame of the list, `front` being the
/// account on screen and `elsewhere` the ones in other windows. In a `fresh`
/// list they are just there.
pub fn step(front: u64, elsewhere: &[u64], now: Instant, fresh: bool) {
   reader();
   let read = READ.lock().unwrap_or_else(PoisonError::into_inner).take();
   let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
   let still = fresh || known.front != front || known.all.is_none();
   known.front = front;
   if read.is_some() {
      known.all = read;
   }
   let shown = known
      .all
      .iter()
      .flatten()
      .filter(|dm| front != 0 && dm.user != front && !elsewhere.contains(&dm.user))
      .cloned()
      .collect();
   known.tiles = merged(std::mem::take(&mut known.tiles), shown, still, now);
}

/// `shown` as tiles, the ones not among `tiles` yet growing in, and the ones
/// only there shrinking away where they were.
fn merged(tiles: Vec<Tile>, shown: Vec<Dm>, still: bool, now: Instant) -> Vec<Tile> {
   let same = |a: &Dm, b: &Dm| (a.user, a.channel) == (b.user, b.channel);
   let mut next: Vec<Tile> = shown
      .into_iter()
      .map(|dm| {
         let held = tiles.iter().find(|tile| same(&tile.dm, &dm));
         let mut share = match held {
            Some(held) if !still => held.share,
            _ => Tween::resting(if still { 1.0 } else { 0.0 }, now),
         };
         share.toward(1.0, TIME, now);
         Tile { dm, share, going: false }
      })
      .collect();
   if still {
      return next;
   }
   for (at, mut tile) in tiles.into_iter().enumerate() {
      if next.iter().any(|held| same(&held.dm, &tile.dm)) || tile.going && tile.share.settled(now) {
         continue;
      }
      tile.share.toward(0.0, TIME, now);
      tile.going = true;
      next.insert(at.min(next.len()), tile);
   }
   next
}

/// The DMs to draw, top to bottom, each with how much of its room it takes.
pub fn tiles(now: Instant) -> Vec<(Dm, f32)> {
   KNOWN
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .tiles
      .iter()
      .map(|tile| (tile.dm.clone(), tile.share.at(now)))
      .collect()
}

/// How much of its room each DM takes, top to bottom.
pub fn shares(now: Instant) -> Vec<f32> {
   KNOWN
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .tiles
      .iter()
      .map(|tile| tile.share.at(now))
      .collect()
}

/// Whether any DM still comes or goes.
pub fn moving(now: Instant) -> bool {
   KNOWN
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .tiles
      .iter()
      .any(|tile| tile.going || !tile.share.settled(now))
}

/// The account whose unread DM has a picture with `id` in its address.
pub fn picture_owner(id: u64) -> Option<u64> {
   KNOWN
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .all
      .iter()
      .flatten()
      .find(|dm| dm.pictured == id)
      .map(|dm| dm.user)
}

/// The newest message of an account's unread DM.
pub fn newest(user: u64, channel: u64) -> Option<u64> {
   KNOWN
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .all
      .iter()
      .flatten()
      .find(|dm| (dm.user, dm.channel) == (user, channel))
      .map(|dm| dm.newest)
}

/// Reads the DMs again soon, as one was just read or an account switched to.
pub fn reread() {
   if let Some(reader) = reader() {
      reader.unpark();
   }
}

/// The thread that reads the DMs, started the first time.
fn reader() -> Option<&'static Thread> {
   static READER: OnceLock<Option<Thread>> = OnceLock::new();
   READER
      .get_or_init(|| {
         thread::Builder::new()
            .name("sunbird-account-dms".to_owned())
            .spawn(|| {
               let mut last = None;
               loop {
                  let read = std::panic::catch_unwind(read_all).ok().flatten();
                  if read.is_some() && read != last {
                     last.clone_from(&read);
                     *READ.lock().unwrap_or_else(PoisonError::into_inner) = read;
                     crate::server_list::invalidate();
                  }
                  thread::park_timeout(REREAD);
               }
            })
            .inspect_err(|err| log::warn!("account dms: {err}"))
            .ok()
            .map(|handle| handle.thread().clone())
      })
      .as_ref()
}

/// Every account's unread DMs, newest first.
fn read_all() -> Option<Vec<Dm>> {
   let (_, accounts) = account_servers::signed_in()?;
   let mut dms: Vec<Dm> = accounts
      .iter()
      .flat_map(|(user, db)| dms_of(db, *user).unwrap_or_default())
      .collect();
   dms.sort_by_key(|dm| std::cmp::Reverse(dm.newest));
   Some(dms)
}

/// The DMs with a ping count, as Discord counts every message in one that isn't
/// muted. Channels outside servers have a zero in the server's place.
const UNREAD: &str = "SELECT c.v, json_extract(CAST(r.v AS TEXT), '$.mention_count'), \
                      json_extract(CAST(r.v AS TEXT), '$.last_message_id') FROM channels c JOIN \
                      read_states r ON r.k = substr(c.k, -20) WHERE c.k < '00000000000000000001' \
                      AND json_extract(CAST(r.v AS TEXT), '$.mention_count') > 0";

#[derive(serde::Deserialize)]
struct Channel {
   id:                 String,
   #[serde(rename = "type")]
   kind:               u8,
   name:               Option<String>,
   icon:               Option<String>,
   last_message_id:    Option<String>,
   #[serde(default)]
   recipient_ids:      Vec<String>,
   is_message_request: Option<bool>,
   is_spam:            Option<bool>,
}

#[derive(serde::Deserialize)]
struct Person {
   username:      String,
   global_name:   Option<String>,
   discriminator: Option<String>,
   avatar:        Option<String>,
}

impl Person {
   fn name(self) -> String {
      self.global_name.filter(|name| !name.is_empty()).unwrap_or(self.username)
   }
}

/// What the account made of the people it knows: who it blocked, and the
/// nicknames it gave them.
#[derive(Default)]
struct Relations {
   blocked:   BTreeSet<u64>,
   nicknames: BTreeMap<u64, String>,
}

fn dms_of(db: &Path, user: u64) -> Option<Vec<Dm>> {
   let rows = store::query(db, UNREAD, &[])
      .inspect_err(|err| log::warn!("account dms: an account's unread DMs: {err}"))
      .ok()?;
   if rows.rows.is_empty() {
      return Some(Vec::new());
   }
   let relations = relations_of(db).unwrap_or_default();
   let cdn = account_servers::cdn_of(user);
   Some(
      rows
         .rows
         .iter()
         .filter_map(|row| {
            let channel = serde_json::from_str::<Channel>(row.first()?.text()?).ok()?;
            let unread = match row.get(1)? {
               Cell::Integer(count) => u32::try_from(*count).ok()?,
               _ => return None,
            };
            let read = row.get(2).and_then(Cell::text).and_then(|id| id.parse().ok());
            dm_of(channel, user, unread, read.unwrap_or(0), &cdn, &relations, |id| person(db, id))
         })
         .collect(),
   )
}

fn dm_of(
   channel: Channel,
   user: u64,
   unread: u32,
   read: u64,
   cdn: &str,
   relations: &Relations,
   person: impl Fn(u64) -> Option<Person>,
) -> Option<Dm> {
   if channel.is_message_request == Some(true) || channel.is_spam == Some(true) {
      return None;
   }
   let id: u64 = channel.id.parse().ok()?;
   let people: Vec<u64> = channel.recipient_ids.iter().filter_map(|id| id.parse().ok()).collect();
   let known = |id: &u64| {
      let nickname = relations.nicknames.get(id).cloned();
      nickname.or_else(|| person(*id).map(Person::name))
   };
   let named = channel.name.filter(|name| !name.is_empty());
   let (name, picture, pictured) = match channel.kind {
      DM => {
         let them = *people.first()?;
         if relations.blocked.contains(&them) {
            return None;
         }
         let name = known(&them).or(named)?;
         (name, Some(avatar(cdn, them, person(them).as_ref())), them)
      },
      GROUP => {
         let name = named.unwrap_or_else(|| {
            people.iter().take(NAMED).filter_map(known).collect::<Vec<_>>().join(", ")
         });
         let icon = channel.icon.filter(|hash| !hash.is_empty());
         (name, icon.map(|hash| format!("{cdn}/channel-icons/{id}/{hash}.png")), id)
      },
      _ => return None,
   };
   let newest = channel.last_message_id.and_then(|id| id.parse().ok()).unwrap_or(0).max(read);
   Some(Dm {
      user,
      channel: id,
      name,
      picture,
      pictured,
      unread,
      newest,
   })
}

/// The address of `person`'s picture, or of the one Discord gives an account
/// without its own.
fn avatar(cdn: &str, id: u64, person: Option<&Person>) -> String {
   let hash = person
      .and_then(|person| person.avatar.as_deref())
      .filter(|hash| !hash.is_empty());
   if let Some(hash) = hash {
      return format!("{cdn}/avatars/{id}/{hash}.png");
   }
   let tag = person
      .and_then(|person| person.discriminator.as_deref()?.parse::<u64>().ok())
      .unwrap_or(0);
   let color = if tag == 0 { (id >> 22) % 6 } else { tag % 5 };
   format!("{cdn}/embed/avatars/{color}.png")
}

fn person(db: &Path, id: u64) -> Option<Person> {
   let rows =
      store::query(db, "SELECT v FROM users WHERE k = ?1", &[format!("{id:020}")]).ok()?;
   serde_json::from_str(rows.first("v")?.text()?).ok()
}

fn relations_of(db: &Path) -> Option<Relations> {
   #[derive(serde::Deserialize)]
   struct Relation {
      id:       String,
      #[serde(rename = "type")]
      kind:     u8,
      nickname: Option<String>,
   }
   let rows = store::query(db, "SELECT v FROM relationships", &[]).ok()?;
   let mut relations = Relations::default();
   for row in &rows.rows {
      let Some(relation) = row
         .first()
         .and_then(Cell::text)
         .and_then(|text| serde_json::from_str::<Relation>(text).ok())
      else {
         continue;
      };
      let Ok(id) = relation.id.parse() else {
         continue;
      };
      if relation.kind == BLOCKED {
         relations.blocked.insert(id);
      }
      if let Some(nickname) = relation.nickname.filter(|name| !name.is_empty()) {
         relations.nicknames.insert(id, nickname);
      }
   }
   Some(relations)
}

#[cfg(test)]
mod tests {
   use super::*;

   fn dm(user: u64, channel: u64) -> Dm {
      Dm {
         user,
         channel,
         name: String::new(),
         picture: None,
         pictured: channel,
         unread: 1,
         newest: 0,
      }
   }

   fn channels(tiles: &[Tile]) -> Vec<u64> {
      tiles.iter().map(|tile| tile.dm.channel).collect()
   }

   #[test]
   fn a_dm_grows_in_and_shrinks_away_in_its_place() {
      let start = Instant::now();
      let end = start + TIME;
      let tiles = merged(Vec::new(), vec![dm(1, 1), dm(1, 2)], true, start);
      assert!(tiles.iter().all(|tile| tile.share.settled(start)));
      let tiles = merged(tiles, vec![dm(2, 3), dm(1, 2)], false, start);
      assert_eq!(channels(&tiles), [1, 3, 2]);
      assert!(tiles[1].share.at(start) < 0.01);
      let tiles = merged(tiles, vec![dm(2, 3), dm(1, 2)], false, end);
      assert_eq!(channels(&tiles), [3, 2]);
      assert!(tiles[0].share.at(end) > 0.99);
   }

   #[test]
   fn a_switch_shows_the_other_accounts_dms_at_once() {
      let now = Instant::now();
      let tiles = merged(Vec::new(), vec![dm(1, 1)], true, now);
      let tiles = merged(tiles, vec![dm(2, 2)], true, now);
      assert_eq!(channels(&tiles), [2]);
      assert!(tiles[0].share.at(now) > 0.99);
   }

   fn read(json: &str, relations: &Relations) -> Option<Dm> {
      let person = |id| {
         Some(Person {
            username:      format!("user{id}"),
            global_name:   (id == 8).then(|| "Eight".to_owned()),
            discriminator: Some("0".to_owned()),
            avatar:        (id == 8).then(|| "abc".to_owned()),
         })
      };
      dm_of(serde_json::from_str(json).unwrap(), 1, 2, 30, "https://cdn", relations, person)
   }

   #[test]
   fn names_and_pictures_a_dm() {
      let none = Relations::default();
      let dm = read(r#"{"id":"5","type":1,"recipient_ids":["8"],"last_message_id":"20"}"#, &none);
      let dm = dm.unwrap();
      assert_eq!((dm.name.as_str(), dm.newest, dm.pictured), ("Eight", 30, 8));
      assert_eq!(dm.picture.as_deref(), Some("https://cdn/avatars/8/abc.png"));
      let plain = read(r#"{"id":"5","type":1,"recipient_ids":["4194304"]}"#, &none).unwrap();
      assert_eq!(plain.picture.as_deref(), Some("https://cdn/embed/avatars/1.png"));
      let group = read(r#"{"id":"5","type":3,"recipient_ids":["8","9"]}"#, &none).unwrap();
      assert_eq!((group.name.as_str(), group.picture), ("Eight, user9", None));
   }

   #[test]
   fn leaves_out_what_discord_does() {
      let mut relations = Relations::default();
      relations.nicknames.insert(8, "Nick".to_owned());
      let json = r#"{"id":"5","type":1,"recipient_ids":["8"]}"#;
      assert_eq!(read(json, &relations).unwrap().name, "Nick");
      relations.blocked.insert(8);
      assert_eq!(read(json, &relations), None);
      let request = r#"{"id":"5","type":1,"recipient_ids":["9"],"is_message_request":true}"#;
      assert_eq!(read(request, &relations), None);
   }
}
