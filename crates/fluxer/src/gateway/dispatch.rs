//! Fluxer's dispatches as Phoenix's.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value, json};

use super::changes;
use crate::{
   convert::{channel, guild, message, people, thread, user},
   json::{id, id_at, items, text},
   members::Members,
   ready,
   settings::{self, KEPT},
   state::{Guild, State},
   voice::{self, Own},
};

/// An event for Phoenix.
pub type Event = (&'static str, Value);

/// What comes of a dispatch.
#[derive(Default)]
pub struct Sent {
   pub events: Vec<Event>,
   /// Payloads for Fluxer.
   pub asks:   Vec<Value>,
}

impl Sent {
   fn of(event: &'static str, data: Value) -> Self {
      vec![(event, data)].into()
   }
}

impl From<Vec<Event>> for Sent {
   fn from(events: Vec<Event>) -> Self {
      Self {
         events,
         asks: Vec::new(),
      }
   }
}

/// The channel for personal notes, which Discord doesn't have. It has the id of
/// the account.
const NOTES: u64 = 999;

/// A message that Fluxer's own client makes up.
const MADE_UP: u64 = 99;

/// Whether Phoenix never hears of `channel`.
pub fn hidden(channel: u64, state: &State) -> bool {
   id_at(&state.me, "id") == Some(channel)
      || state
         .channel(channel)
         .and_then(|held| held.get("type"))
         .and_then(Value::as_u64)
         == Some(NOTES)
}

type Change = fn(&Value, &State) -> Option<Value>;

/// Dispatches that become one of Phoenix's: Fluxer's name, Phoenix's, and how
/// the data changes. All others are dropped.
const SINGLE: &[(&str, &str, Change)] = &[
   ("RESUMED", "RESUMED", |_, _| Some(json!({ "_trace": [] }))),
   ("SESSIONS_REPLACE", "SESSIONS_REPLACE", sessions),
   ("USER_UPDATE", "USER_UPDATE", |_, state| Some(user::me(&state.me))),
   ("USER_SETTINGS_UPDATE", "USER_SETTINGS_PROTO_UPDATE", |_, state| {
      Some(json!({ "settings": { "type": 1, "proto": settings::to_proto(&state.settings) }, "partial": false }))
   }),
   ("USER_GUILD_SETTINGS_UPDATE", "USER_GUILD_SETTINGS_UPDATE", |data, _| Some(people::guild_settings(data))),
   ("USER_NOTE_UPDATE", "USER_NOTE_UPDATE", |data, _| {
      ids(data, &["id"], &[]).with("note", json!(text(data, "note").unwrap_or_default()))
   }),
   ("RECENT_MENTION_DELETE", "RECENT_MENTION_DELETE", |data, _| ids(data, &["message_id"], &[]).done()),
   ("GUILD_UPDATE", "GUILD_UPDATE", |data, _| id_at(data, "id").map(|_| guild::flat(data))),
   ("GUILD_ROLE_CREATE", "GUILD_ROLE_CREATE", |data, _| role(data, data.get("role")?)),
   ("GUILD_ROLE_UPDATE", "GUILD_ROLE_UPDATE", |data, _| role(data, data.get("role")?)),
   ("GUILD_ROLE_DELETE", "GUILD_ROLE_DELETE", |data, _| ids(data, &["guild_id", "role_id"], &[]).done()),
   ("GUILD_EMOJIS_UPDATE", "GUILD_EMOJIS_UPDATE", |data, _| {
      ids(data, &["guild_id"], &[]).with("emojis", emojis(items(data, "emojis")))
   }),
   ("GUILD_STICKERS_UPDATE", "GUILD_STICKERS_UPDATE", |data, _| {
      ids(data, &["guild_id"], &[]).with("stickers", stickers(id_at(data, "guild_id")?, items(data, "stickers")))
   }),
   ("GUILD_BAN_ADD", "GUILD_BAN_ADD", |data, state| about_user(data, state, "guild_id")),
   ("GUILD_BAN_REMOVE", "GUILD_BAN_REMOVE", |data, state| about_user(data, state, "guild_id")),
   ("GUILD_MEMBER_ADD", "GUILD_MEMBER_ADD", member),
   ("GUILD_MEMBER_UPDATE", "GUILD_MEMBER_UPDATE", member),
   ("GUILD_MEMBER_REMOVE", "GUILD_MEMBER_REMOVE", |data, state| about_user(data, state, "guild_id")),
   ("GUILD_MEMBERS_CHUNK", "GUILD_MEMBERS_CHUNK", chunk),
   ("WEBHOOKS_UPDATE", "WEBHOOKS_UPDATE", |data, _| ids(data, &["guild_id", "channel_id"], &[]).done()),
   ("PRESENCE_UPDATE", "PRESENCE_UPDATE", |data, state| {
      data.get("user").and_then(|user| id_at(user, "id")).or_else(|| id_at(data, "user_id"))?;
      Some(people::presence(data, state))
   }),
   ("CHANNEL_CREATE", "CHANNEL_CREATE", |data, state| whole_channel(data, None, state)),
   ("CHANNEL_UPDATE", "CHANNEL_UPDATE", |data, state| whole_channel(data, None, state)),
   ("CHANNEL_RECIPIENT_ADD", "CHANNEL_RECIPIENT_ADD", |data, state| about_user(data, state, "channel_id")),
   ("CHANNEL_RECIPIENT_REMOVE", "CHANNEL_RECIPIENT_REMOVE", |data, state| about_user(data, state, "channel_id")),
   ("CHANNEL_PINS_UPDATE", "CHANNEL_PINS_UPDATE", |data, _| {
      ids(data, &["channel_id"], &["guild_id"]).with("last_pin_timestamp", json!(text(data, "last_pin_timestamp")))
   }),
   ("CHANNEL_PINS_ACK", "CHANNEL_PINS_ACK", |data, _| {
      let mut out = ids(data, &["channel_id"], &[]).done()?;
      out["timestamp"] = json!(text(data, "timestamp"));
      out["version"] = json!(0);
      Some(out)
   }),
   ("THREAD_CREATE", "THREAD_CREATE", thread::thread),
   ("THREAD_UPDATE", "THREAD_UPDATE", thread::thread),
   ("THREAD_DELETE", "THREAD_DELETE", |data, _| {
      ids(data, &["id", "guild_id", "parent_id"], &[]).with("type", json!(id_at(data, "type").unwrap_or(11)))
   }),
   ("THREAD_LIST_SYNC", "THREAD_LIST_SYNC", thread_sync),
   ("THREAD_MEMBER_UPDATE", "THREAD_MEMBER_UPDATE", |data, _| {
      let mut out = thread::member(data);
      out["guild_id"] = json!(id_at(data, "guild_id")?.to_string());
      id_at(data, "id").map(|_| out)
   }),
   ("THREAD_MEMBERS_UPDATE", "THREAD_MEMBERS_UPDATE", thread_members),
   ("THREAD_MEMBER_LIST_UPDATE", "THREAD_MEMBER_LIST_UPDATE", |data, state| {
      ids(data, &["guild_id", "thread_id"], &[]).with("members", people_in(data, "members", state))
   }),
   ("FORUM_UNREADS", "FORUM_UNREADS", forum_unreads),
   ("STAGE_INSTANCE_CREATE", "STAGE_INSTANCE_CREATE", |data, _| guild::stage(data)),
   ("STAGE_INSTANCE_UPDATE", "STAGE_INSTANCE_UPDATE", |data, _| guild::stage(data)),
   ("STAGE_INSTANCE_DELETE", "STAGE_INSTANCE_DELETE", |data, _| guild::stage(data)),
   ("PASSIVE_UPDATES", "PASSIVE_UPDATE_V2", |data, state| {
      let read = data.get("channels")?.as_object()?.iter().filter_map(|(channel, last)| {
         let channel: u64 = channel.parse().ok()?;
         (!hidden(channel, state)).then_some((channel, id(last)?))
      });
      passive(id_at(data, "guild_id")?, read.collect())
   }),
   ("MESSAGE_CREATE", "MESSAGE_CREATE", whole_message),
   ("MESSAGE_UPDATE", "MESSAGE_UPDATE", whole_message),
   ("MESSAGE_DELETE", "MESSAGE_DELETE", |data, _| ids(data, &["id", "channel_id"], &["guild_id"]).done()),
   ("MESSAGE_DELETE_BULK", "MESSAGE_DELETE_BULK", |data, _| {
      let gone = items(data, "ids").filter_map(id).map(|id| json!(id.to_string())).collect();
      ids(data, &["channel_id"], &["guild_id"]).with("ids", gone)
   }),
   ("MESSAGE_ACK", "MESSAGE_ACK", ack),
   ("MESSAGE_REACTION_ADD", "MESSAGE_REACTION_ADD", reaction),
   ("MESSAGE_REACTION_REMOVE", "MESSAGE_REACTION_REMOVE", reaction),
   ("MESSAGE_REACTION_REMOVE_ALL", "MESSAGE_REACTION_REMOVE_ALL", reaction),
   ("MESSAGE_REACTION_REMOVE_EMOJI", "MESSAGE_REACTION_REMOVE_EMOJI", reaction),
   ("MESSAGE_POLL_VOTE_ADD", "MESSAGE_POLL_VOTE_ADD", vote),
   ("MESSAGE_POLL_VOTE_REMOVE", "MESSAGE_POLL_VOTE_REMOVE", vote),
   ("TYPING_START", "TYPING_START", typing),
   ("CALL_CREATE", "CALL_CREATE", voice::call),
   ("CALL_UPDATE", "CALL_UPDATE", voice::call),
   ("CALL_DELETE", "CALL_DELETE", |data, _| ids(data, &["channel_id"], &[]).done()),
];

/// Dispatches about many things that Phoenix gets one by one: Fluxer's name,
/// where the things are, and the name of the dispatch about one of them.
const SPLIT: &[(&str, &str, &str)] = &[
   ("CHANNEL_UPDATE_BULK", "channels", "CHANNEL_UPDATE"),
   ("GUILD_ROLE_UPDATE_BULK", "roles", "GUILD_ROLE_UPDATE"),
   ("MESSAGE_REACTION_ADD_MANY", "reactions", "MESSAGE_REACTION_ADD"),
   ("MESSAGE_POLL_VOTE_ADD_MANY", "votes", "MESSAGE_POLL_VOTE_ADD"),
   ("MESSAGE_POLL_VOTE_REMOVE_MANY", "votes", "MESSAGE_POLL_VOTE_REMOVE"),
];

/// Takes Fluxer's `event` in and says what Phoenix gets for it.
pub fn dispatch(
   event: &str,
   data: &Value,
   state: &mut State,
   members: &mut Members,
   own: &mut Own,
   relay: &str,
) -> Sent {
   match event {
      "READY" => {
         *own = Own::of(text(data, "session_id").unwrap_or_default());
         return sign_in(data, state, members, relay);
      },
      "GUILD_CREATE" | "GUILD_SYNC" => return arrived(event, data, state, members, &own.session),
      "VOICE_STATE_UPDATE" => {
         let (events, asks) = own.changed(data, state);
         return Sent { events, asks };
      },
      "VOICE_SERVER_UPDATE" => {
         let (events, asks) = own.granted(data, state, relay);
         return Sent { events, asks };
      },
      "GUILD_DELETE" => return gone(data, state, members),
      "GUILD_MEMBER_LIST_UPDATE" => {
         let rows = items(data, "ops").flat_map(|op| items(op, "items")).filter_map(|item| item.get("member"));
         for member in rows {
            meet(member, state);
         }
         let (list, asks) = members.listed(data, state);
         let events = list.map(|list| ("GUILD_MEMBER_LIST_UPDATE", list)).into_iter().collect();
         return Sent { events, asks };
      },
      "RELATIONSHIP_ADD" | "RELATIONSHIP_UPDATE" => return related(event, data, state),
      // these don't say enough about what is gone
      "RELATIONSHIP_REMOVE" => {
         let before = id_at(data, "id").and_then(|user| state.relationships.get(&user)).cloned();
         state.apply(event, data);
         return unrelated(data, before.as_ref())
            .map_or_else(Sent::default, |removed| Sent::of("RELATIONSHIP_REMOVE", removed));
      },
      "CHANNEL_DELETE" => {
         let before = id_at(data, "id").and_then(|channel| state.channel(channel)).cloned();
         let foreign = id_at(data, "id").is_some_and(|channel| hidden(channel, state));
         state.apply(event, data);
         return whole_channel(data, before.as_ref(), state)
            .filter(|_| !foreign)
            .map_or_else(Sent::default, |channel| Sent::of("CHANNEL_DELETE", channel));
      },
      "GUILD_MEMBERS_CHUNK" => items(data, "members").for_each(|member| meet(member, state)),
      "TYPING_START" | "MESSAGE_REACTION_ADD" => {
         if let Some(member) = data.get("member") {
            meet(member, state);
         }
      },
      "PASSIVE_UPDATES" => newest(data, state),
      _ => {},
   }
   let limits = Limits::before(event, data, state);
   state.apply(event, data);
   if id_at(data, "channel_id").is_some_and(|channel| hidden(channel, state)) {
      return Sent::default();
   }
   if let Some((_, list, single)) = SPLIT.iter().find(|(name, ..)| *name == event) {
      let mut events: Vec<_> = items(data, list).filter_map(|item| one(single, &part(data, list, item), state)).collect();
      events.extend(limits.moved(state));
      return events.into();
   }
   let mut sent: Sent = one(event, data, state).into_iter().chain(limits.moved(state)).collect::<Vec<_>>().into();
   if event == "GUILD_MEMBER_ADD"
      && let Some(guild) = id_at(data, "guild_id")
   {
      sent.asks = members.arrived(&[guild], state);
   }
   sent
}

/// Which channels have an age limit, before a change to a category or server
/// that they may have it from.
struct Limits {
   guild:  Option<u64>,
   before: HashMap<u64, bool>,
   /// The channels that are told of anyway.
   named:  HashSet<u64>,
}

impl Limits {
   fn before(event: &str, data: &Value, state: &State) -> Self {
      const CATEGORY: u64 = 4;
      let category = |channel: &Value| {
         let known = id_at(channel, "id").and_then(|key| state.channel(key));
         [Some(channel), known].into_iter().flatten().any(|held| held.get("type").and_then(id) == Some(CATEGORY))
      };
      let (guild, named) = match event {
         "GUILD_UPDATE" => (id_at(data, "id"), HashSet::new()),
         "CHANNEL_UPDATE" if category(data) => (
            id_at(data, "guild_id").or_else(|| state.guild_of(id_at(data, "id")?)),
            id_at(data, "id").into_iter().collect(),
         ),
         "CHANNEL_UPDATE_BULK" if items(data, "channels").any(category) => (
            id_at(data, "guild_id"),
            items(data, "channels").filter_map(|channel| id_at(channel, "id")).collect(),
         ),
         _ => (None, HashSet::new()),
      };
      let before = guild.map_or_else(HashMap::new, |guild| {
         limited(guild, state).map(|(key, channel)| (key, is(&channel, "nsfw"))).collect()
      });
      Self { guild, before, named }
   }

   fn moved(&self, state: &State) -> Vec<Event> {
      let Some(guild) = self.guild else {
         return Vec::new();
      };
      let mut moved: Vec<_> = limited(guild, state)
         .filter(|(key, channel)| {
            !self.named.contains(key) && self.before.get(key).is_some_and(|before| *before != is(channel, "nsfw"))
         })
         .collect();
      moved.sort_unstable_by_key(|(key, _)| *key);
      moved.into_iter().map(|(_, channel)| ("CHANNEL_UPDATE", channel)).collect()
   }
}

fn limited(guild: u64, state: &State) -> impl Iterator<Item = (u64, Value)> {
   state
      .guilds
      .get(&guild)
      .into_iter()
      .flat_map(|held| &held.channels)
      .filter_map(|(key, held)| Some((*key, channel::channel(held, state)?)))
}

fn one(event: &str, data: &Value, state: &State) -> Option<Event> {
   let (_, name, change) = SINGLE.iter().find(|(name, ..)| *name == event)?;
   Some((*name, change(data, state)?))
}

/// One `item` of a dispatch about many, with what they share.
fn part(data: &Value, list: &str, item: &Value) -> Value {
   let mut out = Map::new();
   for key in ["guild_id", "channel_id", "message_id"] {
      if let Some(shared) = data.get(key) {
         out.insert(key.to_owned(), shared.clone());
      }
   }
   if list == "roles" {
      out.insert("role".to_owned(), item.clone());
   } else if let Value::Object(item) = item {
      out.extend(item.clone());
   }
   Value::Object(out)
}

fn meet(member: &Value, state: &mut State) {
   if let Some(user) = member.get("user") {
      state.meet(user);
   }
}

fn sign_in(data: &Value, state: &mut State, members: &mut Members, relay: &str) -> Sent {
   let kept = state.settings.get(KEPT).cloned();
   state.apply("READY", data);
   if let (Some(kept), Value::Object(settings)) = (kept, &mut state.settings) {
      settings.insert(KEPT.to_owned(), kept);
   }
   let (first, second) = ready::ready(data, state, relay);
   let guilds: Vec<u64> = state.guilds.keys().copied().collect();
   for guild in &guilds {
      members.tell(*guild);
   }
   Sent {
      events: vec![("READY", first), ("READY_SUPPLEMENTAL", second)],
      asks:   members.arrived(&guilds, state),
   }
}

fn is(value: &Value, key: &str) -> bool {
   value.get(key).and_then(Value::as_bool) == Some(true)
}

/// A server that can be reached. Phoenix only hears what is new about one it
/// already shows, as a whole one could close what is open in it.
fn arrived(event: &str, data: &Value, state: &mut State, members: &mut Members, session: &str) -> Sent {
   let Some(key) = id_at(data, "id") else {
      return Sent::default();
   };
   if is(data, "unavailable") {
      return gone(data, state, members);
   }
   let told = members.tell(key);
   let before = state.guilds.get(&key).filter(|held| told && !is(&held.fields, "unavailable")).cloned();
   let voices = voice::states(key, state, session);
   state.apply(event, data);
   let events = before.map_or_else(
      || {
         let mut whole = guild::full(data, state);
         ready::without_people(&mut whole, &["presences"]);
         whole["voice_states"] = Value::Array(voice::states(key, state, session));
         vec![("GUILD_CREATE", whole)]
      },
      |before| {
         let mut events = changes::since(key, &before, state);
         events.extend(voice::since_then(key, &voices, state, session));
         events
      },
   );
   Sent {
      events,
      asks: members.arrived(&[key], state),
   }
}

/// A server that was left, or that can't be reached for now.
fn gone(data: &Value, state: &mut State, members: &mut Members) -> Sent {
   let Some(key) = id_at(data, "id") else {
      return Sent::default();
   };
   if !is(data, "unavailable") {
      state.apply("GUILD_DELETE", data);
      members.forget(key);
      return Sent::of("GUILD_DELETE", json!({ "id": key.to_string() }));
   }
   // Fluxer also says this of a server that was just deleted, which would bring it back
   let Some(Value::Object(fields)) = state.guilds.get_mut(&key).map(|held| &mut held.fields) else {
      return Sent::default();
   };
   if fields.insert("unavailable".to_owned(), json!(true)) == Some(json!(true)) && !members.again() {
      return Sent::default();
   }
   Sent::of("GUILD_DELETE", json!({ "id": key.to_string(), "unavailable": true }))
}

/// Keeps the newest messages that quiet servers name now and then.
fn newest(data: &Value, state: &mut State) {
   let Some(guild) = id_at(data, "guild_id").and_then(|guild| state.guilds.get_mut(&guild)) else {
      return;
   };
   for (channel, last) in data.get("channels").and_then(Value::as_object).into_iter().flatten() {
      if let Some(Value::Object(held)) = channel.parse().ok().and_then(|channel| guild.channels.get_mut(&channel))
         && id(last).is_some()
      {
         held.insert("last_message_id".to_owned(), last.clone());
      }
   }
}

/// Ids out of a payload, as strings, or nothing when one is missing.
struct Ids(Option<Value>);

impl Ids {
   fn done(self) -> Option<Value> {
      self.0
   }

   fn with(self, key: &str, value: Value) -> Option<Value> {
      let mut out = self.0?;
      out[key] = value;
      Some(out)
   }
}

fn ids(data: &Value, needed: &[&str], maybe: &[&str]) -> Ids {
   let mut out = Map::new();
   for key in needed.iter().chain(maybe) {
      if let Some(found) = id_at(data, key) {
         out.insert((*key).to_owned(), json!(found.to_string()));
      }
   }
   Ids(needed.iter().all(|key| out.contains_key(*key)).then_some(Value::Object(out)))
}

pub fn role(data: &Value, role: &Value) -> Option<Value> {
   id_at(role, "id")?;
   ids(data, &["guild_id"], &[]).with("role", guild::role(role))
}

pub fn emojis<'a>(list: impl Iterator<Item = &'a Value>) -> Value {
   list.filter(|emoji| id_at(emoji, "id").is_some()).map(guild::emoji).collect()
}

