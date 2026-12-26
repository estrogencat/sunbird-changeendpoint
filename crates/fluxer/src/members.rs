//! Which servers and member lists the account follows.
//!
//! Fluxer sends one member list at a time, names it after its channel, and
//! sends nearly nothing of a big server until it is made active.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{Map, Value, json};

use crate::{
   convert::{guild, people, user},
   json::{id, id_at, items, text},
   state::State,
};

/// Servers with more members are quiet until they are made active. One that
/// grows past it only says so up to this many.
const BIG: u64 = 250;
/// How many people's statuses are asked for at once. Fluxer takes 1000, but
/// they have to fit into one frame.
const STATUSES: usize = 600;
/// Fluxer's limits for the parts of a list.
const RANGES: usize = 10;
const RANGE: u64 = 99;
const LAST_ROW: u64 = 100_000;
/// How many threads can have their people followed.
const THREAD_LISTS: usize = 10;
/// Fluxer closes over 16,384 bytes, so a frame is full before that.
const FULL: usize = 15_000;

type Ranges = Vec<[u64; 2]>;

/// What this connection asked for.
#[derive(Default, Debug)]
pub struct Members {
   guilds: HashMap<u64, Followed>,
   /// The servers this session was told of. The account's state may know more,
   /// from a frame that never reached Phoenix.
   told:   HashSet<u64>,
   /// The newest frame, and whether the one at hand came before.
   seq:    u64,
   again:  bool,
   /// The newest one that Phoenix got something for.
   passed: u64,
   /// The server whose list Fluxer sends.
   front:  Option<u64>,
   nonce:  u64,
}

#[derive(Default, Debug)]
struct Followed {
   opened:  bool,
   active:  bool,
   /// Whether Phoenix wants to hear of every thread.
   threads: bool,
   /// The lists Phoenix last asked for, by channel.
   named:  BTreeMap<u64, Ranges>,
   /// The one of them that Fluxer is asked for.
   shown:  Option<u64>,
   /// Whose statuses Phoenix asked for.
   wanted: Vec<u64>,
   /// Who the shown list holds, by where each part of it starts.
   rows:   BTreeMap<u64, Vec<u64>>,
   /// Whose statuses Fluxer was asked for.
   asked:  HashSet<u64>,
}

impl Followed {
   /// Makes a big server active, once.
   fn activate(&mut self, guild: u64, nonce: &mut u64, state: &State, ask: &mut Map<String, Value>) {
      let big = state.guilds.get(&guild).is_some_and(|guild| guild.members() >= BIG);
      if self.opened && !self.active && big {
         self.active = true;
         *nonce += 1;
         ask.insert("active".to_owned(), json!(true));
         ask.insert("sync".to_owned(), json!(true));
         ask.insert("sync_nonce".to_owned(), json!(*nonce));
         if self.threads {
            ask.insert("threads".to_owned(), json!(true));
         }
      }
   }

   /// The list to ask for out of `named`: the one that changed, or else the one
   /// that shows already.
   fn pick(&self, named: &BTreeMap<u64, Ranges>) -> Option<u64> {
      let mut changed = named.iter().filter(|(channel, ranges)| self.named.get(channel) != Some(ranges));
      match (changed.next(), changed.next()) {
         (Some((channel, _)), None) => Some(*channel),
         _ => self
            .shown
            .filter(|shown| named.contains_key(shown))
            .or_else(|| named.last_key_value().map(|(channel, _)| *channel)),
      }
   }

   /// Shows the list of `channel` and lets go of the one before.
   fn show(&mut self, channel: Option<u64>, ask: &mut Map<String, Value>) {
      let mut lists = Map::new();
      if let Some(old) = self.shown.filter(|old| Some(*old) != channel) {
         lists.insert(old.to_string(), json!([]));
         self.rows.clear();
      }
      self.shown = channel;
      if let Some((channel, ranges)) = channel.and_then(|channel| Some((channel, self.named.get(&channel)?))) {
         lists.insert(channel.to_string(), json!(ranges));
      }
      if !lists.is_empty() {
         ask.insert("member_list_channels".to_owned(), Value::Object(lists));
      }
   }

