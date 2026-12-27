use std::{
   cell::RefCell,
   collections::{
      HashMap,
      VecDeque,
   },
};

use exports::sunbird::plugin::rewrite_handler::Verdict;
use sunbird::plugin::{
   discord::{
      Endpoint,
      Interceptor,
      Method,
      Pattern,
      Request,
      Route,
      observe,
   },
   entities::Body,
   gateway::{
      Filter,
      Payload,
      Subscription,
      subscribe,
   },
   host::current_user,
   json::{
      Kind,
      Value,
   },
   log::{
      Level,
      write,
   },
   rewrite::intercept,
   stores::{
      Cell,
      sql,
   },
   tweaks::{
      Held,
      take,
   },
};
use sunbird_sdk::Event;

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Choice)]
enum Affected {
   #[choice(value = "both_dms", label = "Both")]
   Both,
   #[choice(value = "user_dm", label = "User DMs")]
   Users,
   #[choice(value = "group_dm", label = "Group DMs")]
   Groups,
}

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "channelToAffect",
      title = "DMs to affect",
      description = "Which kind of DM pings once until you read it",
      default = Affected::Both
   )]
   affected:       Affected,
   #[setting(
      key = "allowMentions",
      title = "Always ping for @mentions",
      description = "Messages that mention you ping every time",
      default = false
   )]
   allow_mentions: bool,
   #[setting(
      key = "allowEveryone",
      title = "Always ping for @everyone",
      description = "@everyone and @here in group DMs ping every time",
      default = false
   )]
   allow_everyone: bool,
}

#[derive(Clone, Copy, sunbird_sdk::Tag)]
enum Hook {
   Created,
   Ready,
   /// This account read a channel, here or on another device.
   Read,
   /// Discord's request telling its servers a channel was read.
   Ack,
   /// The same for many channels at once.
   AckBulk,
}

const DM: u64 = 1;
const GROUP_DM: u64 = 3;
/// Messages kept silent at once, the oldest let go first. Discord asks how a
/// message alerts right after it arrives.
const KEPT: usize = 32;

#[derive(Default)]
struct State {
   /// The newest message of each private channel with something unread.
   unread:    HashMap<u64, u64>,
   silent:    VecDeque<Held>,
   hooks:     Vec<Subscription>,
   observers: Vec<Interceptor>,
   warned:    bool,
}

thread_local! {
   static STATE: RefCell<State> = RefCell::new(State::default());
}

fn id_of(value: &Value) -> Option<u64> {
   match value.kind() {
      Kind::Text => value.text()?.parse().ok(),
      _ => value.unsigned(),
   }
}

fn field(value: &Value, key: &str) -> Option<u64> {
   id_of(&value.get(key)?)
}

/// Whether `message` pings whatever is unread in its channel.
fn always_pings(message: &Value, me: Option<u64>) -> bool {
   let options = Options::load();
   let kind = message.get("channel_type").and_then(|kind| kind.unsigned());
   let affected = match kind {
      Some(GROUP_DM) => options.affected != Affected::Users,
      Some(DM) | None => options.affected != Affected::Groups,
      Some(_) => false,
   };
   !affected
      || (options.allow_everyone
         && message
            .get("mention_everyone")
            .and_then(|everyone| everyone.boolean())
            == Some(true))
      || (options.allow_mentions
         && me.is_some()
         && message
            .get("mentions")
            .is_some_and(|users| users.items().iter().any(|user| field(user, "id") == me)))
}

fn silence(message: u64) {
   match take(&sunbird_sdk::silence_alert(message)) {
      Ok(held) => {
         let _gone = STATE.with_borrow_mut(|state| {
            state.silent.push_back(held);
            (state.silent.len() > KEPT).then(|| state.silent.pop_front())
         });
      },
      Err(err) => {
         if !STATE.with_borrow_mut(|state| std::mem::replace(&mut state.warned, true)) {
            write(
               Level::Warn,
               &format!("messages keep pinging here: {}", err.name()),
            );
         }
      },
   }
}

/// Takes `channel` as read up to `message`. A newer message leaves it unread.
fn read(channel: u64, message: Option<u64>) {
   STATE.with_borrow_mut(|state| {
      if let Some(&newest) = state.unread.get(&channel)
         && message.is_none_or(|message| message >= newest)
      {
         state.unread.remove(&channel);
      }
   });
}