pub fn stickers<'a>(guild: u64, list: impl Iterator<Item = &'a Value>) -> Value {
   list.filter(|sticker| id_at(sticker, "id").is_some()).map(|sticker| guild::sticker(sticker, guild)).collect()
}

pub fn passive(guild: u64, newest: Vec<(u64, u64)>) -> Option<Value> {
   let channels: Vec<Value> = newest
      .into_iter()
      .map(|(channel, last)| json!({ "id": channel.to_string(), "last_message_id": last.to_string() }))
      .collect();
   (!channels.is_empty()).then(|| {
      json!({
         "guild_id": guild.to_string(),
         "updated_channels": channels,
         "updated_members": [],
         "updated_voice_states": [],
         "removed_voice_states": [],
      })
   })
}

/// A server's own settings, without its lists.
pub fn properties(guild: &Guild) -> &Value {
   guild.fields.get("properties").filter(|own| own.is_object()).unwrap_or(&guild.fields)
}

fn sessions(data: &Value, _: &State) -> Option<Value> {
   let list = data.as_array()?;
   Some(list.iter().filter(|session| text(session, "session_id").is_some()).map(people::session).collect())
}

/// Someone is a friend, asked to be one, or is blocked. Discord adds them again
/// when that changes, which Fluxer calls an update.
fn related(event: &str, data: &Value, state: &mut State) -> Sent {
   const FRIEND: u64 = 1;
   const ASKED: u64 = 3;
   const WAITS: u64 = 4;

   let kind = |state: &State| {
      let held = state.relationships.get(&id_at(data, "id")?)?;
      held.get("type").and_then(id)
   };
   let before = kind(state);
   state.apply(event, data);
   let now = kind(state);
   let Some(held) = id_at(data, "id").and_then(|user| state.relationships.get(&user)) else {
      return Sent::default();
   };
   let mut out = people::relationship(held, state);
   if event == "RELATIONSHIP_UPDATE" && before == now {
      out["should_notify"] = json!(false);
      return Sent::of("RELATIONSHIP_UPDATE", out);
   }
   let news = before != now && (now == Some(ASKED) || (before == Some(WAITS) && now == Some(FRIEND)));
   out["should_notify"] = json!(news);
   Sent::of("RELATIONSHIP_ADD", out)
}

