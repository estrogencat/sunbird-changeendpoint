//! What is known of each signed-in account, kept as Fluxer sent it.
//!
//! The gateway fills it, and requests and later payloads read from it.

use std::{
   collections::{BTreeMap, HashMap},
   sync::{
      Arc,
      Mutex,
      MutexGuard,
      PoisonError,
   },
};

use serde_json::{Map, Value, json};

use crate::{
   convert::thread::is_thread,
   favorites::Favorites,
   json::{id, id_at, items},
   kept,
   settings::KEPT,
   voice::Lines,
};

/// A server, with its lists taken out of the payload.
#[derive(Clone, Default, Debug)]
pub struct Guild {
   /// The payload without the lists below.
   pub fields:   Value,
   pub roles:    HashMap<u64, Value>,
   pub channels: HashMap<u64, Value>,
   /// The active threads and posts that Fluxer told of.
   pub threads:  HashMap<u64, Value>,
   /// The live stages, by their channel.
   pub stages:   HashMap<u64, Value>,
   pub emojis:   Vec<Value>,
   pub stickers: Vec<Value>,
   /// The account's own member.
   pub me:       Value,
}

impl Guild {
   /// A field, which Fluxer keeps at the top or in `properties`.
   #[must_use]
   pub fn field(&self, key: &str) -> Option<&Value> {
      self.fields.get("properties").and_then(|own| own.get(key)).or_else(|| self.fields.get(key))
   }

   #[must_use]
   pub fn members(&self) -> u64 {
      self.field("member_count").and_then(Value::as_u64).unwrap_or(0)
   }
}

#[derive(Default, Debug)]
pub struct State {
   /// The account's own user, with the fields only it sees.
   pub me:             Value,
   /// Everyone seen so far, as partial users.
   pub users:          HashMap<u64, Value>,
   pub guilds:         HashMap<u64, Guild>,
   /// The server each server channel and thread is in.
   pub channel_guilds: HashMap<u64, u64>,
   /// DMs and groups.
   pub dms:            HashMap<u64, Value>,
   /// By user: the relationship as Fluxer sent it.
   pub relationships:  HashMap<u64, Value>,
   /// By server, 0 for DMs.
   pub guild_settings: HashMap<u64, Value>,
   /// Fluxer's own settings, not Discord's.
   pub settings:       Value,
   /// Discord's other settings by their number, which stay on this device.
   pub others:         BTreeMap<u64, String>,
   /// The flags of Discord's own notification settings, which stay here too.
   pub notifications:  u64,
   /// How far the favourite GIFs in there are Fluxer's.
   pub favorites:      Favorites,
   pub notes:          Map<String, Value>,
   pub voices:         Lines,
}

impl State {
   #[must_use]
   pub fn user(&self, user: u64) -> Option<&Value> {
      self.users.get(&user).or_else(|| (id_at(&self.me, "id") == Some(user)).then_some(&self.me))
   }

   /// The full user behind `user`, which may only hold an id.
   #[must_use]
   pub fn whole<'a>(&'a self, user: &'a Value) -> &'a Value {
      if user.get("username").is_some() {
         return user;
      }
      id_at(user, "id").and_then(|known| self.user(known)).unwrap_or(user)
   }

   #[must_use]
   pub fn channel(&self, channel: u64) -> Option<&Value> {
      self.dms.get(&channel).or_else(|| {
         let guild = self.guilds.get(self.channel_guilds.get(&channel)?)?;
         guild.channels.get(&channel).or_else(|| guild.threads.get(&channel))
      })
   }

   #[must_use]
   pub fn guild_of(&self, channel: u64) -> Option<u64> {
      self.channel_guilds.get(&channel).copied()
   }

   /// Keeps `user` for payloads that only name its id.
   pub fn meet(&mut self, user: &Value) {
      if let Some(known) = id_at(user, "id")
         && user.get("username").is_some_and(Value::is_string)
      {
         let held = self.users.entry(known).or_insert(Value::Null);
         merge(held, user);
      }
   }

