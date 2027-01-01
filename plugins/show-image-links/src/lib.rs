//! Inspired by Show Image Links for Valenced and Vencord's ImageLink.

use std::{
   cell::RefCell,
   collections::{
      HashMap,
      HashSet,
      VecDeque,
   },
};

use sunbird::plugin::{
   entities::{
      Message,
      MessageFlags,
   },
   gateway::{
      Filter,
      Payload,
      Subscription,
      subscribe,
   },
   host::{
      current_user,
      defer,
      running_on,
      sleep,
   },
   json::Value,
   stores,
   types::Platform,
   ui::{
      Decorator,
      Piece,
      Rendered,
      decorate,
   },
};
use sunbird_sdk::{
   Decoration,
   Event,
};

fn originals(content: &str) -> Vec<String> {
   let mut urls = Vec::new();
   for url in content.split_whitespace() {
      let Some((scheme, rest)) = url.split_once("://") else {
         return Vec::new();
      };
      let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
      if !(scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
         || host.is_empty()
         || host.contains('@')
         || url.contains(['<', '>', '|', '`', '\\'])
         || url.chars().any(char::is_control)
      {
         return Vec::new();
      }
      if !urls.iter().any(|known| known == url) {
         urls.push(url.to_owned());
      }
   }
   urls
}

fn previews(message: &Message) -> Option<HashSet<String>> {
   let embeds = message.json().get("embeds")?;
   // The typed embed and media views don't expose content flags.
   let flagged = |item: &Value| {
      item
         .get("flags")
         .is_some_and(|flags| flags.unsigned() != Some(0))
   };
   for embed in embeds.items() {
      if flagged(&embed)
         || ["image", "video", "thumbnail"]
            .iter()
            .filter_map(|key| embed.get(key))
            .any(|media| flagged(&media))
      {
         return Some(HashSet::new());
      }
   }
   let mut urls = HashSet::new();
   for embed in message.embeds() {
      let (Some("image" | "gifv"), Some(url)) = (embed.kind().as_deref(), embed.url()) else {
         return Some(HashSet::new());
      };
      urls.insert(url);
   }
   Some(urls)
}

fn flagged(message: &Message) -> bool {
   message.flags().intersects(
      MessageFlags::SUPPRESS_EMBEDS
         | MessageFlags::EPHEMERAL
         | MessageFlags::LOADING
         | MessageFlags::GUILD_FEED_HIDDEN
         | MessageFlags::HIDDEN_SUSPENDED_USER
         | MessageFlags::HAS_SNAPSHOT,
   )
}

#[derive(Default)]
struct Row {
   id:          u64,
   reading:     Option<u32>,
   urls:        Vec<String>,
   previews:    Option<HashSet<String>>,
   flagged:     bool,
   attachments: bool,
   stickers:    bool,
}

impl Row {
   fn update(&mut self, message: &Message) {
      // A partial edit says nothing about fields it omits.
      let json = message.json();
      if json.get("flags").is_some() {
         self.flagged = flagged(message);
      }
      if json.get("attachments").is_some() {
         self.attachments = !message.attachments().is_empty();
      }
      if json.get("sticker_items").is_some() {
         self.stickers = !message.sticker_items().is_empty();
      }
      if self.flagged || self.attachments || self.stickers {
         self.reading = None;
      }
      if let Some(content) = message.content() {
         self.reading = None;
         let urls = originals(&content);
         if self.urls != urls {
            self.urls = urls;
            self.previews = None;
         }
      }
      if (self.reading.is_some() || !self.urls.is_empty())
         && let Some(urls) = previews(message)
      {
         self.previews = Some(urls);
      }
   }

   fn visible(&self) -> bool {
      !self.flagged
         && !self.attachments
         && !self.stickers
         && !self.urls.is_empty()
         && self.previews.as_ref().is_some_and(|previews| {
            self.urls.len() == previews.len() && self.urls.iter().all(|url| previews.contains(url))
         })
   }
}

enum Display {
   Shown,
   Deleted,
}

#[derive(Default)]
struct State {
   decorator: Option<Decorator>,
   hooks:     Vec<Subscription>,
   user:      Option<u64>,
   rows:      VecDeque<Row>,
   displays:  HashMap<u64, Display>,
   order:     VecDeque<u64>,
   next_read: u32,
}

impl State {
   fn select(&mut self, user: Option<u64>) {
      if self.user != user {
         self.user = user;
         self.rows.clear();
         self.displays.clear();
         self.order.clear();
         if let Some(decorator) = &self.decorator {
            decorator.invalidate(None);
         }
      }
   }

   fn insert(&mut self, row: Row) {
      if self.rows.len() == 512 {
         self.rows.pop_front();
      }
      self.rows.push_back(row);
   }

   fn remember(&mut self, id: u64, display: Display) {
      // Desktop keeps 8192 accessories, longer than we keep the URLs.
      if self.displays.insert(id, display).is_none() {
         self.order.push_back(id);
         if self.order.len() > 8192
            && let Some(old) = self.order.pop_front()
         {
            self.displays.remove(&old);
         }
      }
   }

   fn change(&mut self, id: u64, message: Option<&Message>, created: bool) {
      let shown = match self.displays.get(&id) {
         Some(Display::Deleted) => return,
         Some(Display::Shown) => true,
         None => false,
      };
      let Some(message) = message else {
         let before = self.rows.len();
         self.rows.retain(|row| row.id != id);
         if shown || self.rows.len() != before {
            // Invalidation can redraw from a copy that predates the deletion.
            self.remember(id, Display::Deleted);
            self.invalidate(id);
         }
         return;
      };
      if let Some(row) = self.rows.iter_mut().find(|row| row.id == id) {
         row.update(message);
         if shown || row.visible() {
            self.invalidate(id);
         }
      } else if shown || created {
         let mut row = Row {
            id,
            ..Row::default()
         };
         row.update(message);
         if shown || !row.urls.is_empty() {
            self.insert(row);
         }
         if shown {
            self.invalidate(id);
         }
      }
   }

   fn pending_read(&mut self, id: u64, tag: u32) -> Option<&mut Row> {
      self.select(current_user());
      self
         .rows
         .iter_mut()
         .find(|row| row.id == id && row.reading == Some(tag))
   }

   fn invalidate(&self, id: u64) {
      if let Some(decorator) = &self.decorator {
         decorator.invalidate(Some(id));
      }
   }
}

thread_local! {
   static STATE: RefCell<State> = RefCell::new(State::default());
}

struct ShowImageLinks;

#[sunbird_sdk::plugin(
   grants: [gateway],
   description: "Shows the original URLs below messages containing only embedded image or GIF links",
   version: "0.1.0",
   author: "hawkff",
   enabled: false,
)]
impl Plugin for ShowImageLinks {
   async fn init() -> Result<(), String> {
      let decorator = decorate(0, Decoration::MessageContent.name(), 0)?;
      let all = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      let mut hooks = vec![
         subscribe(0, Event::MessageUpdate.name(), all)?,
         subscribe(0, Event::MessageDelete.name(), all)?,
         subscribe(0, Event::MessageDeleteBulk.name(), all)?,
      ];
      // Phones can draw a new message before it reaches the local cache.
      if matches!(running_on(), Platform::Android | Platform::Ios) {
         hooks.push(subscribe(0, Event::MessageCreate.name(), all)?);
      }
      STATE.with_borrow_mut(|state| {
         state.decorator = Some(decorator);
         state.hooks = hooks;
         state.user = current_user();
      });
      Ok(())
   }