   /// Whose statuses matter: who the list shows, then who Phoenix named.
   fn statuses(&self, me: Option<u64>) -> Vec<u64> {
      let mut seen = HashSet::new();
      self
         .rows
         .values()
         .flatten()
         .chain(&self.wanted)
         .copied()
         .filter(|user| Some(*user) != me && seen.insert(*user))
         .take(STATUSES)
         .collect()
   }

   fn ask_statuses(&mut self, me: Option<u64>, ask: &mut Map<String, Value>) {
      let users = self.statuses(me);
      ask.insert("members".to_owned(), users.iter().map(|user| json!(user.to_string())).collect());
      self.asked = users.into_iter().collect();
   }
}

impl Members {
   /// Takes in the number of the next frame.
   pub fn heard(&mut self, seq: Option<u64>) {
      if let Some(seq) = seq {
         self.again = seq <= self.seq;
         self.seq = self.seq.max(seq);
      }
   }

   /// Notes that something goes to Phoenix for the frame at hand.
   pub fn pass(&mut self, seq: Option<u64>) {
      self.passed = self.passed.max(seq.unwrap_or(0));
   }

   /// Where to go on from when Phoenix last got `seq`. It never hears of some
   /// frames, which don't have to come again.
   #[must_use]
   pub fn after(&self, seq: u64) -> u64 {
      if seq >= self.passed { seq.max(self.seq) } else { seq }
   }

   /// Whether Phoenix may have missed the frame at hand, which Fluxer repeats
   /// after a lost connection.
   #[must_use]
   pub const fn again(&self) -> bool {
      self.again
   }

   /// Notes that Phoenix gets `guild` and says whether it had it.
   pub fn tell(&mut self, guild: u64) -> bool {
      !self.told.insert(guild) && !self.again
   }

   /// What to send Fluxer for Phoenix's `wanted`, `op` 14 or 37.
   pub fn wanted(&mut self, _op: u64, wanted: &Value, state: &State) -> Vec<Value> {
      let entries: Vec<(u64, &Value)> = wanted.get("subscriptions").and_then(Value::as_object).map_or_else(
         || id_at(wanted, "guild_id").map(|guild| (guild, wanted)).into_iter().collect(),
         |guilds| guilds.iter().filter_map(|(guild, entry)| Some((guild.parse().ok()?, entry))).collect(),
      );
      let me = id_at(&state.me, "id");
      let mut asks: Vec<(u64, Map<String, Value>)> = Vec::new();
      let mut lists: Vec<(u8, u64, u64)> = Vec::new();
      for (guild, entry) in &entries {
         let mut ask = Map::new();
         let followed = self.guilds.entry(*guild).or_default();
         if let Some(typing) = entry.get("typing").and_then(Value::as_bool) {
            ask.insert("typing".to_owned(), json!(typing));
            followed.opened |= typing;
         }
         if let Some(threads) = entry.get("threads").and_then(Value::as_bool) {
            ask.insert("threads".to_owned(), json!(threads));
            followed.threads = threads;
         }
         if entry.get("thread_member_lists").is_some_and(Value::is_array) {
            let threads = items(entry, "thread_member_lists").filter_map(id).take(THREAD_LISTS);
            ask.insert("thread_member_lists".to_owned(), threads.map(|thread| json!(thread.to_string())).collect());
         }
         let none = Value::Null;
         let channels = if entry.is_object() { entry.get("channels") } else { Some(&none) };
         if let Some(channels) = channels {
            let named = named(channels);
            let pick = followed.pick(&named);
            let changed = pick.is_some_and(|pick| followed.named.get(&pick) != named.get(&pick));
            followed.named = named;
            if let Some(pick) = pick {
               followed.opened = true;
               lists.push((if changed { 2 } else { 1 }, *guild, pick));
            } else if self.front == Some(*guild) {
               followed.show(None, &mut ask);
               self.front = None;
            } else {
               followed.shown = None;
            }
         } else if let Some(shown) = followed.shown.filter(|_| entries.len() == 1 && self.front != Some(*guild)) {
            // back in a server whose list another one took over
            lists.push((0, *guild, shown));
         }
         if entry.get("members").is_some_and(Value::is_array) {
            followed.wanted = items(entry, "members").filter_map(id).collect();
            followed.ask_statuses(me, &mut ask);
         }
         followed.activate(*guild, &mut self.nonce, state, &mut ask);
         asks.push((*guild, ask));
      }
      if let Some((_, guild, channel)) = lists.into_iter().max_by_key(|(rank, ..)| *rank)
         && let Some((_, ask)) = asks.iter_mut().find(|(asked, _)| *asked == guild)
      {
         self.take(guild, channel, ask);
      }
      pack(asks)
   }