   /// Keeps what a dispatch says. `data` is Fluxer's own.
   pub fn apply(&mut self, event: &str, data: &Value) {
      match event {
         "READY" => self.ready(data),
         "CHANNEL_CREATE" | "CHANNEL_UPDATE" | "THREAD_CREATE" | "THREAD_UPDATE" => self.hold(data, None),
         "CHANNEL_UPDATE_BULK" => {
            let guild = id_at(data, "guild_id");
            for channel in items(data, "channels") {
               self.hold(channel, guild);
            }
         },
         "CHANNEL_DELETE" => {
            if let Some(channel) = id_at(data, "id") {
               self.dms.remove(&channel);
               if let Some(guild) = self.channel_guilds.remove(&channel)
                  && let Some(guild) = self.guilds.get_mut(&guild)
               {
                  guild.channels.remove(&channel);
                  // nobody says so of the threads in it
                  let gone: Vec<u64> = guild
                     .threads
                     .extract_if(|_, thread| id_at(thread, "parent_id") == Some(channel))
                     .map(|(thread, _)| thread)
                     .collect();
                  self.channel_guilds.retain(|thread, _| !gone.contains(thread));
               }
            }
         },
         "THREAD_DELETE" => {
            if let Some(thread) = id_at(data, "id") {
               self.forget_thread(thread);
            }
         },
         "THREAD_LIST_SYNC" => self.sync_threads(data),
         "THREAD_MEMBER_UPDATE" => {
            if let Some(Value::Object(held)) = id_at(data, "id").and_then(|thread| self.held(thread)) {
               held.insert("member".to_owned(), data.clone());
            }
         },
         "THREAD_MEMBERS_UPDATE" => self.thread_members(data),
         "THREAD_MEMBER_LIST_UPDATE" => {
            for user in items(data, "members").filter_map(|held| held.get("member")?.get("user")) {
               self.meet(user);
            }
         },
         "CHANNEL_PINS_UPDATE" => {
            if let Some(Value::Object(held)) = id_at(data, "channel_id").and_then(|channel| self.held(channel)) {
               held.insert("last_pin_timestamp".to_owned(), data.get("last_pin_timestamp").cloned().unwrap_or_default());
            }
         },
         "CHANNEL_RECIPIENT_ADD" | "CHANNEL_RECIPIENT_REMOVE" => self.recipient(event, data),
         "USER_UPDATE" => {
            merge(&mut self.me, data);
            self.meet(data);
         },
         "RELATIONSHIP_ADD" | "RELATIONSHIP_UPDATE" => {
            if let Some(user) = data.get("user") {
               self.meet(user);
            }
            if let Some(user) = id_at(data, "id") {
               merge(self.relationships.entry(user).or_insert(Value::Null), data);
            }
         },
         "RELATIONSHIP_REMOVE" => {
            if let Some(user) = id_at(data, "id") {
               self.relationships.remove(&user);
            }
         },
         "PRESENCE_UPDATE" => {
            if let Some(user) = data.get("user") {
               self.meet(user);
            }
         },
         "USER_SETTINGS_UPDATE" => merge(&mut self.settings, data),
         "USER_GUILD_SETTINGS_UPDATE" => {
            self.guild_settings.insert(id_at(data, "guild_id").unwrap_or(0), data.clone());
         },
         "USER_NOTE_UPDATE" => {
            if let Some(user) = data.get("id").and_then(Value::as_str) {
               match data.get("note").filter(|note| note.as_str().is_some_and(|note| !note.is_empty())) {
                  Some(note) => self.notes.insert(user.to_owned(), note.clone()),
                  None => self.notes.remove(user),
               };
            }
         },
         "MESSAGE_CREATE" => {
            if let Some(author) = data.get("author")
               && data.get("webhook_id").is_none_or(Value::is_null)
            {
               self.meet(author);
            }
            if let (Some(channel), Some(message)) = (id_at(data, "channel_id"), data.get("id")) {
               self.newest(channel, message);
            }
         },
         "FAVORITE_ITEM_CREATE" | "FAVORITE_ITEM_UPDATE" | "FAVORITE_ITEMS_UPDATE" | "FAVORITE_ITEM_DELETE"
         | "FAVORITES_STATE_UPDATE" => self.follow_gifs(event, data),
         _ => self.apply_to_guild(event, data),
      }
   }

