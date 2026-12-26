use std::{
   cell::RefCell,
   collections::{
      HashMap,
      HashSet,
      VecDeque,
   },
};

use sunbird::plugin::{
   entities::Message,
   gateway::{
      Filter,
      Payload,
      Subscription,
      subscribe,
   },
   host::{
      defer,
      running_on,
   },
   http,
   stores,
   types::Platform,
   ui::{
      Decorator,
      Glyph,
      GlyphArt,
      Mounted,
      Piece,
      Rendered,
      add_message_click,
      clicked_decoration,
      decorate,
      toast,
   },
};
use sunbird_sdk::{
   Decoration,
   Event,
   Tag,
};

#[derive(Clone, Copy, Tag)]
enum Hook {
   Magnet,
   Read,
   Changed,
   Deleted,
}

const BLURPLE: u32 = 0xFF58_65F2;
const MAX_LINKS: usize = 20;
const KEPT: usize = 512;
const MAGNET_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M4 4h4v3.5H4zM16 4h4v3.5h-4zM4 9h4v4a4 4 0 0 0 8 0V9h4v4a8 8 0 0 1-16 0z"/></svg>"#;

#[derive(Default)]
struct State {
   decorator: Option<Decorator>,
   click:     Option<Mounted>,
   hooks:     Vec<Subscription>,
   /// Cached magnet lists per message for clients without `drawn_message`
   /// (phones).
   cached:    HashMap<u64, Vec<String>>,
   order:     VecDeque<u64>,
   pending:   HashSet<u64>,
}

thread_local! {
   static STATE: RefCell<State> = RefCell::new(State::default());
}

fn magnets(content: &str) -> Vec<&str> {
   let mut out = Vec::new();
   let mut starts = content.match_indices("magnet:?").peekable();
   while let Some((start, _)) = starts.next() {
      let end = starts.peek().map_or(content.len(), |&(next, _)| next);
      let mut candidate = content[start..end]
         .split(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\'' | '`' | '|'))
         .next()
         .unwrap_or_default()
         .trim_end_matches([',', '.', ';', '!', '?', ':']);
      // Preserve balanced parentheses in a display name inside a Markdown link.
      for open in content[..start].chars().rev() {
         let close = match open {
            '(' => ')',
            '[' => ']',
            '{' => '}',
            '*' | '_' | '~' => open,
            _ => break,
         };
         if open != close && candidate.matches(open).count() >= candidate.matches(close).count() {
            break;
         }
         let Some(inner) = candidate.strip_suffix(close) else {
            break;
         };
         candidate = inner;
      }
      let has_xt = candidate.strip_prefix("magnet:?").is_some_and(|query| {
         query
            .split('&')
            .any(|param| param.strip_prefix("xt=").is_some_and(|v| !v.is_empty()))
      });
      if candidate.len() >= 20 && has_xt {
         out.push(candidate);
         if out.len() >= MAX_LINKS {
            break;
         }
      }
   }
   out
}

fn magnet_name(magnet: &str) -> String {
   let Some(raw) = magnet
      .strip_prefix("magnet:?")
      .and_then(|query| query.split('&').find_map(|param| param.strip_prefix("dn=")))
   else {
      return "Magnet".to_owned();
   };
   let mut bytes = raw.as_bytes();
   let mut decoded = Vec::with_capacity(bytes.len());
   let hex = |byte: u8| (byte as char).to_digit(16);
   while let [byte, rest @ ..] = bytes {
      bytes = rest;
      if *byte == b'%'
         && let [high, low, tail @ ..] = rest
         && let (Some(high), Some(low)) = (hex(*high), hex(*low))
      {
         #[expect(
            clippy::cast_possible_truncation,
            reason = "two hex nibbles always fit in a byte"
         )]
         decoded.push((high << 4 | low) as u8);
         bytes = tail;
      } else {
         decoded.push(if *byte == b'+' { b' ' } else { *byte });
      }
   }
   let name = String::from_utf8(decoded)
      .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned());
   let trimmed = name.trim();
   if trimmed.is_empty() {
      "Magnet".to_owned()
   } else {
      trimmed.to_owned()
   }
}