   /// What to send Fluxer when Phoenix shows `channel`, which it doesn't always
   /// say itself for a server it had open before.
   pub fn opened(&mut self, channel: u64, state: &State) -> Vec<Value> {
      let Some(guild) = state.guild_of(channel) else {
         return Vec::new();
      };
      let mut ask = Map::new();
      let followed = self.guilds.entry(guild).or_default();
      followed.opened = true;
      followed.activate(guild, &mut self.nonce, state, &mut ask);
      let shown = followed.shown;
      let next = followed.named.contains_key(&channel).then_some(channel).or(shown);
      if let Some(next) = next
         && (self.front != Some(guild) || shown != Some(next))
      {
         self.take(guild, next, &mut ask);
      }
      pack(vec![(guild, ask)])
   }

   /// What to ask for once `guilds` are known, as only then their size is.
   pub fn arrived(&mut self, guilds: &[u64], state: &State) -> Vec<Value> {
      let mut asks = Vec::new();
      for guild in guilds {
         if let Some(followed) = self.guilds.get_mut(guild) {
            let mut ask = Map::new();
            followed.activate(*guild, &mut self.nonce, state, &mut ask);
            asks.push((*guild, ask));
         }
      }
      pack(asks)
   }

   /// `GUILD_MEMBER_LIST_UPDATE` for Phoenix, and what to ask Fluxer for next.
   pub fn listed(&mut self, update: &Value, state: &State) -> (Option<Value>, Vec<Value>) {
      let channel = id_at(update, "channel_id").or_else(|| id_at(update, "id"));
      let (Some(guild), Some(channel)) = (id_at(update, "guild_id"), channel) else {
         return (None, Vec::new());
      };
      let Some(held) = state.guilds.get(&guild) else {
         return (None, Vec::new());
      };
      let list = held.channels.get(&channel).map_or_else(|| "everyone".to_owned(), |known| guild::list_id(held, known));
      let mut out = json!({ "guild_id": guild.to_string(), "id": list });
      for count in ["member_count", "online_count"] {
         if let Some(count_of) = update.get(count).and_then(Value::as_u64).filter(|found| u32::try_from(*found).is_ok()) {
            out[count] = json!(count_of);
         }
      }
      out["groups"] = items(update, "groups").filter_map(group).collect();
      out["ops"] = items(update, "ops").filter_map(|op| list_op(op, state)).collect();
      let asks = self.follow(guild, channel, update, id_at(&state.me, "id"));
      (Some(out), asks)
   }