/// Phoenix wants to know what the person was: a friend, a request, or blocked.
fn unrelated(data: &Value, before: Option<&Value>) -> Option<Value> {
   let mut out = ids(data, &["id"], &[]).with("user_ignored", json!(false))?;
   if let Some(before) = before {
      if let Some(kind) = before.get("type").and_then(Value::as_u64).and_then(|kind| u8::try_from(kind).ok()) {
         out["type"] = json!(kind);
      }
      out["nickname"] = json!(text(before, "nickname"));
   }
   Some(out)
}

/// `{user}` beside the id at `place`, with the whole user where only its id
/// came.
fn about_user(data: &Value, state: &State, place: &str) -> Option<Value> {
   let named = data.get("user")?;
   let who = id_at(named, "id")?;
   let mut whole = user::user(state.whole(named));
   if text(&whole, "username").is_none() {
      whole = json!({ "id": who.to_string(), "username": "Unknown user", "discriminator": "0" });
   }
   ids(data, &[place], &[]).with("user", whole)
}

pub fn member(data: &Value, state: &State) -> Option<Value> {
   id_at(data.get("user")?, "id")?;
   let guild = id_at(data, "guild_id")?;
   let mut out = guild::member(data, state);
   out.as_object_mut()?.insert("guild_id".to_owned(), json!(guild.to_string()));
   Some(out)
}

