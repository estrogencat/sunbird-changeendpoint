//! What is new in a server that Fluxer sent again.
//!
//! Big servers are quiet about some changes until they are open. Fluxer then
//! sends them whole, and Phoenix gets the differences.

use std::collections::{BTreeSet, HashMap};

use serde_json::{Value, json};

use super::dispatch::{self, Event};
use crate::{
   convert::{channel, guild, thread},
   json::id_at,
   state::{Guild, State},
};

/// Moves with every message, so it says nothing about the channel itself.
const MOVING: [&str; 2] = ["last_message_id", "last_pin_timestamp"];

/// The names for something new, changed and gone.
type Names = [&'static str; 3];

const ROLES: Names = ["GUILD_ROLE_CREATE", "GUILD_ROLE_UPDATE", "GUILD_ROLE_DELETE"];
const CHANNELS: Names = ["CHANNEL_CREATE", "CHANNEL_UPDATE", "CHANNEL_DELETE"];
const THREADS: Names = ["THREAD_CREATE", "THREAD_UPDATE", "THREAD_DELETE"];
const STAGES: Names = ["STAGE_INSTANCE_CREATE", "STAGE_INSTANCE_UPDATE", "STAGE_INSTANCE_DELETE"];

/// The events that turn `before` into what `state` holds of server `key` now.
pub fn since(key: u64, before: &Guild, state: &State) -> Vec<Event> {
   let Some(now) = state.guilds.get(&key) else {
      return Vec::new();
   };
   let place = key.to_string();
   let mut events = Vec::new();

   let own = guild::flat(dispatch::properties(now));
   if own != guild::flat(dispatch::properties(before)) {
      events.push(("GUILD_UPDATE", own));
   }
   // channels name roles, so these come first
   events.extend(differences(&before.roles, &now.roles, ROLES, |role| Some(guild::role(role)), |role, gone| {
      if gone {
         json!({ "guild_id": place, "role_id": id_at(&role, "id").map(|id| id.to_string()) })
      } else {
         json!({ "guild_id": place, "role": role })
      }
   }));
   let shown = |held: &Value| channel::channel(&steady(held, &place), state);
   events.extend(differences(&before.channels, &now.channels, CHANNELS, shown, |channel, _| {
      // the newest message, which was left out to compare
      let last = id_at(&channel, "id").and_then(|key| now.channels.get(&key)).and_then(|held| id_at(held, MOVING[0]));
      let mut channel = channel;
      if let Some(last) = last {
         channel[MOVING[0]] = json!(last.to_string());
      }
      channel
   }));

   // a thread leaves with its channel, which was just said
   let known = |guild: &Guild| -> HashMap<u64, Value> {
      let stays = |held: &Value| id_at(held, "parent_id").is_some_and(|parent| now.channels.contains_key(&parent));
      guild.threads.iter().filter(|(_, held)| stays(held)).map(|(key, held)| (*key, steady(held, &place))).collect()
   };
   events.extend(differences(&known(before), &known(now), THREADS, |held| thread::thread(held, state), |held, _| held));
   events.extend(differences(&before.stages, &now.stages, STAGES, guild::stage, |stage, _| stage));

   let emojis = dispatch::emojis(now.emojis.iter());
   if emojis != dispatch::emojis(before.emojis.iter()) {
      events.push(("GUILD_EMOJIS_UPDATE", json!({ "guild_id": place, "emojis": emojis })));
   }
   let stickers = dispatch::stickers(key, now.stickers.iter());
   if stickers != dispatch::stickers(key, before.stickers.iter()) {
      events.push(("GUILD_STICKERS_UPDATE", json!({ "guild_id": place, "stickers": stickers })));
   }

   let me = |guild: &Guild| {
      let mut member = guild.me.clone();
      member.as_object_mut()?.insert("guild_id".to_owned(), json!(place));
      dispatch::member(&member, state)
   };
   let mine = me(now);
   if mine != me(before)
      && let Some(mine) = mine
   {
      events.push(("GUILD_MEMBER_UPDATE", mine));
   }

   if let Some(newest) = dispatch::passive(key, newer(before, now, state)) {
      events.push(("PASSIVE_UPDATE_V2", newest));
   }
   events
}

/// A channel without what moves, and with its server.
fn steady(channel: &Value, guild: &str) -> Value {
   let mut channel = channel.clone();
   if let Value::Object(channel) = &mut channel {
      for moving in MOVING {
         channel.remove(moving);
      }
      channel.insert("guild_id".to_owned(), json!(guild));
   }
   channel
}

/// Compares two lists as Phoenix sees them, by id.
fn differences(
   before: &HashMap<u64, Value>,
   now: &HashMap<u64, Value>,
   [new, changed, gone]: Names,
   convert: impl Fn(&Value) -> Option<Value>,
   wrap: impl Fn(Value, bool) -> Value,
) -> Vec<Event> {
   let keys: BTreeSet<&u64> = before.keys().chain(now.keys()).collect();
   let mut events = Vec::new();
   for key in keys {
      let seen = |list: &HashMap<u64, Value>| list.get(key).and_then(&convert);
      match (seen(before), seen(now)) {
         (None, Some(item)) => events.push((new, wrap(item, false))),
         (Some(old), Some(item)) if old != item => events.push((changed, wrap(item, false))),
         (Some(old), None) => events.push((gone, wrap(old, true))),
         _ => {},
      }
   }
   events
}

/// The channels that both have and that got messages since.
fn newer(before: &Guild, now: &Guild, state: &State) -> Vec<(u64, u64)> {
   let mut newer: Vec<(u64, u64)> = now
      .channels
      .iter()
      .filter_map(|(key, held)| {
         let last = id_at(held, MOVING[0])?;
         let old = id_at(before.channels.get(key)?, MOVING[0]);
         (old < Some(last) && !dispatch::hidden(*key, state)).then_some((*key, last))
      })
      .collect();
   newer.sort_unstable();
   newer
}
