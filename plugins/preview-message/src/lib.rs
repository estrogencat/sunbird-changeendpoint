use std::cell::{
   Cell,
   RefCell,
};

use exports::sunbird::plugin::ui_handler::Event;
use sunbird::plugin::{
   host::current_user,
   messages::{
      LocalMessage,
      composer_text_in,
      composer_visible,
      sent_as,
      show_local,
   },
   types::{
      Icon,
      Place,
   },
   ui::{
      Action,
      Button,
      ButtonStyle,
      Choice as Row,
      Component,
      MenuAction,
      MenuTarget,
      Mounted,
      Node,
      add_attach_action,
      current_place,
      mount,
      toast,
   },
};
use sunbird_sdk::Slot;

// A speech bubble with an eye cut out of it, filling the chat bar's 20px box.
const GLYPH: &str = concat!(
   r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#000" "##,
   r##"fill-rule="evenodd" d=""##,
   "M4 3h16a2.5 2.5 0 0 1 2.5 2.5v10A2.5 2.5 0 0 1 20 18h-7.1l-4.7 3.6A.75.75 0 0 1 7 21v-3H4a2.5 ",
   "2.5 0 0 1-2.5-2.5v-10A2.5 2.5 0 0 1 4 3Z",
   "M12 6.25c-3.1 0-5.5 2-6.5 4.25 1 2.25 3.4 4.25 6.5 4.25s5.5-2 6.5-4.25c-1-2.25-3.4-4.25-6.5-4.25Z",
   "M12 12.75a2.25 2.25 0 1 0 0-4.5 2.25 2.25 0 0 0 0 4.5Z",
   r##""/></svg>"##,
);

thread_local! {
   static BUTTON: RefCell<Option<(Node, Mounted)>> = const { RefCell::new(None) };
   static ROW: RefCell<Option<Action>> = const { RefCell::new(None) };
   static PRESS: Cell<u64> = const { Cell::new(0) };
   static PREVIEW: RefCell<Option<LocalMessage>> = const { RefCell::new(None) };
}

/// Shows what is typed in the message box at `place` as it would be sent.
async fn preview(place: Place) {
   let user = current_user();
   let press = PRESS.get().wrapping_add(1);
   PRESS.set(press);
   drop(PREVIEW.take());
   let Some(text) = place.channel.and_then(composer_text_in) else {
      toast("No message box to preview");
      return;
   };
   if text.trim().is_empty() {
      toast("Nothing to preview yet");
      return;
   }
   if current_user() != user {
      return;
   }
   let sent = sent_as(place, text).await;
   // Slow hooks can finish after a newer press or a channel switch.
   if PRESS.get() != press || current_user() != user {
      return;
   }
   let visible = place.channel.is_some_and(composer_visible);
   if current_user() != user {
      return;
   }
   if !visible {
      toast("Could not confirm the message box is still open");
      return;
   }
   let Some(sent) = sent else {
      toast("A plugin would keep this message from being sent");
      return;
   };
   match show_local(place, &sent, "Preview") {
      Some(message) => PREVIEW.set(Some(message)),
      None => toast("Could not preview here"),
   }
}

#[derive(Clone, Copy, PartialEq, sunbird_sdk::Choice)]
enum Shown {
   #[choice(value = "bar", label = "In the chat bar")]
   Bar,
   #[choice(value = "menu", label = "In the + menu")]
   Menu,
   #[choice(value = "both", label = "In both")]
   Both,
}

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "shown",
      title = "Where Preview shows",
      description = "The + menu takes it on Windows and Linux. Elsewhere it stays in the chat bar",
      default = Shown::Bar
   )]
   shown: Shown,
}

/// Puts Preview where the user wants it, and in the chat bar where the client
/// has no place for it in the `+` menu.
fn show(shown: Shown) -> Result<(), String> {
   drop(BUTTON.take());
   drop(ROW.take());
   let in_menu = shown != Shown::Bar
      && add_attach_action(0, &MenuAction {
         row:         Row {
            label:  "Preview message".to_owned(),
            // Menus draw Discord's own icons only.
            icon:   Some(Icon::Mana("Eye".to_owned())),
            danger: false,
         },
         priority:    0,
         conditional: false,
         children:    Vec::new(),
      })
      .map(|row| ROW.set(Some(row)))
      .is_ok();
   if in_menu && shown == Shown::Menu {
      return Ok(());
   }
   let button = Node::create(
      0,
      &Component::Button(Button {
         label:    "Preview message".to_owned(),
         icon:     Some(Icon::Svg(GLYPH.to_owned())),
         style:    ButtonStyle::Icon,
         active:   false,
         disabled: false,
      }),
   )?;
   let mounted = mount(Slot::ComposerActions.name(), &button)
      .map_err(|err| format!("no composer button: {}", err.name()))?;
   BUTTON.set(Some((button, mounted)));
   Ok(())
}

struct PreviewMessage;

#[sunbird_sdk::plugin(
   grants: [messages],
   settings: Options,
   description: "Adds a button that shows how the message you are typing will look, as your other plugins would send it",
   version: "1.1.0",
   min_sunbird: "2026.12.30.2051",
   author: "DarkPhilosophy",
)]
impl Plugin for PreviewMessage {
   async fn init() -> Result<(), String> {
      show(Options::load().shown)
   }

   async fn setting_changed(_key: OptionsKey, options: Options) {
      if let Err(why) = show(options.shown) {
         toast(&why);
      }
   }

   async fn menu_action(_tag: u32, _child: Option<u32>, _target: MenuTarget, channel: u64) {
      // Two message boxes on screen are a channel's and its thread's, in one
      // server.
      preview(Place {
         channel: Some(channel),
         ..current_place()
      })
      .await;
   }

   async fn ui_event(_tag: u32, event: Event, place: Place) {
      if !matches!(event, Event::Press) {
         return;
      }
      preview(place).await;
   }
}