fn remember(id: u64, content: &str) {
   let found: Vec<String> = magnets(content).into_iter().map(str::to_owned).collect();
   STATE.with_borrow_mut(|state| {
      state.pending.remove(&id);
      if state.cached.get(&id) == Some(&found) {
         return;
      }
      if !state.cached.contains_key(&id) {
         if state.order.len() >= KEPT
            && let Some(old) = state.order.pop_front()
         {
            state.cached.remove(&old);
         }
         state.order.push_back(id);
      }
      state.cached.insert(id, found);
      if let Some(decorator) = &state.decorator {
         decorator.invalidate(Some(id));
      }
   });
}

fn pieces_for<'a>(found: impl IntoIterator<Item = &'a str>) -> Option<Rendered> {
   let phone = matches!(running_on(), Platform::Android | Platform::Ios);
   let pieces: Vec<Piece> = found
      .into_iter()
      .map(|magnet| {
         let name = magnet_name(magnet);
         Piece {
            text:  if phone { format!("🧲 {name}") } else { name },
            color: Some(BLURPLE),
            icons: if phone {
               Vec::new()
            } else {
               vec![Glyph {
                  art:   GlyphArt::Svg(MAGNET_SVG.to_owned()),
                  color: Some(BLURPLE),
                  uri:   None,
               }]
            },
         }
      })
      .collect();
   (!pieces.is_empty()).then_some(Rendered { pieces, tint: None })
}

struct MagnetLinks;

#[sunbird_sdk::plugin(
   tags: Hook,
   grants: [gateway, http],
   description: "Adds clickable links below messages containing magnet URIs",
   version: "0.1.1",
   author: "luci.78",
   min_sunbird: "2026.12.25.1500",
)]
impl Plugin for MagnetLinks {
   async fn init() -> Result<(), String> {
      let decorator = decorate(Hook::Magnet.into(), Decoration::MessageContent.name(), 0)?;
      let click = add_message_click(Hook::Magnet.into())?;
      let all = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      let hooks = vec![
         subscribe(Hook::Changed.into(), Event::MessageCreate.name(), all)?,
         subscribe(Hook::Changed.into(), Event::MessageUpdate.name(), all)?,
         subscribe(Hook::Deleted.into(), Event::MessageDelete.name(), all)?,
      ];
      STATE.with_borrow_mut(|state| {
         state.decorator = Some(decorator);
         state.click = Some(click);
         state.hooks = hooks;
      });
      Ok(())
   }

   async fn gateway_event(tag: Hook, payload: &Payload) {
      let Some(id) = payload.id() else {
         return;
      };
      if matches!(tag, Hook::Deleted) {
         remember(id, "");
      } else if let Some(content) = payload.content() {
         remember(id, &content);
      }
   }

   async fn deferred(_tag: Hook, id: u64) {
      let message = stores::find_message(id).await;
      // An edit or deletion received during the lookup takes precedence.
      if STATE.with_borrow_mut(|state| state.pending.remove(&id))
         && let Some(content) = message.and_then(|m| m.content())
      {
         remember(id, &content);
      }
   }

   fn render(_tag: Hook, id: u64) -> Option<Rendered> {
      STATE.with_borrow_mut(|state| {
         if let Some(cached) = state.cached.get(&id) {
            return pieces_for(cached.iter().map(String::as_str));
         }
         if let Some(text) = stores::drawn_message(id).and_then(|message| message.content()) {
            return pieces_for(magnets(&text));
         }
         if state.pending.insert(id) {
            defer(Hook::Read.into(), id);
         }
         None
      })
   }

   fn message_clicked(_tag: Hook, message: &Message) -> bool {
      let Some(hit) = clicked_decoration() else {
         return false;
      };
      if hit.decorator != u32::from(Hook::Magnet) {
         return false;
      }
      let Some(id) = message.id() else {
         return false;
      };
      let index = hit.piece as usize;
      let link = STATE.with_borrow(|state| {
         if let Some(cached) = state.cached.get(&id) {
            return cached.get(index).cloned();
         }
         magnets(&message.content()?)
            .get(index)
            .map(|uri| (*uri).to_owned())
      });
      let Some(link) = link else {
         return false;
      };
      if http::open_url(&link).is_err() {
         toast("Could not open magnet link");
      }
      true
   }
}