fn chunk(data: &Value, state: &State) -> Option<Value> {
   let mut out = ids(data, &["guild_id"], &[]).with("not_found", json!([]))?;
   out["members"] = items(data, "members")
      .filter(|member| member.get("user").is_some_and(|user| id_at(user, "id").is_some()))
      .map(|member| guild::member(member, state))
      .collect();
   out["presences"] = items(data, "presences").map(|presence| people::presence(presence, state)).collect();
   for (key, missing) in [("chunk_index", 0), ("chunk_count", 1)] {
      out[key] = json!(data.get(key).and_then(Value::as_u64).unwrap_or(missing));
   }
   if let Some(nonce) = text(data, "nonce") {
      out["nonce"] = json!(nonce);
   }
   Some(out)
}

/// A channel with what its dispatch leaves out, or nothing for one of a kind
/// Phoenix doesn't have. `before` is what was known of a deleted one.
fn whole_channel(data: &Value, before: Option<&Value>, state: &State) -> Option<Value> {
   let key = id_at(data, "id")?;
   if hidden(key, state) || data.get("type").and_then(Value::as_u64) == Some(NOTES) {
      return None;
   }
   let mut whole = data.clone();
   let held = before.or_else(|| state.channel(key));
   for part in ["type", "recipients"] {
      if whole.get(part).is_none_or(Value::is_null)
         && let Some(known) = held.and_then(|held| held.get(part))
      {
         whole[part] = known.clone();
      }
   }
   if id_at(&whole, "guild_id").is_none()
      && let Some(guild) = state.guild_of(key).or_else(|| id_at(held?, "guild_id"))
   {
      whole["guild_id"] = json!(guild.to_string());
   }
   channel::channel(&whole, state)
}