   /// Asks for the statuses of everyone new in the shown list.
   fn follow(&mut self, guild: u64, channel: u64, update: &Value, me: Option<u64>) -> Vec<Value> {
      let Some(followed) = self.guilds.get_mut(&guild).filter(|followed| followed.shown == Some(channel)) else {
         return Vec::new();
      };
      for op in items(update, "ops").filter(|op| text(op, "op") == Some("SYNC")) {
         let start = range(op).map_or(0, |[start, _]| start);
         followed.rows.insert(start, items(op, "items").filter_map(listed_user).collect());
      }
      if followed.statuses(me).iter().all(|user| followed.asked.contains(user)) {
         return Vec::new();
      }
      let mut ask = Map::new();
      followed.ask_statuses(me, &mut ask);
      pack(vec![(guild, ask)])
   }

   /// Moves the one list Fluxer sends to `channel` of `guild`.
   fn take(&mut self, guild: u64, channel: u64, ask: &mut Map<String, Value>) {
      if let Some(followed) = self.guilds.get_mut(&guild) {
         followed.show(Some(channel), ask);
         self.front = Some(guild);
      }
   }

   /// Forgets a server that the account left.
   pub fn forget(&mut self, guild: u64) {
      self.told.remove(&guild);
      self.guilds.remove(&guild);
      self.front = self.front.filter(|front| *front != guild);
   }

   /// Notes that a session starts with `guild` open, which Fluxer makes active
   /// by itself.
   pub fn starts_with(&mut self, guild: u64) {
      let followed = self.guilds.entry(guild).or_default();
      followed.opened = true;
      followed.active = true;
   }

   /// Forgets everything, for a new session.
   pub fn reset(&mut self) {
      *self = Self::default();
   }
}

/// The parts of a list as Fluxer takes them.
fn named(channels: &Value) -> BTreeMap<u64, Ranges> {
   let clean = |ranges: &Value| -> Ranges {
      ranges
         .as_array()
         .into_iter()
         .flatten()
         .filter_map(pair)
         .filter(|[start, end]| start <= end && *start <= LAST_ROW)
         .map(|[start, end]| [start, end.min(start + RANGE).min(LAST_ROW)])
         .take(RANGES)
         .collect()
   };
   channels
      .as_object()
      .into_iter()
      .flatten()
      .filter_map(|(channel, ranges)| Some((channel.parse().ok()?, clean(ranges))))
      .filter(|(_, ranges)| !ranges.is_empty())
      .collect()
}

fn pair(range: &Value) -> Option<[u64; 2]> {
   match range.as_array()?.as_slice() {
      [start, end] => Some([start.as_u64()?, end.as_u64()?]),
      _ => None,
   }
}

fn range(op: &Value) -> Option<[u64; 2]> {
   pair(op.get("range")?)
}

/// `asks`, by server, in as few frames as they fit into.
fn pack(asks: Vec<(u64, Map<String, Value>)>) -> Vec<Value> {
   let mut frames = Vec::new();
   let mut guilds = Map::new();
   let mut size = 0;
   let mut seal = |guilds: Map<String, Value>| {
      frames.push(json!({ "op": 14, "d": { "subscriptions": Value::Object(guilds) } }));
   };
   for (guild, ask) in asks.into_iter().filter(|(_, ask)| !ask.is_empty()) {
      let ask = Value::Object(ask);
      let long = ask.to_string().len() + 24;
      if size + long > FULL && !guilds.is_empty() {
         seal(std::mem::take(&mut guilds));
         size = 0;
      }
      size += long;
      guilds.insert(guild.to_string(), ask);
   }
   if !guilds.is_empty() {
      seal(guilds);
   }
   frames
}

fn group(group: &Value) -> Option<Value> {
   let name = text(group, "id").map(str::to_owned).or_else(|| id_at(group, "id").map(|id| id.to_string()))?;
   Some(json!({ "id": name, "count": group.get("count").and_then(Value::as_i64).unwrap_or(0) }))
}

