//! Asks the client for each place a plugin can put something and says in the
//! log which ones it got, then which of them Discord drew or sent a press to.
//!
//! `plugin-harness probe <host:port> canary` reads those lines off a running
//! client, so a place whose hook no longer lands on a Discord build shows up
//! by name. Only the optional click probe draws anything.

use std::cell::RefCell;

use exports::sunbird::plugin::ui_handler;
use sunbird::plugin::{
   entities::Message,
   gateway::{
      Filter,
      Payload,
      Subscription,
      subscribe,
   },
   host::{
      now,
      running_on,
   },
   log::{
      Level,
      write,
   },
   stores::sql,
   types::{
      Place,
      Platform,
   },
   ui::{
      Action,
      Button,
      ButtonStyle,
      Choice,
      ClickSpot,
      Component,
      Decorator,
      MessageAction,
      Mounted,
      Node,
      Piece,
      Rendered,
      add_message_action,
      add_message_click,
      clicked_decoration,
      clicked_on,
      decorate,
      mount,
      toast,
   },
};
use sunbird_sdk::{
   Decoration,
   Event,
   Slot,
};

const SLOTS: [Slot; 5] = [
   Slot::ComposerActions,
   Slot::AccountActions,
   Slot::HeaderActions,
   Slot::ServerList,
   Slot::GifPicker,
];

const DECORATIONS: [Decoration; 12] = [
   Decoration::MessageContent,
   Decoration::MessageContentMarkup,
   Decoration::MessageHeader,
   Decoration::MessageText,
   Decoration::MemberName,
   Decoration::AuthorName,
   Decoration::ChannelStart,
   Decoration::ChannelEnd,
   Decoration::ServerTooltip,
   Decoration::ComposerCount,
   Decoration::TimeoutTooltip,
   Decoration::MessageReactions,
];

/// Tags below this are an index into [`DECORATIONS`], and from it on into
/// [`SLOTS`].
const BUTTONS: u32 = 100;
const GATEWAY: u32 = 200;

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "clicks",
      title = "Click probe label (empty disables it at startup)",
      default = ""
   )]
   clicks: String,
}

#[derive(Default)]
struct Held {
   clicks:      Option<Mounted>,
   _buttons:    Vec<(Node, Mounted)>,
   _decorators: Vec<Decorator>,
   _action:     Option<Action>,
   _heard:      Option<Subscription>,
   /// What was said already, so each line is logged once.
   said:        Vec<String>,
}

thread_local! {
   static HELD: RefCell<Held> = RefCell::new(Held::default());
}

fn say(line: String) {
   let new = HELD.with_borrow_mut(|held| {
      let new = !held.said.contains(&line);
      if new {
         held.said.push(line.clone());
      }
      new
   });
   if new {
      write(Level::Info, &format!("canary: {line}"));
   }
}

fn asked<T>(place: &str, got: Result<T, String>) -> Option<T> {
   match got {
      Ok(got) => {
         say(format!("got {place}"));
         Some(got)
      },
      Err(why) => {
         say(format!("refused {place}: {why}"));
         None
      },
   }
}

fn button(at: usize, slot: Slot) -> Result<(Node, Mounted), String> {
   let tag = BUTTONS + u32::try_from(at).unwrap_or(0);
   let node = Node::create(
      tag,
      &Component::Button(Button {
         label:    "Canary".to_owned(),
         icon:     None,
         style:    ButtonStyle::Secondary,
         active:   false,
         disabled: false,
      }),
   )
   .map_err(|err| err.name().to_owned())?;
   let mounted = mount(slot.name(), &node).map_err(|err| err.name().to_owned())?;
   Ok((node, mounted))
}

struct Canary;

#[sunbird_sdk::plugin(
   settings: Options,
   grants: [gateway],
   description: "Reports which plugin surfaces this Discord build still has, for Sunbird's own checks",
   version: "0.2.0",
   author: "amaanq",
   enabled: false,
   unlisted: true,
)]
impl Plugin for Canary {
   async fn init() -> Result<(), String> {
      let client = match running_on() {
         Platform::Android | Platform::Ios => "mobile",
         Platform::Windows | Platform::Linux | Platform::Macos => "desktop",
      };

      say(format!("start {client} {}", now()));
      let mut held = Held::default();
      if !Options::load().clicks.is_empty() {
         held.clicks = Some(add_message_click(300).map_err(|err| err.name().to_owned())?);
      }
      for (at, slot) in SLOTS.into_iter().enumerate() {
         held._buttons.extend(asked(slot.name(), button(at, slot)));
      }
      for (at, decoration) in DECORATIONS.into_iter().enumerate() {
         let tag = u32::try_from(at).unwrap_or(0);
         let got = decorate(tag, decoration.name(), 0).map_err(|err| err.name().to_owned());
         held._decorators.extend(asked(decoration.name(), got));
      }
      held._action = asked(
         "message-action",
         add_message_action(0, &MessageAction {
            row:         Choice {
               label:  "Canary".to_owned(),
               icon:   None,
               danger: false,
            },
            priority:    0,
            conditional: false,
            children:    Vec::new(),
         })
         .map_err(|err| err.name().to_owned()),
      );
      let all = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      held._heard = asked(
         "gateway",
         subscribe(GATEWAY, Event::MessageCreate.name(), all).map_err(|err| err.name().to_owned()),
      );

      let said = HELD.with_borrow_mut(|said| std::mem::take(&mut said.said));
      held.said = said;
      HELD.set(held);

      let rows = sql("SELECT k FROM meta WHERE k = 'me'".to_owned(), Vec::new()).await;
      asked("cache", rows.map(|rows| rows.rows.len()));
      Ok(())
   }

   async fn gateway_event(_tag: u32, _payload: &Payload) {
      say("heard gateway".to_owned());
   }

   async fn ui_event(tag: u32, event: ui_handler::Event, _place: Place) {
      let slot = tag
         .checked_sub(BUTTONS)
         .and_then(|at| SLOTS.get(at as usize));
      if let (Some(slot), ui_handler::Event::Press) = (slot, event) {
         say(format!("pressed {}", slot.name()));
      }
   }

   fn render(tag: u32, _id: u64) -> Option<Rendered> {
      if let Some(decoration) = DECORATIONS.get(tag as usize) {
         say(format!("drew {}", decoration.name()));
         if HELD.with_borrow(|held| held.clicks.is_some())
            && matches!(
               decoration,
               Decoration::MessageContent | Decoration::MessageContentMarkup
            )
         {
            if clicked_on() != ClickSpot::Message || clicked_decoration().is_some() {
               toast("click leaked into render");
            }
            let pieces = (0..3)
               .map(|piece| {
                  Piece {
                     text:  if *decoration == Decoration::MessageContentMarkup && piece == 0 {
                        String::new()
                     } else {
                        format!("{} {piece}", decoration.name())
                     },
                     color: None,
                     icons: Vec::new(),
                  }
               })
               .collect();
            return Some(Rendered { pieces, tint: None });
         }
      }
      None
   }

   fn message_clicked(_tag: u32, _message: &Message) -> bool {
      let label = Options::load().clicks;
      match (clicked_on(), clicked_decoration()) {
         (ClickSpot::Decoration, Some(hit)) => {
            toast(&format!("{label} {}:{}", hit.decorator, hit.piece))
         },
         (ClickSpot::Message, None) => toast(&format!("{label} message")),
         _ => toast("inconsistent click"),
      }
      true
   }

   async fn message_action(_tag: u32, _child: Option<u32>, _message: &Message) {
      say("pressed message-action".to_owned());
   }
}
