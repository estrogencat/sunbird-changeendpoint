//! Shows who reacted inside each reaction, after its count: the first
//! reactors' avatars and how many more there are.
//!
//! `render` has to answer at once, so a message not seen yet is queued and
//! fetched by `deferred`, one request per reaction with a pause between them
//! to stay under Discord's rate limits. A reaction added or removed forgets
//! the message, so the next draw fetches it again.

use std::{
   cell::RefCell,
   collections::{
      HashMap,
      HashSet,
      VecDeque,
   },
};

use sunbird::plugin::{
   discord::get,
   gateway::{
      Filter,
      Payload,
      Subscription,
      subscribe,
   },
   host::{
      defer,
      sleep,
   },
   json::Value,
   log::{
      Level,
      write,
   },
   stores::find_message,
   ui::{
      Decorator,
      Glyph,
      GlyphArt,
      Piece,
      Rendered,
      decorate,
   },
};
use sunbird_sdk::{
   Decoration,
   Event,
};

/// Avatars per reaction.
const SHOWN: u64 = 3;
/// Reactions per message whose reactors are fetched.
const MOST_REACTIONS: usize = 10;
/// Between two requests, in milliseconds.
const GAP_MS: u32 = 300;
/// Messages kept.
const MOST_KEPT: usize = 500;
const EVENTS: [Event; 4] = [
   Event::MessageReactionAdd,
   Event::MessageReactionRemove,
   Event::MessageReactionRemoveAll,
   Event::MessageReactionRemoveEmoji,
];

#[derive(Default)]
struct State {
   /// Each message's pieces, one per reaction in the message's order.
   shown:      HashMap<u64, Vec<Piece>>,
   /// `shown`'s keys, oldest first.
   order:      VecDeque<u64>,
   queue:      VecDeque<u64>,
   queued:     HashSet<u64>,
   /// The message being fetched, `None` once a reaction on it changed since.
   fetching:   Option<u64>,
   running:    bool,
   decorator:  Option<Decorator>,
   subscribed: Vec<Subscription>,
}

thread_local! {
   static STATE: RefCell<State> = RefCell::new(State::default());
}

fn url_encode(value: &str) -> String {
   let mut out = String::with_capacity(value.len() * 3);
   for byte in value.bytes() {
      if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
         out.push(char::from(byte));
      } else {
         out.push_str(&format!("%{byte:02X}"));
      }
   }
   out
}

/// A reaction as the reactions route takes it, and how many reacted normally.
struct Reaction {
   route: String,
   count: u64,
}

fn reaction_of(raw: &Value) -> Reaction {
   let emoji = raw.get("emoji");
   let name = emoji
      .as_ref()
      .and_then(|emoji| emoji.get("name"))
      .and_then(|v| v.text())
      .unwrap_or_default();
   let route = match emoji
      .as_ref()
      .and_then(|emoji| emoji.get("id"))
      .and_then(|v| v.text())
   {
      Some(id) => {
         url_encode(&format!(
            "{}:{id}",
            if name.is_empty() { "_" } else { &name }
         ))
      },
      None => url_encode(&name),
   };
   let count = raw
      .get("count_details")
      .and_then(|details| details.get("normal"))
      .or_else(|| raw.get("count"))
      .and_then(|v| v.unsigned())
      .unwrap_or(0);
   Reaction { route, count }
}

fn avatar(user: &Value) -> Option<Glyph> {
   let id = user.get("id").and_then(|v| v.text())?;
   let uri = match user.get("avatar").and_then(|v| v.text()) {
      Some(hash) => format!("https://cdn.discordapp.com/avatars/{id}/{hash}.png?size=32"),
      None => {
         let index = id.parse::<u64>().ok()? >> 22;
         format!("https://cdn.discordapp.com/embed/avatars/{}.png", index % 6)
      },
   };
   Some(Glyph {
      art:   GlyphArt::Svg(String::new()),
      color: None,
      uri:   Some(uri),
   })
}