fn list_op(op: &Value, state: &State) -> Option<Value> {
   let kind = text(op, "op")?;
   let mut out = json!({ "op": kind });
   // Phoenix loses the whole list over an empty range
   match range(op) {
      Some(range) => out["range"] = json!(range),
      None if kind == "SYNC" => out["range"] = json!([0, RANGE]),
      None => {},
   }
   if let Some(index) = op.get("index").and_then(Value::as_u64) {
      out["index"] = json!(index);
   }
   if op.get("items").is_some_and(Value::is_array) || kind == "SYNC" {
      out["items"] = items(op, "items").filter_map(|item| row(item, state)).collect();
   }
   if let Some(item) = op.get("item").and_then(|item| row(item, state)) {
      out["item"] = item;
   }
   Some(out)
}

fn listed_user(item: &Value) -> Option<u64> {
   id_at(item.get("member")?.get("user")?, "id")
}

/// One line of the list: a heading or a person.
fn row(item: &Value, state: &State) -> Option<Value> {
   if let Some(heading) = item.get("group").filter(|heading| heading.is_object()) {
      return Some(json!({ "group": group(heading)? }));
   }
   let who = listed_user(item)?;
   let member = item.get("member")?;
   let mut presence = member.get("presence").filter(|presence| presence.is_object()).cloned().unwrap_or_else(|| json!({}));
   // people who are offline come without their user
   if presence.get("user").and_then(|user| id_at(user, "id")).is_none() {
      presence["user"] = json!({ "id": who.to_string() });
   }
   let Value::Object(mut out) = guild::member(member, state) else {
      return None;
   };
   if out.get("user").and_then(|user| id_at(user, "id")).is_none() {
      out.insert("user".to_owned(), user::user(state.whole(member.get("user")?)));
   }
   out.insert("presence".to_owned(), people::presence(&presence, state));
   Some(json!({ "member": Value::Object(out) }))
}

#[cfg(test)]
mod tests {
   use serde_json::{Value, json};

   use super::Members;
   use crate::state::State;

   fn state() -> State {
      let mut state = State::default();
      let guild = |id: &str, count: u64, channels: [&str; 2]| {
         json!({
            "id": id, "member_count": count, "properties": { "id": id, "name": "x" },
            "roles": [{ "id": id, "permissions": "1024" }],
            "channels": channels.map(|channel| json!({ "id": channel, "type": 0, "permission_overwrites": [] })),
         })
      };
      state.apply("READY", &json!({
         "user": { "id": "1", "username": "me" },
         "guilds": [guild("10", 3, ["11", "12"]), guild("20", 900, ["21", "22"])],
      }));
      state
   }

   fn asked(frames: &[Value], guild: &str) -> Value {
      assert_eq!(frames.len(), 1, "{frames:?}");
      assert_eq!(frames[0]["op"], 14);
      frames[0]["d"]["subscriptions"][guild].clone()
   }

   fn list(guild: &str, channels: &Value) -> Value {
      json!({ "subscriptions": { guild: {
         "typing": true, "activities": true, "threads": true, "channels": channels,
      } } })
   }

   #[test]
   fn renames_and_drops() {
      let mut members = Members::default();
      let sent = members.wanted(37, &list("10", &json!({ "11": [[0, 99]] })), &state());
      assert_eq!(asked(&sent, "10"), json!({
         "typing": true, "threads": true, "member_list_channels": { "11": [[0, 99]] },
      }));
   }

   #[test]
   fn follows_threads() {
      let mut members = Members::default();
      let ids: Vec<Value> = (50..70).map(|id| json!(id)).collect();
      let sent = members.wanted(37, &json!({ "subscriptions": { "20": { "threads": true } } }), &state());
      assert_eq!(asked(&sent, "20"), json!({ "threads": true }));
      let sent = members.wanted(37, &json!({ "subscriptions": { "20": { "typing": true, "thread_member_lists": ids } } }), &state());
      let ask = asked(&sent, "20");
      assert_eq!((ask["thread_member_lists"].as_array().unwrap().len(), &ask["thread_member_lists"][0]), (10, &json!("50")));
      // a big server that becomes active is asked for them again
      assert_eq!((&ask["active"], &ask["threads"]), (&json!(true), &json!(true)));
   }