   fn apply_to_guild(&mut self, event: &str, data: &Value) {
      match event {
         "GUILD_CREATE" | "GUILD_SYNC" => self.guild(data),
         "GUILD_UPDATE" => {
            if let Some(guild) = id_at(data, "id").and_then(|guild| self.guilds.get_mut(&guild)) {
               let own = guild.fields.get("properties").is_some_and(Value::is_object);
               let fields = if own { &mut guild.fields["properties"] } else { &mut guild.fields };
               merge(fields, data);
            }
         },
         "GUILD_DELETE" => {
            if let Some(guild) = id_at(data, "id")
               && data.get("unavailable").and_then(Value::as_bool) != Some(true)
            {
               self.guilds.remove(&guild);
               self.channel_guilds.retain(|_, held| *held != guild);
               self.voices.forget(guild);
            }
         },
         "GUILD_ROLE_CREATE" | "GUILD_ROLE_UPDATE" => {
            if let Some(role) = data.get("role") {
               self.role(data, role);
            }
         },
         "GUILD_ROLE_UPDATE_BULK" => {
            for role in items(data, "roles") {
               self.role(data, role);
            }
         },
         "GUILD_ROLE_DELETE" => {
            if let (Some(guild), Some(role)) = (self.guild_in(data), id_at(data, "role_id")) {
               guild.roles.remove(&role);
               if let Some(Value::Array(own)) = guild.me.get_mut("roles") {
                  own.retain(|held| id(held) != Some(role));
               }
            }
         },
         "GUILD_EMOJIS_UPDATE" => {
            if let Some(guild) = self.guild_in(data) {
               guild.emojis = items(data, "emojis").cloned().collect();
            }
         },
         "GUILD_STICKERS_UPDATE" => {
            if let Some(guild) = self.guild_in(data) {
               guild.stickers = items(data, "stickers").cloned().collect();
            }
         },
         "STAGE_INSTANCE_CREATE" | "STAGE_INSTANCE_UPDATE" => {
            if let (Some(guild), Some(channel)) = (self.guild_in(data), id_at(data, "channel_id")) {
               guild.stages.insert(channel, data.clone());
            }
         },
         "STAGE_INSTANCE_DELETE" => {
            if let (Some(guild), Some(channel)) = (self.guild_in(data), id_at(data, "channel_id")) {
               guild.stages.remove(&channel);
            }
         },
         "GUILD_MEMBER_REMOVE" => self.counted(data, -1),
         "GUILD_MEMBER_ADD" | "GUILD_MEMBER_UPDATE" => {
            if event == "GUILD_MEMBER_ADD" {
               self.counted(data, 1);
            }
            if let Some(user) = data.get("user") {
               self.meet(user);
               if id_at(user, "id") == id_at(&self.me, "id")
                  && let Some(guild) = self.guild_in(data)
               {
                  merge(&mut guild.me, data);
               }
            }
         },
         _ => {},
      }
   }

   fn ready(&mut self, data: &Value) {
      *self = Self {
         me: data.get("user").cloned().unwrap_or_default(),
         settings: data.get("user_settings").cloned().unwrap_or_default(),
         notes: data.get("notes").and_then(Value::as_object).cloned().unwrap_or_default(),
         // People met before a new session are still who they were.
         users: std::mem::take(&mut self.users),
         others: std::mem::take(&mut self.others),
         notifications: self.notifications,
         favorites: std::mem::take(&mut self.favorites),
         ..Self::default()
      };
      self.compare_gifs(data.get("favorites"));
      for user in items(data, "users") {
         self.meet(user);
      }
      for channel in items(data, "private_channels") {
         self.hold(channel, None);
      }
      for guild in items(data, "guilds") {
         self.guild(guild);
      }
      for relationship in items(data, "relationships") {
         self.apply("RELATIONSHIP_ADD", relationship);
      }
      for user in items(data, "presences").filter_map(|presence| presence.get("user")) {
         self.meet(user);
      }
      for settings in items(data, "user_guild_settings") {
         self.apply("USER_GUILD_SETTINGS_UPDATE", settings);
      }
   }