fn thread_sync(data: &Value, state: &State) -> Option<Value> {
   let mut out = thread::listed(data, state);
   out["guild_id"] = json!(id_at(data, "guild_id")?.to_string());
   if data.get("channel_ids").is_some_and(Value::is_array) {
      out["channel_ids"] = items(data, "channel_ids").filter_map(id).map(|id| json!(id.to_string())).collect();
   }
   out["most_recent_messages"] = json!([]);
   Some(out)
}

fn people_in(data: &Value, list: &str, state: &State) -> Value {
   items(data, list).filter(|held| id_at(held, "user_id").is_some()).map(|held| thread::person(held, state)).collect()
}

fn thread_members(data: &Value, state: &State) -> Option<Value> {
   let mut out = ids(data, &["id", "guild_id"], &[]).done()?;
   let count = data.get("member_count").and_then(Value::as_u64).unwrap_or(0);
   out["member_count"] = json!(u32::try_from(count).unwrap_or(u32::MAX));
   out["added_members"] = people_in(data, "added_members", state);
   out["removed_member_ids"] =
      items(data, "removed_member_ids").filter_map(id).map(|id| json!(id.to_string())).collect();
   Some(out)
}

/// How many messages are new in the posts Phoenix asked about.
fn forum_unreads(data: &Value, _: &State) -> Option<Value> {
   let posts = items(data, "threads").filter_map(|post| {
      let mut out = json!({ "thread_id": id_at(post, "thread_id")?.to_string() });
      match post.get("count").and_then(Value::as_u64) {
         Some(count) => out["count"] = json!(count),
         None => out["missing"] = json!(true),
      }
      Some(out)
   });
   ids(data, &["guild_id", "channel_id"], &[]).with("threads", posts.collect())
}