   async fn account_switched(user: u64) {
      STATE.with_borrow_mut(|state| state.select(Some(user)));
   }

   async fn gateway_event(_tag: u32, payload: &Payload) {
      STATE.with_borrow_mut(|state| {
         state.select(current_user());
         if state.user.is_none() {
            return;
         }
         let event = payload.event();
         if event == Event::MessageDeleteBulk.name() {
            if let Some(ids) = payload.json().get("ids") {
               for id in ids.items().iter().filter_map(Value::unsigned) {
                  state.change(id, None, false);
               }
            }
         } else if let Some(id) = payload.id() {
            state.change(
               id,
               payload.message().as_ref(),
               event == Event::MessageCreate.name(),
            );
         }
      });
   }

   fn render(_tag: u32, id: u64) -> Option<Rendered> {
      STATE.with_borrow_mut(|state| {
         state.select(current_user());
         state.user?;
         if matches!(state.displays.get(&id), Some(Display::Deleted)) {
            return None;
         }
         let row = if let Some(row) = state.rows.iter().find(|row| row.id == id) {
            // Desktop receives edits for background accounts too.
            if row.visible()
               && let Some(message) = stores::drawn_message(id)
               && (flagged(&message)
                  || !message.attachments().is_empty()
                  || !message.sticker_items().is_empty()
                  || originals(&message.content()?) != row.urls)
            {
               return None;
            }
            row
         } else {
            let mut row = Row {
               id,
               ..Row::default()
            };
            if let Some(message) = stores::drawn_message(id) {
               row.update(&message);
            } else {
               state.next_read = state.next_read.wrapping_add(1);
               row.reading = Some(state.next_read);
               defer(state.next_read, id);
            }
            state.insert(row);
            state.rows.back()?
         };
         if !row.visible() {
            return None;
         }
         let pieces = row
            .urls
            .iter()
            .map(|url| {
               Piece {
                  text:  url.clone(),
                  color: None,
                  icons: Vec::new(),
               }
            })
            .collect();
         state.remember(id, Display::Shown);
         Some(Rendered { pieces, tint: None })
      })
   }

   async fn deferred(tag: u32, id: u64) {
      let mut message = stores::find_message(id).await;
      if message.is_none() {
         // A phone can draw history before its page reaches the cache.
         sleep(250).await;
         if STATE.with_borrow_mut(|state| state.pending_read(id, tag).is_none()) {
            return;
         }
         message = stores::find_message(id).await;
      }
      STATE.with_borrow_mut(|state| {
         let Some(row) = state.pending_read(id, tag) else {
            return;
         };
         row.reading = None;
         if let Some(message) = message {
            // An embed-only update may have arrived during the read.
            let newer = row.previews.take();
            row.update(&message);
            if newer.is_some() {
               row.previews = newer;
            }
            if row.visible() {
               state.invalidate(id);
            }
         }
      });
   }
}