   fn guild(&mut self, data: &Value) {
      let Some(key) = id_at(data, "id") else {
         return;
      };
      if data.get("unavailable").and_then(Value::as_bool) == Some(true) {
         return;
      }
      let me = id_at(&self.me, "id");
      let own = items(data, "members")
         .find(|member| member.get("user").and_then(|user| id_at(user, "id")) == me)
         .cloned();
      for user in items(data, "members").filter_map(|member| member.get("user")) {
         self.meet(user);
      }
      if let Some(states) = data.get("voice_states") {
         self.voices.arrived(key, states);
      }
      let mut fields = data.clone();
      if let Value::Object(fields) = &mut fields {
         for list in
            ["roles", "channels", "emojis", "stickers", "members", "presences", "threads", "stage_instances", "voice_states"]
         {
            fields.remove(list);
         }
      }
      let by_id = |list: &str| -> HashMap<u64, Value> {
         items(data, list).filter_map(|item| Some((id_at(item, "id")?, item.clone()))).collect()
      };
      let channels = by_id("channels");
      let before = self.guilds.remove(&key).unwrap_or_default();
      // only the joined ones come along, so the others stay until told otherwise
      let mut threads = before.threads;
      threads.retain(|_, thread| id_at(thread, "parent_id").is_some_and(|parent| channels.contains_key(&parent)));
      threads.extend(by_id("threads"));
      let stages = items(data, "stage_instances")
         .filter_map(|stage| Some((id_at(stage, "channel_id")?, stage.clone())))
         .collect();
      self.channel_guilds.retain(|_, held| *held != key);
      self.channel_guilds.extend(channels.keys().chain(threads.keys()).map(|channel| (*channel, key)));
      self.guilds.insert(key, Guild {
         fields,
         roles: by_id("roles"),
         channels,
         threads,
         stages,
         emojis: items(data, "emojis").cloned().collect(),
         stickers: items(data, "stickers").cloned().collect(),
         me: own.unwrap_or(before.me),
      });
   }

   fn guild_in(&mut self, data: &Value) -> Option<&mut Guild> {
      self.guilds.get_mut(&id_at(data, "guild_id")?)
   }

   /// Someone came or left, which Fluxer doesn't count for us.
   fn counted(&mut self, data: &Value, change: i64) {
      if let Some(guild) = self.guild_in(data)
         && let Value::Object(fields) = &mut guild.fields
         && let Some(count) = fields.get_mut("member_count")
         && let Some(now) = count.as_u64().and_then(|count| count.checked_add_signed(change))
      {
         *count = now.into();
      }
   }

   fn role(&mut self, data: &Value, role: &Value) {
      if let (Some(guild), Some(key)) = (self.guild_in(data), id_at(role, "id")) {
         merge(guild.roles.entry(key).or_insert(Value::Null), role);
      }
   }

   /// Keeps a channel. Some lists name its server only once for all of them.
   fn hold(&mut self, channel: &Value, guild: Option<u64>) {
      let Some(key) = id_at(channel, "id") else {
         return;
      };
      for user in items(channel, "recipients") {
         self.meet(user);
      }
      match id_at(channel, "guild_id").or(guild).or_else(|| self.guild_of(key)) {
         Some(guild) => {
            if let Some(held) = self.guilds.get_mut(&guild) {
               let thread = id_at(channel, "type").is_some_and(is_thread) || held.threads.contains_key(&key);
               let list = if thread { &mut held.threads } else { &mut held.channels };
               merge(list.entry(key).or_insert(Value::Null), channel);
               self.channel_guilds.insert(key, guild);
            }
         },
         None => merge(self.dms.entry(key).or_insert(Value::Null), channel),
      }
   }

   fn forget_thread(&mut self, thread: u64) {
      if let Some(guild) = self.channel_guilds.remove(&thread)
         && let Some(guild) = self.guilds.get_mut(&guild)
      {
         guild.threads.remove(&thread);
      }
   }