fn whole_message(data: &Value, state: &State) -> Option<Value> {
   id_at(data, "id").and_then(|_| id_at(data, "channel_id"))?;
   if data.get("type").and_then(Value::as_u64) == Some(MADE_UP) {
      return None;
   }
   Some(message::message(data, state))
}

fn ack(data: &Value, _: &State) -> Option<Value> {
   let mut out = ids(data, &["channel_id"], &["message_id"]).done()?;
   let count = data.get("mention_count").and_then(Value::as_u64).unwrap_or(0);
   out["mention_count"] = json!(u32::try_from(count).unwrap_or(u32::MAX));
   out["manual"] = json!(is(data, "manual"));
   out["version"] = json!(id_at(data, "version").unwrap_or(0));
   out["flags"] = json!(data.get("flags").and_then(Value::as_u64).unwrap_or(0));
   out["last_viewed"] = Value::Null;
   Some(out)
}

fn reaction(data: &Value, state: &State) -> Option<Value> {
   id_at(data, "channel_id").and_then(|_| id_at(data, "message_id"))?;
   Some(message::reaction(data, state))
}

/// A vote, unless the poll keeps secret who voted.
fn vote(data: &Value, _: &State) -> Option<Value> {
   let answer = id_at(data, "answer_id")?;
   ids(data, &["user_id", "channel_id", "message_id"], &["guild_id"]).with("answer_id", json!(answer))
}

fn typing(data: &Value, state: &State) -> Option<Value> {
   let mut out = ids(data, &["channel_id", "user_id"], &["guild_id"]).done()?;
   if let Some(since) = data.get("timestamp").and_then(Value::as_u64) {
      out["timestamp"] = json!(since);
   }
   if let Some(member) = data.get("member").filter(|member| member.is_object()) {
      out["member"] = guild::member(member, state);
   }
   Some(out)
}

/// Fluxer's names for everything that becomes one event.
#[cfg(test)]
pub fn names() -> impl Iterator<Item = &'static str> {
   SINGLE.iter().map(|(name, ..)| *name)
}