/// The private channels READY counts unread messages in.
fn unread_in(ready: &Value) -> HashMap<u64, u64> {
   let private = ready
      .get("private_channels")
      .map(|channels| channels.items())
      .unwrap_or_default()
      .iter()
      .filter_map(|channel| Some((field(channel, "id")?, field(channel, "last_message_id"))))
      .collect::<HashMap<u64, Option<u64>>>();
   let states = ready.get("read_state");
   let entries = states
      .as_ref()
      .and_then(|states| states.get("entries"))
      .or(states)
      .map(|entries| entries.items())
      .unwrap_or_default();
   entries
      .iter()
      .filter(|entry| field(entry, "mention_count").is_some_and(|count| count > 0))
      .filter_map(|entry| {
         let channel = field(entry, "id")?;
         Some((channel, (*private.get(&channel)?).unwrap_or(0)))
      })
      .collect()
}

/// The channel and message of `/channels/<channel>/messages/<message>/ack`.
fn acked(path: &str) -> Option<(u64, u64)> {
   let path = path.split('?').next()?;
   let (channel, message) = path
      .strip_prefix("/channels/")?
      .strip_suffix("/ack")?
      .split_once("/messages/")?;
   Some((channel.parse().ok()?, message.parse().ok()?))
}

struct OnePingPerDm;

#[sunbird_sdk::plugin(
   platform: "windows-x86_64",
   settings: Options,
   grants: [gateway, rewrite, discord_read],
   description: "Pings only for the first unread message of a DM, until you read it",
   version: "1.0.0",
   author: "Lumince",
   tags: Hook,
   enabled: false,
   min_sunbird: "2026.12.27.0252",
)]
impl Plugin for OnePingPerDm {
   async fn init() -> Result<(), String> {
      let all = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      let hooks = vec![
         intercept(Hook::Created.into(), Event::MessageCreate.name(), all)?,
         subscribe(Hook::Ready.into(), Event::Ready.name(), all)?,
         subscribe(Hook::Read.into(), Event::MessageAck.name(), all)?,
      ];
      let route = |prefix: &str, suffix: Option<&str>| {
         Route {
            method:   Some(Method::Post),
            endpoint: Endpoint::Path(Pattern {
               prefix: prefix.to_owned(),
               suffix: suffix.map(str::to_owned),
            }),
         }
      };
      let observers = vec![
         observe(Hook::Ack.into(), &route("/channels/", Some("/ack"))),
         observe(Hook::AckBulk.into(), &route("/read-states/ack-bulk", None)),
      ];
      STATE.with_borrow_mut(|state| {
         state.hooks = hooks;
         state.observers = observers;
      });
      Ok(())
   }

   fn rewrite(_tag: Hook, payload: &Payload) -> Verdict {
      if payload.guild().is_some() {
         return Verdict::Keep;
      }
      let (Some(channel), Some(message)) = (payload.channel(), payload.id()) else {
         return Verdict::Keep;
      };
      let me = current_user();
      if me.is_some() && payload.author() == me {
         read(channel, None);
         return Verdict::Keep;
      }
      let first = STATE.with_borrow_mut(|state| state.unread.insert(channel, message).is_none());
      if !first && !always_pings(&payload.json(), me) {
         silence(message);
      }
      Verdict::Keep
   }

   async fn gateway_event(tag: Hook, payload: &Payload) {
      match tag {
         Hook::Ready => {
            let unread = unread_in(&payload.json());
            STATE.with_borrow_mut(|state| state.unread = unread);
         },
         Hook::Read => {
            if let Some(channel) = payload.channel() {
               read(channel, field(&payload.json(), "message_id"));
            }
         },
         Hook::Created | Hook::Ack | Hook::AckBulk => {},
      }
   }

   async fn discord_response(tag: Hook, request: Request, status: u16, _body: &Body) {
      if !(200..300).contains(&status) {
         return;
      }
      match tag {
         Hook::Ack => {
            if let Some((channel, message)) = acked(&request.path) {
               read(channel, Some(message));
            }
         },
         // The response has no channel ids. Compare the local read positions
         // against the newest DM messages, including arrivals during the request.
         Hook::AckBulk => {
            let channels = STATE.with_borrow(|state| {
               state
                  .unread
                  .keys()
                  .map(|id| format!("{id:020}"))
                  .collect::<Vec<_>>()
            });
            if channels.is_empty() {
               return;
            }
            let slots = vec!["?"; channels.len()].join(",");
            let query = format!(
               "SELECT k, CAST(json_extract(CAST(v AS TEXT), '$.ack_message_id') AS TEXT) FROM \
                read_states WHERE k IN ({slots})"
            );
            if let Ok(rows) = sql(query, channels).await {
               for row in rows.rows {
                  if let [Cell::Text(channel), Cell::Text(message)] = row.as_slice()
                     && let (Ok(channel), Ok(message)) = (channel.parse(), message.parse())
                  {
                     read(channel, Some(message));
                  }
               }
            }
         },
         Hook::Created | Hook::Ready | Hook::Read => {},
      }
   }
}