   /// The active threads of a server, or of the channels it names, anew.
   fn sync_threads(&mut self, data: &Value) {
      let Some(guild) = self.guild_in(data) else {
         return;
      };
      let some = data.get("channel_ids").is_some_and(Value::is_array);
      let parents: Vec<u64> = items(data, "channel_ids").filter_map(id).collect();
      let gone: Vec<u64> = guild
         .threads
         .iter()
         .filter(|(_, thread)| !some || id_at(thread, "parent_id").is_some_and(|parent| parents.contains(&parent)))
         .map(|(thread, _)| *thread)
         .collect();
      for thread in gone {
         self.forget_thread(thread);
      }
      for thread in items(data, "threads") {
         self.hold(thread, id_at(data, "guild_id"));
      }
      for member in items(data, "members") {
         self.apply("THREAD_MEMBER_UPDATE", member);
      }
   }

   /// People came into a thread or left it.
   fn thread_members(&mut self, data: &Value) {
      for user in items(data, "added_members").filter_map(|held| held.get("member")?.get("user")) {
         self.meet(user);
      }
      let me = id_at(&self.me, "id");
      let left = items(data, "removed_member_ids").filter_map(id).any(|user| Some(user) == me);
      if let Some(Value::Object(held)) = id_at(data, "id").and_then(|thread| self.held(thread)) {
         if let Some(count) = data.get("member_count") {
            held.insert("member_count".to_owned(), count.clone());
         }
         if left {
            held.remove("member");
         }
      }
   }

   fn recipient(&mut self, event: &str, data: &Value) {
      let Some(user) = data.get("user") else {
         return;
      };
      self.meet(user);
      let who = id_at(user, "id");
      let whole = self.whole(user).clone();
      if let Some(Value::Array(recipients)) = id_at(data, "channel_id")
         .and_then(|channel| self.dms.get_mut(&channel))
         .and_then(|channel| channel.get_mut("recipients"))
      {
         recipients.retain(|held| id_at(held, "id") != who);
         if event == "CHANNEL_RECIPIENT_ADD" {
            recipients.push(whole);
         }
      }
   }

   fn held(&mut self, channel: u64) -> Option<&mut Value> {
      match self.channel_guilds.get(&channel) {
         Some(guild) => {
            let guild = self.guilds.get_mut(guild)?;
            guild.channels.get_mut(&channel).or_else(|| guild.threads.get_mut(&channel))
         },
         None => self.dms.get_mut(&channel),
      }
   }

   fn newest(&mut self, channel: u64, message: &Value) {
      if let Some(Value::Object(held)) = self.held(channel)
         && held.get("last_message_id").and_then(id) < id(message)
      {
         held.insert("last_message_id".to_owned(), message.clone());
      }
   }
}

/// Puts the fields of `from` over those of `into`.
pub fn merge(into: &mut Value, from: &Value) {
   match (into, from) {
      (Value::Object(into), Value::Object(from)) => {
         for (key, value) in from {
            into.insert(key.clone(), value.clone());
         }
      },
      (into, from) => *into = from.clone(),
   }
}

/// A signed-in account.
#[derive(Default)]
pub struct Account {
   pub user: u64,
   state:    Mutex<State>,
   editing:  Mutex<()>,
}

impl Account {
   #[must_use]
   pub fn new(user: u64) -> Self {
      Self {
         user,
         ..Self::default()
      }
   }

   /// Held from reading the state until the server took a change made from it,
   /// so that a second change starts from the first.
   pub fn editing(&self) -> MutexGuard<'_, ()> {
      self.editing.lock().unwrap_or_else(PoisonError::into_inner)
   }

   /// Its state. Never hold this while asking the server for something.
   pub fn state(&self) -> MutexGuard<'_, State> {
      self.state.lock().unwrap_or_else(PoisonError::into_inner)
   }
}

static ACCOUNTS: Mutex<Option<HashMap<u64, Arc<Account>>>> = Mutex::new(None);

/// The account of `user`, the same one for its connection and its requests.
#[must_use]
pub fn account(user: u64) -> Arc<Account> {
   ACCOUNTS
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .get_or_insert_default()
      .entry(user)
      .or_insert_with(|| {
         let account = Account::new(user);
         if let Some(proto) = kept::read(user, kept::MAIN) {
            account.state().settings = json!({ KEPT: proto });
         }
         let mut state = account.state();
         state.others = kept::others(user);
         state.notifications = kept::notifications(user);
         state.told_gifs();
         drop(state);
         Arc::new(account)
      })
      .clone()
}