/// One piece per reaction of message `id`, empty past the ones fetched.
async fn build(id: u64) -> Result<Vec<Piece>, String> {
   let message = find_message(id).await.ok_or("message not found")?;
   let channel = message.channel().ok_or("no channel")?;
   let reactions = message
      .json()
      .get("reactions")
      .map(|list| list.items())
      .unwrap_or_default();
   let mut pieces = Vec::with_capacity(reactions.len());
   for (index, raw) in reactions.iter().enumerate() {
      let reaction = reaction_of(raw);
      if index >= MOST_REACTIONS || reaction.count == 0 {
         pieces.push(Piece {
            text:  String::new(),
            color: None,
            icons: Vec::new(),
         });
         continue;
      }
      if index > 0 {
         sleep(GAP_MS).await;
         if STATE.with_borrow(|state| state.fetching != Some(id)) {
            break;
         }
      }
      let path = format!(
         "/channels/{channel}/messages/{id}/reactions/{}?limit={SHOWN}&type=0",
         reaction.route
      );
      let response = get(path).await.map_err(|err| err.name().to_owned())?;
      if response.status != 200 {
         return Err(format!("HTTP {}", response.status));
      }
      let icons: Vec<Glyph> = Value::parse(&response.body)
         .map(|list| list.items())
         .unwrap_or_default()
         .iter()
         .filter_map(avatar)
         .collect();
      let more = reaction.count.saturating_sub(icons.len() as u64);
      pieces.push(Piece {
         text: if more > 0 {
            format!("+{more}")
         } else {
            String::new()
         },
         color: None,
         icons,
      });
   }
   Ok(pieces)
}

/// Keeps `pieces` unless they are out of date, and has the message drawn again
/// either way, which fetches it again when they are.
fn remember(id: u64, pieces: Vec<Piece>) {
   STATE.with_borrow_mut(|state| {
      if state.fetching.take().is_some() && state.shown.insert(id, pieces).is_none() {
         state.order.push_back(id);
      }
      while state.order.len() > MOST_KEPT {
         if let Some(old) = state.order.pop_front() {
            state.shown.remove(&old);
         }
      }
      if let Some(decorator) = &state.decorator {
         decorator.invalidate(Some(id));
      }
   });
}

/// Fetches the queued messages one at a time, unless that is already running.
async fn drain() {
   let started = STATE.with_borrow_mut(|state| !std::mem::replace(&mut state.running, true));
   if !started {
      return;
   }
   loop {
      let next = STATE.with_borrow_mut(|state| {
         let id = state.queue.pop_front();
         if let Some(id) = id {
            state.queued.remove(&id);
         }
         state.fetching = id;
         id
      });
      let Some(id) = next else {
         break;
      };
      // Kept empty when it fails, so it is not fetched over and over.
      let pieces = build(id).await.unwrap_or_else(|err| {
         write(Level::Warn, &format!("{id}: {err}"));
         Vec::new()
      });
      remember(id, pieces);
      sleep(GAP_MS).await;
   }
   STATE.with_borrow_mut(|state| state.running = false);
}

struct WhoReacted;

#[sunbird_sdk::plugin(
   platform: ["windows-x86_64", "linux-x86_64"],
   grants: [discord_read, gateway],
   description: "Shows the avatars of who reacted inside each reaction",
   version: "0.1.0",
   min_sunbird: "2026.12.27.0229",
   author: "komeniki",
   enabled: false,
)]
impl Plugin for WhoReacted {
   async fn init() -> Result<(), String> {
      let decorator = decorate(0, Decoration::MessageReactions.name(), 0)?;
      let mut subscribed = Vec::new();
      let filter = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      for event in EVENTS.map(Event::name) {
         match subscribe(0, event, filter) {
            Ok(subscription) => subscribed.push(subscription),
            Err(err) => write(Level::Warn, &format!("{event}: {}", err.name())),
         }
      }
      STATE.with_borrow_mut(|state| {
         state.decorator = Some(decorator);
         state.subscribed = subscribed;
      });
      Ok(())
   }

   async fn gateway_event(_tag: u32, payload: &Payload) {
      let Some(id) = payload
         .json()
         .get("message_id")
         .and_then(|v| v.text())
         .and_then(|text| text.parse::<u64>().ok())
      else {
         return;
      };
      STATE.with_borrow_mut(|state| {
         state.fetching.take_if(|fetching| *fetching == id);
         if state.shown.remove(&id).is_some() {
            state.order.retain(|kept| *kept != id);
            if let Some(decorator) = &state.decorator {
               decorator.invalidate(Some(id));
            }
         }
      });
   }

   fn render(_tag: u32, id: u64) -> Option<Rendered> {
      let (pieces, fetch) = STATE.with_borrow_mut(|state| {
         match state.shown.get(&id) {
            Some(pieces) => (Some(pieces.clone()), false),
            None => (None, state.fetching != Some(id) && state.queued.insert(id)),
         }
      });
      if fetch {
         STATE.with_borrow_mut(|state| {
            if state.queue.len() >= MOST_KEPT
               && let Some(old) = state.queue.pop_front()
            {
               state.queued.remove(&old);
            }
            state.queue.push_back(id);
         });
         defer(0, id);
      }
      pieces
         .filter(|pieces| !pieces.is_empty())
         .map(|pieces| Rendered { pieces, tint: None })
   }

   async fn deferred(_tag: u32, _id: u64) {
      drain().await;
   }
}
