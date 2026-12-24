//! Keeps the member list current.
//!
//! Spacebar sends the list once for each request and nothing when someone in it
//! comes online, leaves or joins. So it is asked for again after such a change.

use std::{
   collections::HashMap,
   sync::{
      Arc,
      Mutex,
      MutexGuard,
      PoisonError,
   },
   thread,
   time::{
      Duration,
      Instant,
   },
};

use serde::Deserialize;
use serde_json::{
   Value,
   json,
};

use crate::sanitise;

/// How long changes gather before the list is asked for again.
const GATHER: Duration = Duration::from_secs(3);
/// The least time between two requests, as busy servers change all the time.
const APART: Duration = Duration::from_secs(10);

/// The server whose list is open, and the part of it that shows.
#[derive(Clone, PartialEq)]
struct Open {
   guild:    String,
   channels: Value,
}

#[derive(Default)]
struct State {
   open:   Option<Open>,
   /// Who was last known to be online.
   online: HashMap<String, bool>,
   due:    bool,
   asked:  Option<Instant>,
}

/// One connection's member list.
pub struct Members {
   say:   Box<dyn Fn(Vec<u8>) + Send + Sync>,
   state: Mutex<State>,
}

#[derive(Deserialize)]
struct Dispatch<T> {
   d: T,
}

#[derive(Deserialize)]
struct User {
   id: String,
}

#[derive(Deserialize)]
struct Presence {
   user:   User,
   #[serde(default)]
   status: Option<String>,
}

impl Presence {
   fn online(&self) -> bool {
      self.status.as_deref().is_some_and(|status| !matches!(status, "offline" | "invisible"))
   }
}

#[derive(Deserialize)]
struct List {
   guild_id: String,
   #[serde(default)]
   ops:      Vec<Op>,
}

#[derive(Deserialize)]
struct Op {
   #[serde(default)]
   items: Vec<Item>,
}

#[derive(Deserialize)]
struct Item {
   member: Option<Member>,
}

#[derive(Deserialize)]
struct Member {
   user:     User,
   presence: Option<Status>,
}

#[derive(Deserialize)]
struct Status {
   status: Option<String>,
}

#[derive(Deserialize)]
struct Change {
   guild_id: Option<String>,
}

fn parse<T: for<'a> Deserialize<'a>>(frame: &[u8]) -> Option<T> {
   serde_json::from_slice::<Dispatch<T>>(frame).ok().map(|frame| frame.d)
}

impl Members {
   /// `say` sends a payload to the server.
   pub fn new(say: impl Fn(Vec<u8>) + Send + Sync + 'static) -> Arc<Self> {
      Arc::new(Self {
         say:   Box::new(say),
         state: Mutex::default(),
      })
   }