#[cfg(test)]
mod tests {
   use serde_json::json;

   use super::State;

   fn state() -> State {
      let mut state = State::default();
      state.apply("READY", &json!({
         "user": { "id": "1", "username": "me", "email": "a@b.test" },
         "users": [{ "id": "2", "username": "two", "avatar": null }],
         "relationships": [{ "id": "2", "type": 1 }],
         "private_channels": [{ "id": "20", "type": 1, "recipients": [{ "id": "2", "username": "two" }] }],
         "guilds": [
            {
               "id": "10",
               "member_count": 3,
               "properties": { "id": "10", "name": "ten" },
               "roles": [{ "id": "10", "permissions": "8" }],
               "channels": [{ "id": "11", "type": 0, "last_message_id": "5" }],
               "members": [{ "user": { "id": "1" }, "roles": ["12"] }],
               "emojis": [],
               "stickers": [],
            },
            { "id": "30", "unavailable": true },
         ],
         "user_guild_settings": [{ "guild_id": null, "muted": false }, { "guild_id": "10", "muted": true }],
      }));
      state
   }

   #[test]
   fn keeps_what_ready_says() {
      let state = state();
      assert_eq!(state.guild_of(11), Some(10));
      assert_eq!(state.guilds[&10].field("name"), Some(&json!("ten")));
      assert_eq!((state.guilds[&10].members(), &state.guilds[&10].me["roles"][0]), (3, &json!("12")));
      assert_eq!(state.whole(&json!({ "id": "2" }))["username"], "two");
      assert_eq!(state.guild_settings[&10]["muted"], true);
      assert_eq!(state.guild_settings[&0]["muted"], false);
      assert!(state.channel(20).is_some() && !state.guilds.contains_key(&30));
   }

   #[test]
   fn follows_changes() {
      let mut state = state();
      state.apply("GUILD_ROLE_DELETE", &json!({ "guild_id": "10", "role_id": "12" }));
      assert_eq!(state.guilds[&10].me["roles"], json!([]));
      state.apply("CHANNEL_UPDATE_BULK", &json!({ "guild_id": "10", "channels": [{ "id": "11", "name": "new" }] }));
      assert_eq!(state.channel(11).unwrap()["name"], "new");
      assert_eq!(state.channel(11).unwrap()["type"], 0);
      state.apply("MESSAGE_CREATE", &json!({ "id": "9", "channel_id": "11", "author": { "id": "4", "username": "four" } }));
      assert_eq!(state.channel(11).unwrap()["last_message_id"], "9");
      assert_eq!(state.user(4).unwrap()["username"], "four");
      state.apply("GUILD_UPDATE", &json!({ "id": "10", "name": "eleven" }));
      assert_eq!(state.guilds[&10].field("name"), Some(&json!("eleven")));
      for (event, count) in [("GUILD_MEMBER_ADD", 4), ("GUILD_MEMBER_ADD", 5), ("GUILD_MEMBER_REMOVE", 4)] {
         state.apply(event, &json!({ "guild_id": "10", "user": { "id": "4" } }));
         assert_eq!(state.guilds[&10].members(), count);
      }
      state.apply("CHANNEL_DELETE", &json!({ "id": "11" }));
      assert!(state.channel(11).is_none());
      state.apply("GUILD_DELETE", &json!({ "id": "10", "unavailable": true }));
      assert!(state.guilds.contains_key(&10));
      state.apply("GUILD_DELETE", &json!({ "id": "10" }));
      assert!(state.guilds.is_empty());
      state.apply("CHANNEL_PINS_UPDATE", &json!({ "channel_id": "20", "last_pin_timestamp": "2026-01-01T00:00:00Z" }));
      assert_eq!(state.channel(20).unwrap()["last_pin_timestamp"], "2026-01-01T00:00:00Z");
      for (note, kept) in [("hi", 1), ("", 0)] {
         state.apply("USER_NOTE_UPDATE", &json!({ "id": "2", "note": note }));
         assert_eq!(state.notes.len(), kept);
      }
      state.apply("RELATIONSHIP_REMOVE", &json!({ "id": "2" }));
      assert!(state.relationships.is_empty());
   }
}
