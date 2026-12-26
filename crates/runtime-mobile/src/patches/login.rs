//! The server picker on the log in page, above Discord's own button, and the
//! switch that has the page take a bot's token. For Fluxer it says how to log
//! in there, which happens in the browser.

use std::{
   sync::{
      Arc,
      OnceLock,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
   thread,
   time::Duration,
};

use phoenix_spacebar::{
   bots,
   fluxer,
   servers,
};
use phoenix_ui_mobile::{
   Prop,
   ViewKind,
   mirror::Mirror,
   prop,
};
use phoenix_wire::Value;

use crate::{
   patches::{
      Contribution,
      ContributionId,
      Draft,
      Handler,
      Place,
      menu::{
         self,
         MenuItem,
      },
      targets::{
         Placement,
         Target,
      },
      worker::{
         Job,
         queue,
      },
   },
   settings::theme::Color,
};

const FIELD_FILL: i64 = 0x0500_0000;
const FIELD_LINE: i64 = 0x6697_979F;
const ICON_SERVER: &str = "res://ic_mana_server";
const ICON_CHOSEN: &str = "res://ic_mana_checkmark_large";
const ICON_OPEN: &str = "res://ic_mana_chevron_small_down";

static PICKER: OnceLock<ContributionId> = OnceLock::new();
static BOT: OnceLock<ContributionId> = OnceLock::new();

/// Adds both, which show whenever the log in page is up.
pub fn start() {
   for id in [&PICKER, &BOT] {
      super::add(Contribution {
         id: *id.get_or_init(ContributionId::next),
         plugin: "Sunbird".to_owned(),
         target: Target::Login,
         label: String::new(),
         icon: None,
         tint: None,
         danger: false,
         priority: 0,
         conditional: false,
      });
   }
}

/// Above the frame that holds the log in button `id`.
pub fn place(mirror: &Mirror, id: i32) -> Option<Placement> {
   let frame = mirror.parent(id)?;
   Some(Placement {
      parent: mirror.parent(frame)?,
      before: Some(frame),
      place:  Place::Screen,
   })
}

const fn draft(kind: ViewKind, props: Vec<(Prop, Value)>, kids: Vec<Draft>) -> Draft {
   Draft {
      kind,
      props,
      kids,
      press: None,
      src: None,
   }
}

fn label(text: &str, color: Color, size: f64, weight: i32) -> Draft {
   draft(
      ViewKind::Text,
      vec![
         (Prop::TEXT, Value::Str(text.to_owned())),
         (Prop::COLOR, Value::I64(color.argb())),
         (Prop::FONT_SIZE, Value::F64(size)),
         (prop!("fontWeight"), Value::I32(weight)),
         (prop!("maxLines"), Value::I32(1)),
      ],
      Vec::new(),
   )
}

pub fn draw(contribution: ContributionId) -> Draft {
   if BOT.get() == Some(&contribution) {
      switch(contribution)
   } else {
      picker(contribution)
   }
}

/// A row that has the page take a bot's token, on servers with bots.
fn switch(contribution: ContributionId) -> Draft {
   if !bots::offered() {
      return draft(ViewKind::View, Vec::new(), Vec::new());
   }
   let on = bots::on();
   let mut lines = vec![label("Log in as a bot", Color::Text, 16.0, 400)];
   if on {
      let mut how = label(
         "Paste your bot's token as the email, and type anything as the password.",
         Color::Muted,
         14.0,
         400,
      );
      how.set(prop!("maxLines"), None);
      lines.push(how);
   }
   let text = draft(
      ViewKind::View,
      vec![
         (prop!("direction"), Value::Str("column".to_owned())),
         (prop!("flex"), Value::F64(1.0)),
         (Prop::GAP, Value::F64(4.0)),
      ],
      lines,
   );
   let mark = draft(
      ViewKind::Image,
      vec![
         (Prop::URI, Value::Str(ICON_CHOSEN.to_owned())),
         (prop!("width"), Value::F64(20.0)),
         (Prop::HEIGHT, Value::F64(20.0)),
         (Prop::TINT, Value::I64(Color::Text.argb())),
      ],
      Vec::new(),
   );
   let mut kids = vec![text];
   if on {
      kids.push(mark);
   }
   let mut row = draft(
      ViewKind::View,
      vec![
         (prop!("direction"), Value::Str("row".to_owned())),
         (prop!("width"), Value::Str("fill".to_owned())),
         (prop!("minHeight"), Value::F64(48.0)),
         (prop!("align"), Value::Str("center".to_owned())),
         (Prop::GAP, Value::F64(12.0)),
         (Prop::MARGIN, Value::Rect([0.0, 8.0, 0.0, 0.0])),
         (Prop::PADDING, Value::Rect([16.0, 10.0, 16.0, 10.0])),
         (prop!("background"), Value::I64(FIELD_FILL)),
         (Prop::RADIUS, Value::F64(12.0)),
         (prop!("borderColor"), Value::I64(FIELD_LINE)),
         (prop!("borderWidth"), Value::F64(1.0)),
         (prop!("role"), Value::Str("switch".to_owned())),
         (Prop::ACCESSIBILITY_CHECKED, Value::Bool(on)),
         (Prop::ACCESSIBILITY_LABEL, Value::Str("Log in as a bot".to_owned())),
         (Prop::ACCESSIBILITY_ID, Value::Str("sunbird.login-bot".to_owned())),
         (Prop::ON, Value::Arr(vec![Value::Str("press".to_owned())])),
      ],
      kids,
   );
   row.press = Some(Handler::Press {
      contribution,
      place: Place::Screen,
      piece: None,
      dismiss: false,
   });
   row
}

/// "Server" over a field with the chosen one, like the email's.
fn picker(contribution: ContributionId) -> Draft {
   let (choices, chosen) = servers::routes().login_choices();
   let name = choices
      .iter()
      .find(|(key, _)| *key == chosen)
      .map_or(chosen.as_str(), |(_, name)| name.as_str());
   let mut title = label("Server", Color::Muted, 14.0, 600);
   title.set(Prop::MARGIN, Some(Value::Rect([0.0, 0.0, 0.0, 8.0])));
   let mut shown = label(name, Color::Text, 16.0, 400);
   shown.set(prop!("flex"), Some(Value::F64(1.0)));
   let arrow = draft(
      ViewKind::Image,
      vec![
         (Prop::URI, Value::Str(ICON_OPEN.to_owned())),
         (prop!("width"), Value::F64(20.0)),
         (Prop::HEIGHT, Value::F64(20.0)),
         (Prop::TINT, Value::I64(Color::Muted.argb())),
      ],
      Vec::new(),
   );
   let mut field = draft(
      ViewKind::View,
      vec![
         (prop!("direction"), Value::Str("row".to_owned())),
         (prop!("width"), Value::Str("fill".to_owned())),
         (prop!("minHeight"), Value::F64(48.0)),
         (prop!("align"), Value::Str("center".to_owned())),
         (Prop::PADDING, Value::Rect([16.0, 10.0, 16.0, 10.0])),
         (prop!("background"), Value::I64(FIELD_FILL)),
         (Prop::RADIUS, Value::F64(12.0)),
         (prop!("borderColor"), Value::I64(FIELD_LINE)),
         (prop!("borderWidth"), Value::F64(1.0)),
         (prop!("role"), Value::Str("button".to_owned())),
         (Prop::ACCESSIBILITY_LABEL, Value::Str(format!("Server, {name}"))),
         (Prop::ACCESSIBILITY_ID, Value::Str("sunbird.login-server".to_owned())),
         (Prop::ON, Value::Arr(vec![Value::Str("press".to_owned())])),
      ],
      vec![shown, arrow],
   );
   field.press = Some(Handler::Press {
      contribution,
      place: Place::Screen,
      piece: None,
      dismiss: false,
   });
   let mut kids = vec![title, field];
   if fluxer::chosen() {
      kids.push(browser());
   }
   draft(
      ViewKind::View,
      vec![
         (prop!("direction"), Value::Str("column".to_owned())),
         (prop!("width"), Value::Str("fill".to_owned())),
         (Prop::MARGIN, Value::Rect([0.0, 16.0, 0.0, 0.0])),
      ],
      kids,
   )
}

/// How to log in to Fluxer, and the code of a sign-in that waits.
fn browser() -> Draft {
   let (title, text) = fluxer::code().map_or_else(
      || {
         (
            "Log in with your browser".to_owned(),
            "Leave both fields empty and press Log In. Fluxer's own page opens in your browser.",
         )
      },
      |code| {
         (
            format!("Your code is {code}"),
            "Check that your browser shows the same code, then sign in there and come back.",
         )
      },
   );
   let mut how = label(text, Color::Muted, 14.0, 400);
   how.set(prop!("maxLines"), None);
   draft(
      ViewKind::View,
      vec![
         (prop!("direction"), Value::Str("column".to_owned())),
         (prop!("width"), Value::Str("fill".to_owned())),
         (Prop::GAP, Value::F64(4.0)),
         (Prop::MARGIN, Value::Rect([0.0, 12.0, 0.0, 0.0])),
      ],
      vec![label(&title, Color::Text, 16.0, 600), how],
   )
}

/// Runs `waits`, which signs in to Fluxer, and meanwhile keeps the code on the
/// page up to date.
pub fn showing_code<T>(waits: impl FnOnce() -> T) -> T {
   /// Ends the watching even when `waits` panics.
   struct Done(Arc<AtomicBool>);
   impl Drop for Done {
      fn drop(&mut self) {
         self.0.store(true, Ordering::Release);
      }
   }

   let done = Done(Arc::default());
   let over = Arc::clone(&done.0);
   let started = thread::Builder::new().name("sunbird-login-code".to_owned()).spawn(move || {
      let mut shown = None;
      loop {
         let ends = over.load(Ordering::Acquire);
         let code = fluxer::code();
         if code != shown {
            shown = code;
            queue(Job::Refresh(Target::Login));
         }
         if ends {
            return;
         }
         thread::sleep(Duration::from_millis(250));
      }
   });
   if let Err(err) = started {
      log::warn!("login: the code can't be shown: {err}");
   }
   waits()
}

/// Opens the list of servers if `contribution` is the picker, or turns the
/// switch if it is that.
pub fn pressed(contribution: ContributionId) -> bool {
   if BOT.get() == Some(&contribution) {
      bots::set(!bots::on());
      queue(Job::Refresh(Target::Login));
      return true;
   }
   if PICKER.get() != Some(&contribution) {
      return false;
   }
   // The sheet is drawn by the worker this runs on, so it is waited for
   // elsewhere.
   thread::spawn(pick);
   true
}

fn pick() {
   let (choices, chosen) = servers::routes().login_choices();
   let items = choices
      .iter()
      .map(|(key, name)| {
         MenuItem {
            label:  name.clone(),
            icon:   Some(if *key == chosen { ICON_CHOSEN } else { ICON_SERVER }.to_owned()),
            danger: false,
         }
      })
      .collect();
   let picked = menu::show(Some("Log in to".to_owned()), None, items)
      .and_then(|index| usize::try_from(index).ok())
      .and_then(|index| choices.get(index));
   let Some((key, _)) = picked else {
      return;
   };
   if let Err(err) = servers::update(|config| config.login = Some(key.clone())) {
      log::warn!("servers: could not save the choice: {err}");
      let _ = crate::picker::toast("Couldn't save your choice");
   }
   queue(Job::Refresh(Target::Login));
}