   #[test]
   fn understands_the_flat_form() {
      let mut members = Members::default();
      let sent = members.wanted(
         14,
         &json!({ "guild_id": "10", "typing": true, "members": ["7", 8, "x", "1"], "channels": { "11": [[0, 99]] } }),
         &state(),
      );
      assert_eq!(asked(&sent, "10")["members"], json!(["7", "8"]));
      assert_eq!(asked(&sent, "10")["member_list_channels"], json!({ "11": [[0, 99]] }));
   }

   #[test]
   fn makes_big_servers_active_once() {
      let (mut members, state) = (Members::default(), state());
      let sent = asked(&members.wanted(37, &list("20", &json!({ "21": [[0, 99]] })), &state), "20");
      assert_eq!((&sent["active"], &sent["sync"], &sent["sync_nonce"]), (&json!(true), &json!(true), &json!(1)));
      let again = asked(&members.wanted(37, &list("20", &json!({ "21": [[0, 99]] })), &state), "20");
      assert!(again.get("active").is_none());
      assert_eq!(again["member_list_channels"], json!({ "21": [[0, 99]] }));
   }

   #[test]
   fn makes_a_server_active_once_its_size_is_known() {
      let mut members = Members::default();
      let early = members.wanted(37, &list("20", &json!({ "21": [[0, 99]] })), &State::default());
      assert!(asked(&early, "20").get("active").is_none());
      assert_eq!(asked(&members.arrived(&[10, 20], &state()), "20")["active"], true);
      assert_eq!(members.arrived(&[10, 20], &state()).len(), 0);
   }

   #[test]
   fn the_first_server_is_active_already() {
      let mut members = Members::default();
      members.starts_with(20);
      let sent = asked(&members.wanted(37, &list("20", &json!({})), &state()), "20");
      assert_eq!(sent, json!({ "typing": true, "threads": true }));
   }

   #[test]
   fn names_the_list_it_leaves() {
      let (mut members, state) = (Members::default(), state());
      members.wanted(37, &list("10", &json!({ "11": [[0, 99]] })), &state);
      let sent = asked(&members.wanted(37, &list("10", &json!({ "12": [[0, 99]] })), &state), "10");
      assert_eq!(sent["member_list_channels"], json!({ "11": [], "12": [[0, 99]] }));
      // an older one that stays named isn't the one that shows
      let sent = asked(&members.wanted(37, &list("10", &json!({ "11": [[0, 99]], "12": [[0, 99]] })), &state), "10");
      assert_eq!(sent["member_list_channels"], json!({ "12": [], "11": [[0, 99]] }));
      let sent = asked(&members.wanted(37, &list("10", &json!({})), &state), "10");
      assert_eq!(sent["member_list_channels"], json!({ "11": [] }));
   }

   #[test]
   fn asks_for_one_list_at_a_time() {
      let (mut members, state) = (Members::default(), state());
      members.wanted(37, &list("10", &json!({ "11": [[0, 99]] })), &state);
      let both = json!({ "subscriptions": {
         "10": { "channels": { "11": [[0, 99]] } },
         "20": { "channels": { "21": [[0, 99]] } },
      } });
      let sent = members.wanted(37, &both, &state);
      assert!(asked(&sent, "10").is_null());
      assert_eq!(asked(&sent, "20")["member_list_channels"], json!({ "21": [[0, 99]] }));
   }

   #[test]
   fn takes_the_list_back() {
      let (mut members, state) = (Members::default(), state());
      members.wanted(37, &list("10", &json!({ "11": [[0, 99]], "12": [[0, 199]] })), &state);
      members.wanted(37, &list("20", &json!({ "21": [[0, 99]] })), &state);
      assert_eq!(members.opened(21, &state).len(), 0);
      let sent = asked(&members.opened(11, &state), "10");
      assert_eq!(sent["member_list_channels"]["11"], json!([[0, 99]]));
      assert_eq!(members.opened(11, &state).len(), 0);
      // the same through a request without lists
      let sent = asked(&members.wanted(37, &json!({ "subscriptions": { "20": { "typing": true } } }), &state), "20");
      assert_eq!(sent["member_list_channels"], json!({ "21": [[0, 99]] }));
      assert_eq!(members.opened(999, &state).len(), 0);
   }

