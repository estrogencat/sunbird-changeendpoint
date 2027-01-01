use std::{
   cell::RefCell,
   collections::HashMap,
};

use sunbird::plugin::{
   gateway::{
      Filter,
      Payload,
      Subscription,
      subscribe,
   },
   host::{
      current_user,
      now,
      sleep,
   },
   json::Value,
   ui::{
      VoiceStatus,
      add_voice_status,
   },
};
use sunbird_sdk::Event;

/// Discord can send the voice server before or after the joining state.
/// A much later server change cannot confirm an old mute.
const JOIN_MS: u64 = 10_000;

struct Call {
   /// None while in no call.
   channel: Option<u64>,
   since:   u64,
   /// Guild or private channel still waiting for join confirmation.
   waiting: Option<u64>,
}

#[derive(Default)]
struct State {
   hooks:    Vec<Subscription>,
   status:   Option<VoiceStatus>,
   me:       Option<u64>,
   /// Each signed-in account's READY session. A voice state for another
   /// session is another device's call.
   sessions: HashMap<u64, String>,
   /// The last known call per logged-in account.
   calls:    HashMap<u64, Call>,
   /// Servers that arrived first, keyed by guild or private channel.
   servers:  HashMap<u64, u64>,
   /// Generation of the running tick loop, incremented when the shown call
   /// changes.
   tick:     u64,
}

thread_local! {
   static STATE: RefCell<State> = RefCell::default();
}

/// `MM:SS`, or `H:MM:SS` past an hour.
fn format(ms: u64) -> String {
   let seconds = ms / 1000;
   let minutes = seconds / 60;
   if minutes >= 60 {
      format!("{}:{:02}:{:02}", minutes / 60, minutes % 60, seconds % 60)
   } else {
      format!("{minutes:02}:{:02}", seconds % 60)
   }
}

fn active_user(state: &State) -> Option<u64> {
   current_user().or(state.me)
}

fn sync_display(state: &mut State) -> Option<(u64, u64)> {
   state.tick += 1;
   let started = active_user(state)
      .and_then(|me| state.calls.get(&me))
      .filter(|call| call.channel.is_some() && call.waiting.is_none())
      .map(|call| call.since);
   if let Some(since) = started {
      Some((state.tick, since))
   } else {
      if let Some(status) = &state.status {
         status.update(None);
      }
      None
   }
}

fn id(json: &Value, field: &str) -> Option<u64> {
   json.get(field)?.unsigned()
}

/// Updates one voice state entry and returns `(tick, since)` if the shown
/// timer should start or restart.
fn update_voice(state: &mut State, entry: &Value, guild: Option<u64>) -> Option<(u64, u64)> {
   let user = id(entry, "user_id")?;
   let front = active_user(state);
   if Some(user) != front && !state.sessions.contains_key(&user) {
      return None;
   }
   let channel = id(entry, "channel_id");
   let session = entry.get("session_id").and_then(|id| id.text());
   // You have one voice state, so a call another device took ends this one.
   let known = state.sessions.get(&user);
   let channel = if session.is_some()
      && known.is_some_and(|known| session.as_deref() != Some(known.as_str()))
   {
      None
   } else {
      channel
   };
   let before = state.calls.get(&user);
   if before.is_some_and(|call| call.channel == channel) {
      return None;
   }
   // The first state seen can be a mute in a call that already ran.
   let since = now();
   let waiting = guild.or(channel).filter(|place| {
      before.is_none()
         && channel.is_some()
         && state
            .servers
            .remove(place)
            .is_none_or(|at| since.abs_diff(at) >= JOIN_MS)
   });
   state.calls.insert(user, Call {
      channel,
      since,
      waiting,
   });
   if Some(user) != front {
      return None;
   }
   sync_display(state)
}

fn joined(state: &mut State, place: u64) -> Option<(u64, u64)> {
   let at = now();
   if let Some(call) = state
      .calls
      .values_mut()
      .find(|call| call.waiting == Some(place) && at.abs_diff(call.since) < JOIN_MS)
   {
      call.waiting = None;
      return sync_display(state);
   }
   state.servers.retain(|_, time| at.abs_diff(*time) < JOIN_MS);
   state.servers.insert(place, at);
   None
}

async fn run_timer(tick: u64, since: u64) {
   while STATE.with_borrow(|state| {
      let live = state.tick == tick;
      if live && let Some(status) = &state.status {
         status.update(Some(&format(now().saturating_sub(since))));
      }
      live
   }) {
      let wait = 1000 - now().saturating_sub(since) % 1000;
      sleep(u32::try_from(wait).unwrap_or(1000)).await;
   }
}

struct CallTimer;

#[sunbird_sdk::plugin(
   platform: "desktop",
   grants: [gateway],
   description: "Shows elapsed time under the voice channel name (Desktop)",
   version: "0.4.1",
   min_sunbird: "2026.12.24.1300",
   author: "pieter0101",
)]
impl Plugin for CallTimer {
   async fn init() -> Result<(), String> {
      let all = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      let status = add_voice_status()?;
      let mut hooks = vec![
         subscribe(0, Event::Ready.name(), all)?,
         subscribe(0, Event::VoiceStateUpdate.name(), all)?,
      ];
      for event in [Event::VoiceStateUpdateBatch, Event::VoiceServerUpdate] {
         if let Ok(hook) = subscribe(0, event.name(), all) {
            hooks.push(hook);
         }
      }

      STATE.with_borrow_mut(|state| {
         state.hooks = hooks;
         state.status = Some(status);
         state.me = current_user();
      });
      Ok(())
   }

   async fn account_switched(user: u64) {
      let next = STATE.with_borrow_mut(|state| {
         state.me = Some(user);
         sync_display(state)
      });
      if let Some((tick, since)) = next {
         run_timer(tick, since).await;
      }
   }

   async fn gateway_event(_tag: u32, payload: &Payload) {
      let json = payload.json();
      if payload.event() == Event::Ready.name() {
         let me = json
            .get("user")
            .and_then(|user| user.get("id"))
            .and_then(|id| id.unsigned());
         let session = json.get("session_id").and_then(|id| id.text());
         STATE.with_borrow_mut(|state| {
            if let Some(me) = me {
               if state.me.is_none() {
                  state.me = Some(me);
               }
               if let Some(session) = session {
                  state.sessions.insert(me, session);
               }
            }
         });
         return;
      }

      let next = STATE.with_borrow_mut(|state| {
         let guild = id(&json, "guild_id");
         if payload.event() == Event::VoiceServerUpdate.name() {
            joined(state, guild.or_else(|| id(&json, "channel_id"))?)
         } else if let Some(states) = json.get("voice_states") {
            let mut next = None;
            for entry in states.items() {
               if let Some(found) = update_voice(state, &entry, id(&entry, "guild_id").or(guild)) {
                  next = Some(found);
               }
            }
            next
         } else {
            update_voice(state, &json, guild)
         }
      });
      if let Some((tick, since)) = next {
         run_timer(tick, since).await;
      }
   }
}