   fn state(&self) -> MutexGuard<'_, State> {
      self.state.lock().unwrap_or_else(PoisonError::into_inner)
   }

   /// Phoenix to the server: notes which list is open.
   pub fn up(&self, payload: &[u8]) {
      #[derive(Deserialize)]
      struct Subscribe {
         op: u8,
         d:  Value,
      }
      if memchr::memmem::find(payload, b"\"channels\"").is_none() {
         return;
      }
      let Ok(Subscribe { op: 37, d }) = serde_json::from_slice(payload) else {
         return;
      };
      let Some(guilds) = d.get("subscriptions").and_then(Value::as_object) else {
         return;
      };
      let open = guilds.iter().find_map(|(guild, wanted)| {
         let channels = wanted.get("channels")?;
         channels.as_object().is_some_and(|channels| !channels.is_empty()).then(|| {
            Open {
               guild:    guild.clone(),
               channels: channels.clone(),
            }
         })
      });
      if let Some(open) = open {
         let mut state = self.state();
         if state.open.as_ref().is_none_or(|old| old.guild != open.guild) {
            state.online.clear();
         }
         state.open = Some(open);
         // What it answers is as new as it gets.
         state.asked = Some(Instant::now());
      }
   }

   /// Server to Phoenix: asks again after a change to the open list.
   pub fn down(self: &Arc<Self>, frame: &[u8]) {
      let is = |name: &str| sanitise::is(frame, format!("\"t\":\"{name}\"").as_bytes());
      let changed = if is("GUILD_MEMBER_LIST_UPDATE") {
         if let Some(list) = parse::<List>(frame) {
            self.listed(list);
         }
         false
      } else if is("PRESENCE_UPDATE") {
         parse::<Presence>(frame).is_some_and(|presence| {
            let online = presence.online();
            let mut state = self.state();
            state.open.is_some() && state.online.insert(presence.user.id, online) != Some(online)
         })
      } else if is("GUILD_MEMBER_ADD") || is("GUILD_MEMBER_REMOVE") {
         let guild = self.state().open.as_ref().map(|open| open.guild.clone());
         guild.is_some() && parse::<Change>(frame).is_some_and(|change| change.guild_id == guild)
      } else {
         false
      };
      if changed {
         self.ask_later();
      }
   }

   fn listed(&self, list: List) {
      let mut state = self.state();
      if state.open.as_ref().is_none_or(|open| open.guild != list.guild_id) {
         return;
      }
      for member in list.ops.into_iter().flat_map(|op| op.items).filter_map(|item| item.member) {
         let online = Presence {
            user:   User { id: String::new() },
            status: member.presence.and_then(|presence| presence.status),
         }
         .online();
         state.online.insert(member.user.id, online);
      }
   }

   fn ask_later(self: &Arc<Self>) {
      let wait = {
         let mut state = self.state();
         if std::mem::replace(&mut state.due, true) {
            return;
         }
         state.asked
      };
      let left = wait.map_or(Duration::ZERO, |asked| APART.saturating_sub(asked.elapsed()));
      let wait = left.max(GATHER);
      // The connection may be gone by then, and this with it.
      let members = Arc::downgrade(self);
      let waits = thread::Builder::new().name("sunbird-members".to_owned()).spawn(move || {
         thread::sleep(wait);
         if let Some(members) = members.upgrade() {
            members.ask();
         }
      });
      if waits.is_err() {
         self.state().due = false;
      }
   }

   fn ask(&self) {
      let open = {
         let mut state = self.state();
         state.due = false;
         state.asked = Some(Instant::now());
         state.open.clone()
      };
      if let Some(Open { guild, channels }) = open {
         log::debug!("members: asking for the list of {guild} again");
         let wanted = json!({ "op": 37, "d": { "subscriptions": { guild: { "channels": channels } } } });
         (self.say)(wanted.to_string().into_bytes());
      }
   }
}

#[cfg(test)]
mod tests {
   use std::sync::{
      Arc,
      Mutex,
   };

   use super::Members;

   #[test]
   fn asks_only_after_a_change() {
      let said = Arc::new(Mutex::new(Vec::new()));
      let members = Members::new({
         let said = said.clone();
         move |payload| said.lock().unwrap().push(String::from_utf8(payload).unwrap())
      });
      let due = |members: &Members| std::mem::take(&mut members.state().due);
      let presence = |user: &str, status: &str| {
         format!(r#"{{"t":"PRESENCE_UPDATE","s":1,"op":0,"d":{{"user":{{"id":"{user}"}},"status":"{status}"}}}}"#)
      };
      // no list is open yet.
      members.down(presence("1", "online").as_bytes());
      assert!(!due(&members));
      members.up(br#"{"op":37,"d":{"subscriptions":{"7":{"typing":true,"channels":{"8":[[0,99]]}}}}}"#);
      members.up(br#"{"op":37,"d":{"subscriptions":{"9":{"typing":true,"channels":{}}}}}"#);
      members.down(br#"{"t":"GUILD_MEMBER_LIST_UPDATE","s":2,"op":0,"d":{"guild_id":"7","ops":[{"op":"SYNC","range":[0,99],"items":[{"group":{"id":"online","count":1}},{"member":{"user":{"id":"1"},"presence":{"status":"idle"}}},{"member":{"user":{"id":"2"},"presence":{"status":"offline"}}}]}]}}"#);
      members.down(presence("1", "dnd").as_bytes());
      members.down(presence("2", "offline").as_bytes());
      members.down(br#"{"t":"GUILD_MEMBER_ADD","s":3,"op":0,"d":{"guild_id":"6"}}"#);
      assert!(!due(&members));
      members.down(presence("2", "online").as_bytes());
      assert!(due(&members));
      members.down(br#"{"t":"GUILD_MEMBER_REMOVE","s":3,"op":0,"d":{"guild_id":"7","user":{"id":"2"}}}"#);
      assert!(due(&members));
      members.ask();
      assert_eq!(
         *said.lock().unwrap(),
         [r#"{"d":{"subscriptions":{"7":{"channels":{"8":[[0,99]]}}}},"op":37}"#]
      );
   }
}