   #[test]
   fn cleans_ranges() {
      let mut members = Members::default();
      let odd = json!({ "11": [[0, 500], [5, 1], ["0", "9"], [], [200, 299]], "12": false });
      let sent = asked(&members.wanted(37, &list("10", &odd), &state()), "10");
      assert_eq!(sent["member_list_channels"], json!({ "11": [[0, 99], [200, 299]] }));
      assert_eq!(members.wanted(37, &json!(null), &state()).len(), 0);
      assert!(members.wanted(37, &json!({ "subscriptions": { "x": {}, "10": false } }), &state()).len() < 2);
   }

   #[test]
   fn frames_stay_small() {
      let mut members = Members::default();
      let ids: Vec<String> = (0..2000_u64).map(|id| (1_577_601_380_099_555_328 + id).to_string()).collect();
      let all = json!({ "subscriptions": { "10": { "members": ids }, "20": { "members": ids }, "30": { "members": ids } } });
      let sent = members.wanted(37, &all, &state());
      assert_eq!(sent.len(), 3);
      assert!(sent.iter().all(|frame| frame.to_string().len() <= 16_384));
   }

   fn update() -> Value {
      json!({
         "guild_id": "10", "channel_id": "11", "id": "11", "member_count": 2, "online_count": 1,
         "groups": [{ "id": "online", "count": 1 }, { "id": "offline", "count": 1 }],
         "ops": [{ "op": "SYNC", "range": [0, 99], "items": [
            { "group": { "count": 1, "id": "online" } },
            { "member": {
               "user": { "id": "2", "username": "two" }, "roles": [], "joined_at": "2026-01-01T00:00:00.000Z",
               "presence": { "user": { "id": "2", "username": "two" }, "status": "online", "custom_status": null, "mobile": false, "afk": false },
            } },
            { "group": { "count": 1, "id": "offline" } },
            { "member": {
               "user": { "id": "3", "username": "three" }, "roles": [], "joined_at": "2026-01-01T00:00:00.000Z",
               "presence": { "afk": false, "mobile": false, "status": "offline" },
            } },
         ] }],
      })
   }

   #[test]
   fn turns_a_list_into_discords() {
      let (mut members, state) = (Members::default(), state());
      members.wanted(37, &list("10", &json!({ "11": [[0, 99]] })), &state);
      let (out, asks) = members.listed(&update(), &state);
      let out = out.unwrap();
      assert!(out["id"].is_string() && out["id"] != "11");
      assert!(out.get("channel_id").is_none());
      let rows = out["ops"][0]["items"].as_array().unwrap();
      assert_eq!(rows.len(), 4);
      assert_eq!(rows[3]["member"]["user"]["id"], "3");
      assert_eq!(rows[3]["member"]["presence"]["user"]["id"], "3");
      assert_eq!(asked(&asks, "10"), json!({ "members": ["2", "3"] }));
      assert_eq!(members.listed(&update(), &state).1.len(), 0);
   }

   #[test]
   fn an_empty_list_keeps_a_range() {
      let (mut members, state) = (Members::default(), state());
      let mut empty = update();
      empty["ops"] = json!([{ "op": "SYNC", "range": [], "items": null }]);
      let (out, asks) = members.listed(&empty, &state);
      assert_eq!(out.unwrap()["ops"], json!([{ "op": "SYNC", "range": [0, 99], "items": [] }]));
      assert_eq!(asks.len(), 0);
      assert!(members.listed(&json!({ "guild_id": "99", "id": "1" }), &state).0.is_none());
      assert!(members.listed(&json!({}), &state).0.is_none());
   }
}
