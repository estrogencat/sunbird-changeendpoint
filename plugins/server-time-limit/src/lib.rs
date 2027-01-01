//! Daily time limits for servers, a port of Lumince's ServerTimeLimit for
//! Vencord. Time counts while a limited server is open. Once its time is used
//! up the server is blocked until local midnight: opening it goes to Direct
//! Messages instead, with a notice. Limits can be added or tightened from the
//! server's menu, and raising or removing them and extra time go through the
//! options.

mod clock;

use std::{
   cell::{
      Cell,
      RefCell,
   },
   collections::BTreeMap,
};

use exports::sunbird::plugin::{
   gateway_send_handler::Verdict as SendVerdict,
   ui_handler::Event,
};
use sunbird::plugin::{
   gateway_send::{
      SendHook,
      intercept,
   },
   host::{
      defer,
      local_offset,
      now,
      running_on,
      sleep,
   },
   json::Value as Json,
   log::{
      Level,
      write,
   },
   settings::{
      self,
      Kind,
      Spec,
      SwitchSpec,
      Value,
   },
   storage,
   stores::{
      self,
      sql,
   },
   types::{
      Icon,
      Place,
      Platform,
   },
   ui::{
      Action,
      Align,
      Button,
      ButtonStyle,
      Choice,
      Component,
      Dialog,
      DialogSize,
      Input,
      InputStyle,
      MenuAction,
      MenuTarget,
      Mounted,
      Node,
      Space,
      Stack,
      Text,
      TextStyle,
      UiError,
      add_menu_action,
      choose,
      current_place,
      mount,
      open_dialog,
      open_url,
      toast,
   },
};
use sunbird_sdk::{
   SendOp,
   Slot,
};

use crate::clock::DAY_MS;

const CONFIG: &str = "config";
const USAGE: &str = "usage";

/// Settings page keys.
const SHOW_TIMER: &str = "show_timer";
const PAUSE_AWAY: &str = "pause_away";
const OPTIONS: &str = "options";

/// What stands in for the servers' cards when there are none.
const EMPTY: &str = "No limits yet. Add one from Time limit in a server's menu.";
/// On phones the open server can also be added from settings.
const EMPTY_PHONE: &str = "No limits yet. Open a server, then come back here to add one.";

/// Limits the server menu offers, in minutes a day.
const PRESETS: [u64; 4] = [15, 30, 60, 120];
/// The minutes a day a server just added starts with.
const NEW_LIMIT: u64 = 30;
/// Seconds counted between saves.
const SAVE_EVERY: u32 = 15;
/// The red cross beside a server that takes it off the list.
const CROSS: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#f23f42" d="M17.3 5.3a1 1 0 1 1 1.4 1.4L13.42 12l5.3 5.3a1 1 0 0 1-1.42 1.4L12 13.42l-5.3 5.3a1 1 0 0 1-1.4-1.42L10.58 12l-5.3-5.3a1 1 0 0 1 1.42-1.4L12 10.58l5.3-5.3Z"/></svg>"##;
/// How long a dismissed block notice stays away while the server is still
/// open, so there is time to leave it.
const GRACE_MS: u64 = 5000;
/// How often the open server is looked at while one is blocked, so opening it
/// goes back out right away. Phones take longer to look, so they keep to once a
/// second.
const WATCH_MS: u64 = 200;
/// A gap between ticks longer than this is sleep or a stall, and isn't counted.
const LONGEST_TICK_MS: u64 = 5000;

/// Node tags. Each server row of the settings takes `ROWS + 4 * id` and the
/// three after it.
mod tag {
   pub const TIMER: u32 = 1;
   pub const MENU: u32 = 2;
   pub const LOOP: u32 = 3;
   pub const NOTICE: u32 = 4;
   pub const OPTIONS: u32 = 20;
   pub const CANCEL: u32 = 21;
   pub const SAVE: u32 = 22;
   pub const MESSAGE: u32 = 23;
   pub const ADD_OPEN: u32 = 30;
   pub const ROWS: u32 = 100;
}

#[derive(Clone, Default, sunbird_sdk::FromJson, sunbird_sdk::ToJson)]
struct Config {
   /// Server id to minutes a day.
   #[json(default)]
   limits:  BTreeMap<String, u64>,
   /// A note to yourself on the block notice.
   #[json(default)]
   message: String,
}

impl Config {
   fn limit(&self, guild: u64) -> Option<u64> {
      self.limits.get(&guild.to_string()).copied()
   }
}

#[derive(Clone, Default, sunbird_sdk::FromJson, sunbird_sdk::ToJson)]
struct Usage {
   /// The local day this counts, `YYYY-MM-DD`.
   day:   String,
   /// Keep the last AFK transition across a plugin reload.
   #[json(default)]
   away:  bool,
   /// Server id to seconds spent today.
   #[json(default)]
   used:  BTreeMap<String, u64>,
   /// Server id to extra seconds granted today.
   #[json(default)]
   bonus: BTreeMap<String, u64>,
}

/// One server in the settings.
struct Row {
   /// Its tags start at `ROWS + 4 * id`.
   id:    u32,
   guild: u64,
   card:  Node,
   /// The limit it was listed with, which the server's menu may tighten while
   /// the settings are open.
   saved: Option<u64>,
   limit: String,
   extra: String,
}

/// The settings while they are open, with what has been typed so far.
struct Edit {
   _dialog:  Mounted,
   error:    Node,
   /// The servers' cards, and what stands in for them when there are none.
   cards:    Node,
   empty:    Node,
   rows:     Vec<Row>,
   next_row: u32,
   /// Servers taken off the list, whose limits go when it's saved.
   removed:  Vec<u64>,
   /// The open server and its name, when settings can add it.
   open:     Option<(u64, String)>,
   message:  String,
}

impl Edit {
   /// Lists `guild` with `limit`, or a new one, and what it used today.
   fn add_row(
      &mut self,
      guild: u64,
      name: &str,
      limit: Option<u64>,
      status: String,
   ) -> Result<(), UiError> {
      let id = self.next_row;
      let base = tag::ROWS + 4 * id;
      let card = Node::create(base + 3, &column())?;
      let title = Node::create(base + 3, &row())?;
      // Phones have no server icon to draw.
      if let Ok(icon) = Node::create_server_icon(base + 3, guild, 24) {
         title.insert(&icon, None);
      }
      title.insert(
         &Node::create(base + 3, &text(name.to_owned(), TextStyle::Heading))?,
         None,
      );
      title.insert(
         &Node::create(
            base + 2,
            &Component::Button(Button {
               label:    "Remove".to_owned(),
               icon:     Some(Icon::Svg(CROSS.to_owned())),
               style:    ButtonStyle::Icon,
               active:   false,
               disabled: false,
            }),
         )?,
         None,
      );
      card.insert(&title, None);
      card.insert(
         &Node::create(base + 3, &text(status, TextStyle::Muted))?,
         None,
      );
      let initial = limit.unwrap_or(NEW_LIMIT).to_string();
      card.insert(
         &labeled(
            "Minutes a day",
            &Node::create(base, &input(&initial, "Minutes"))?,
         )?,
         None,
      );
      if limit.is_some() {
         card.insert(
            &labeled(
               "Add today (minutes)",
               &Node::create(base + 1, &input("", "0"))?,
            )?,
            None,
         );
      }
      if self.rows.is_empty() {
         self.cards.remove(&self.empty);
      }
      self.cards.insert(&card, None);
      self.next_row += 1;
      self.rows.push(Row {
         id,
         guild,
         card,
         saved: limit,
         limit: initial,
         extra: String::new(),
      });
      Ok(())
   }

   fn add_open(&mut self) {
      let Some((guild, name)) = self.open.clone() else {
         return;
      };
      if self.rows.iter().any(|row| row.guild == guild) {
         return;
      }
      if let Err(err) = self.add_row(guild, &name, None, "New limit".to_owned()) {
         write(Level::Warn, &format!("adding a server: {}", err.name()));
      }
   }

   fn remove_row(&mut self, id: u32) {
      let Some(at) = self.rows.iter().position(|row| row.id == id) else {
         return;
      };
      let row = self.rows.remove(at);
      self.cards.remove(&row.card);
      self.removed.push(row.guild);
      if self.rows.is_empty() {
         self.cards.insert(&self.empty, None);
      }
   }
}

#[derive(Default)]
struct State {
   config:     Config,
   usage:      Usage,
   /// When the last tick ran, and the milliseconds counted toward the next
   /// second.
   last:       u64,
   carry:      u64,
   unsaved:    u32,
   /// The time left button and the seconds it shows.
   timer:      Option<(Node, Mounted, u64)>,
   /// The server list refused the button, so it isn't asked again.
   no_timer:   bool,
   menu:       Option<Action>,
   hook:       Option<SendHook>,
   /// The server open at the last tick.
   inside:     Option<u64>,
   /// Only send one deep link per visit, even if the host stays put.
   redirected: bool,
   /// A block notice is up, or was closed at this time.
   noticing:   bool,
   dismissed:  u64,
   edit:       Option<Edit>,
}

thread_local! {
   static STATE: RefCell<State> = RefCell::default();
   static STARTED: Cell<bool> = const { Cell::new(false) };
   /// The settings are being put together, so a second press opens no others.
   static OPENING: Cell<bool> = const { Cell::new(false) };
}

// Day and usage.

/// The local day `at` falls in, as days since 1970-01-01.
fn local_day(at: u64) -> i64 {
   let offset = i64::from(local_offset(at).unwrap_or(0)) * 1000;
   (i64::try_from(at).unwrap_or(0) + offset).div_euclid(DAY_MS)
}

fn today() -> String {
   clock::date(local_day(now()))
}

fn remaining(state: &State, guild: u64) -> Option<u64> {
   let limit = state.config.limit(guild)?;
   let key = guild.to_string();
   let allowed = limit
      .saturating_mul(60)
      .saturating_add(state.usage.bonus.get(&key).copied().unwrap_or(0));
   let used = state.usage.used.get(&key).copied().unwrap_or(0);
   Some(allowed.saturating_sub(used))
}

fn blocked(state: &State, guild: u64) -> bool {
   remaining(state, guild) == Some(0)
}

fn any_blocked(state: &State) -> bool {
   state
      .config
      .limits
      .keys()
      .filter_map(|key| key.parse().ok())
      .any(|guild| blocked(state, guild))
}

/// Starts a fresh day's usage once the date changes. True when it did.
fn roll_day(state: &mut State) -> bool {
   let day = today();
   if state.usage.day == day {
      return false;
   }
   state.usage = Usage {
      day,
      away: state.usage.away,
      ..Usage::default()
   };
   // Yesterday's last second isn't today's.
   state.last = now();
   state.carry = 0;
   true
}

/// Whether the host took `json`. An error can also be about an earlier write
/// that failed, and then the new value is kept and written with it.
fn store(key: &str, json: &str) -> bool {
   storage::set(key, json)
      .inspect_err(|err| write(Level::Warn, &format!("saving the {key}: {}", err.name())))
      .is_ok()
      || storage::get(key).as_deref() == Some(json)
}

fn save_config(config: &Config) -> bool {
   store(CONFIG, &config.to_json())
}

fn save_usage(usage: &Usage) -> bool {
   store(USAGE, &usage.to_json())
}

fn switch(key: &str, default: bool) -> bool {
   match settings::get(key) {
      Value::Switch(on) => on,
      _ => default,
   }
}

// Discord's cache.

async fn guild_name(guild: u64) -> String {
   const NAME: &str = "SELECT coalesce(json_extract(CAST(v AS TEXT), '$.properties.name'), \
                       json_extract(CAST(v AS TEXT), '$.name')) FROM guilds WHERE k = ?";
   let name = sql(NAME.to_owned(), vec![format!("{guild:020}")])
      .await
      .inspect_err(|err| write(Level::Debug, &format!("reading the cache: {err}")))
      .ok()
      .and_then(|rows| rows.rows.into_iter().next()?.into_iter().next());
   match name {
      Some(stores::Cell::Text(name)) if !name.is_empty() => name,
      _ => "This server".to_owned(),
   }
}

// The time left button.

/// Seconds left at which the button turns red, as the Vencord timer does.
const LAST_MINUTE: u64 = 60;

/// Shows the time left on `guild` under Home, or takes the button down.
fn show_timer(state: &mut State, guild: Option<u64>) {
   let left = guild
      .filter(|_| switch(SHOW_TIMER, true))
      .and_then(|guild| remaining(state, guild));
   let Some(left) = left else {
      state.timer = None;
      return;
   };
   if state.no_timer
      || state
         .timer
         .as_ref()
         .is_some_and(|(_, _, shown)| *shown == left)
   {
      return;
   }
   let label = if left == 0 {
      "Blocked today".to_owned()
   } else {
      format!("{} left", clock::clock(left))
   };
   let style = if left <= LAST_MINUTE {
      ButtonStyle::Danger
   } else {
      ButtonStyle::Secondary
   };
   let timer = button(&label, style);
   if let Some((node, _, shown)) = &mut state.timer {
      if node.update(&timer).is_ok() {
         *shown = left;
      }
      return;
   }
   let mounted = Node::create(tag::TIMER, &timer)
      .and_then(|node| mount(Slot::ServerList.name(), &node).map(|mounted| (node, mounted, left)));
   match mounted {
      Ok(timer) => state.timer = Some(timer),
      Err(err) => {
         // Phones have no server list button.
         state.no_timer = true;
         if !matches!(err, UiError::NotOnThisPlatform) {
            write(Level::Info, &format!("no time left button: {}", err.name()));
         }
      },
   }
}

// Counting.

/// What a tick found.
enum Tick {
   Nothing,
   Warn(&'static str),
   /// The open server just ran out, or is open while blocked.
   Block(u64),
}

fn tick(state: &mut State, place: &Place) -> Tick {
   let at = now();
   let mut elapsed = at.saturating_sub(state.last);
   state.last = at;
   if roll_day(state) {
      elapsed = 0;
      state.unsaved = 0;
      save_usage(&state.usage);
   }

   let guild = place.guild;
   if state.inside != guild {
      // Opened just now, so a blocked one is left without a wait.
      state.inside = guild;
      state.redirected = false;
      // What the server before it was open for isn't this one's.
      state.carry = 0;
      elapsed = 0;
      if state.unsaved > 0 && save_usage(&state.usage) {
         state.unsaved = 0;
      }
   }
   show_timer(state, guild);
   let Some(guild) = guild.filter(|&guild| state.config.limit(guild).is_some()) else {
      state.carry = 0;
      return Tick::Nothing;
   };
   if blocked(state, guild) {
      return Tick::Block(guild);
   }
   state.redirected = false;
   if state.usage.away && switch(PAUSE_AWAY, true) {
      state.carry = 0;
      return Tick::Nothing;
   }
   if elapsed > LONGEST_TICK_MS {
      return Tick::Nothing;
   }

   state.carry += elapsed;
   let seconds = state.carry / 1000;
   state.carry %= 1000;
   if seconds == 0 {
      return Tick::Nothing;
   }
   let before = remaining(state, guild).unwrap_or(0);
   *state.usage.used.entry(guild.to_string()).or_default() += seconds;
   let after = remaining(state, guild).unwrap_or(0);
   show_timer(state, Some(guild));

   state.unsaved += u32::try_from(seconds).unwrap_or(SAVE_EVERY);
   if (after == 0 || state.unsaved >= SAVE_EVERY) && save_usage(&state.usage) {
      state.unsaved = 0;
   }
   if after == 0 {
      Tick::Block(guild)
   } else if before > 60 && after <= 60 {
      Tick::Warn("1 minute left on this server today")
   } else if before > 300 && after <= 300 {
      Tick::Warn("5 minutes left on this server today")
   } else {
      Tick::Nothing
   }
}

/// The block notice, which comes back a few seconds after it is closed for as
/// long as the server stays open.
async fn notice(guild: u64) {
   let show = STATE.with_borrow_mut(|state| {
      let due = !state.noticing && now().saturating_sub(state.dismissed) >= GRACE_MS;
      state.noticing |= due;
      due
   });
   if !show {
      return;
   }
   let name = guild_name(guild).await;
   // Extra time may have been added meanwhile.
   let still = STATE.with_borrow_mut(|state| {
      state.noticing = blocked(state, guild);
      state.noticing
   });
   if !still {
      return;
   }
   let (limit, note) = STATE.with_borrow(|state| {
      (
         state.config.limit(guild).unwrap_or(0),
         state.config.message.trim().to_owned(),
      )
   });
   let unblocks = clock::weekday(local_day(now()) + 1);
   let mut text = format!(
      "You've used all {} of your daily limit for this server. It unblocks at midnight \
       ({unblocks}).",
      clock::minutes(limit)
   );
   if !note.is_empty() {
      text.push_str("\n\nA message from yourself:\n");
      text.push_str(&note);
   }
   let ok = Choice {
      label:  "OK".to_owned(),
      icon:   None,
      danger: false,
   };
   choose(
      Some(format!("{name} is blocked for today")),
      Some(text),
      vec![ok],
   )
   .await;

   STATE.with_borrow_mut(|state| {
      state.noticing = false;
      state.dismissed = now();
   });
}

async fn run() {
   STATE.with_borrow_mut(|state| state.last = now());
   let phone = matches!(running_on(), Platform::Android | Platform::Ios);
   loop {
      let place = current_place();
      match STATE.with_borrow_mut(|state| tick(state, &place)) {
         Tick::Nothing => {},
         Tick::Warn(text) => toast(text),
         // On its own, so time on other servers counts while it is up.
         Tick::Block(guild) => {
            if !STATE.with_borrow_mut(|state| std::mem::replace(&mut state.redirected, true))
               && let Err(err) = open_url("discord://-/channels/@me")
            {
               write(
                  Level::Info,
                  &format!("can't leave the server: {}", err.name()),
               );
            }
            if !STATE.with_borrow(|state| state.noticing) {
               defer(tag::NOTICE, guild);
            }
         },
      }
      let watching = !phone && STATE.with_borrow(any_blocked);
      let every = if watching { WATCH_MS } else { 1000 };
      let wait = every - now() % every;
      sleep(u32::try_from(wait).unwrap_or(1000).max(50)).await;
   }
}

// Nodes.

fn text(value: String, style: TextStyle) -> Component {
   Component::Text(Text {
      value,
      style,
      color: None,
   })
}

fn column() -> Component {
   Component::Column(Stack {
      gap:   Space::Sm,
      align: Align::Stretch,
      wrap:  false,
   })
}

fn row() -> Component {
   Component::Row(Stack {
      gap:   Space::Sm,
      align: Align::Center,
      wrap:  true,
   })
}

fn button(label: &str, style: ButtonStyle) -> Component {
   Component::Button(Button {
      label: label.to_owned(),
      icon: None,
      style,
      active: false,
      disabled: false,
   })
}

fn input(initial: &str, placeholder: &str) -> Component {
   Component::Input(Input {
      initial:     initial.to_owned(),
      placeholder: placeholder.to_owned(),
      style:       InputStyle::Plain,
      multiline:   false,
   })
}

// The settings.

async fn open_options() {
   if STATE.with_borrow(|state| state.edit.is_some()) || OPENING.replace(true) {
      return;
   }
   load_options().await;
   OPENING.set(false);
}

async fn load_options() {
   let limits: Vec<(u64, u64)> = STATE.with_borrow(|state| {
      state
         .config
         .limits
         .iter()
         .filter_map(|(guild, &limit)| Some((guild.parse().ok()?, limit)))
         .collect()
   });
   let mut listed = Vec::with_capacity(limits.len());
   for (guild, limit) in limits {
      listed.push((guild, guild_name(guild).await, limit));
   }
   let open = match current_place().guild {
      Some(open)
         if matches!(running_on(), Platform::Android | Platform::Ios)
            || STATE.with_borrow(|state| state.menu.is_none()) =>
      {
         Some((open, guild_name(open).await))
      },
      _ => None,
   };
   if let Err(err) = build_options(listed, open) {
      write(
         Level::Warn,
         &format!("opening the settings: {}", err.name()),
      );
   }
}

fn used_today(state: &State, guild: u64) -> String {
   let spent = state
      .usage
      .used
      .get(&guild.to_string())
      .copied()
      .unwrap_or(0);
   match remaining(state, guild) {
      Some(0) => format!("Used {} today, blocked", clock::short(spent)),
      Some(left) => {
         format!(
            "Used {} today, {} left",
            clock::short(spent),
            clock::short(left)
         )
      },
      None => "New limit".to_owned(),
   }
}

fn heading(root: &Node, title: &str) -> Result<(), UiError> {
   root.insert(
      &Node::create(tag::OPTIONS, &text(title.to_owned(), TextStyle::Label))?,
      None,
   );
   Ok(())
}

fn labeled(label: &str, field: &Node) -> Result<Node, UiError> {
   let line = Node::create(tag::OPTIONS, &row())?;
   line.insert(
      &Node::create(tag::OPTIONS, &text(label.to_owned(), TextStyle::Body))?,
      None,
   );
   line.insert(field, None);
   Ok(line)
}

/// Opens the settings with `listed`'s servers, their names and limits, and
/// `open` to add.
fn build_options(
   listed: Vec<(u64, String, u64)>,
   open: Option<(u64, String)>,
) -> Result<(), UiError> {
   let message = STATE.with_borrow(|state| state.config.message.clone());
   let root = Node::create(tag::OPTIONS, &column())?;

   heading(&root, "Server limits")?;
   let cards = Node::create(tag::OPTIONS, &column())?;
   root.insert(&cards, None);
   let empty = if STATE.with_borrow(|state| state.menu.is_some()) {
      EMPTY
   } else {
      EMPTY_PHONE
   };
   let empty = Node::create(tag::OPTIONS, &text(empty.to_owned(), TextStyle::Muted))?;
   cards.insert(&empty, None);
   if let Some((_, name)) = &open {
      let label = format!("Add {name}");
      root.insert(
         &Node::create(tag::ADD_OPEN, &button(&label, ButtonStyle::Secondary))?,
         None,
      );
   }
   heading(&root, "Block notice")?;
   root.insert(
      &Node::create(
         tag::MESSAGE,
         &input(
            &message,
            "A message to yourself, shown when a server is blocked",
         ),
      )?,
      None,
   );
   let error = Node::create(tag::OPTIONS, &text(String::new(), TextStyle::Muted))?;
   root.insert(&error, None);

   let footer = Node::create(tag::OPTIONS, &row())?;
   for (tag, label, style) in [
      (tag::CANCEL, "Cancel", ButtonStyle::Secondary),
      (tag::SAVE, "Save", ButtonStyle::Primary),
   ] {
      footer.insert(&Node::create(tag, &button(label, style))?, None);
   }
   let dialog = open_dialog(
      &Dialog {
         title:    "Server Time Limit settings".to_owned(),
         subtitle: Some("Limits reset at midnight".to_owned()),
         size:     DialogSize::Large,
      },
      &root,
      Some(&footer),
   )?;
   let mut edit = Edit {
      _dialog: dialog,
      error,
      cards,
      empty,
      rows: Vec::new(),
      next_row: 0,
      removed: Vec::new(),
      open,
      message,
   };
   for (guild, name, limit) in listed {
      let status = STATE.with_borrow(|state| used_today(state, guild));
      edit.add_row(guild, &name, Some(limit), status)?;
   }
   STATE.with_borrow_mut(|state| state.edit = Some(edit));
   Ok(())
}

fn validate(edit: &Edit) -> Option<&'static str> {
   for row in &edit.rows {
      let limit = row.limit.trim();
      if limit.is_empty() {
         return Some("Type minutes a day for each server, or remove it with the red X.");
      }
      if !limit
         .parse::<u64>()
         .is_ok_and(|minutes| (1..=1440).contains(&minutes))
      {
         return Some("Daily limits must be between 1 and 1440 minutes.");
      }
      let extra = row.extra.trim();
      if !extra.is_empty()
         && !extra
            .parse::<u64>()
            .is_ok_and(|minutes| (1..=600).contains(&minutes))
      {
         return Some("Extra time must be between 1 and 600 minutes.");
      }
   }
   None
}

/// Saves the settings and closes them, or says why it can't. Whether they were
/// saved.
fn save_options(state: &mut State) -> bool {
   let Some(edit) = &state.edit else {
      return false;
   };
   if let Some(problem) = validate(edit) {
      let _ = edit
         .error
         .update(&text(problem.to_owned(), TextStyle::Muted));
      toast(&format!("Not saved: {problem}"));
      return false;
   }
   let mut config = state.config.clone();
   for guild in &edit.removed {
      config.limits.remove(&guild.to_string());
   }
   for row in &edit.rows {
      if let Ok(limit) = row.limit.trim().parse::<u64>()
         && row.saved != Some(limit)
      {
         config.limits.insert(row.guild.to_string(), limit);
      }
   }
   config.message.clone_from(&edit.message);
   let extras = edit
      .rows
      .iter()
      .filter_map(|row| Some((row.guild.to_string(), row.extra.trim().parse::<u64>().ok()?)))
      .collect::<Vec<_>>();
   // Midnight may have passed since the last tick, and extra time is today's.
   roll_day(state);
   let mut usage = state.usage.clone();
   for (key, extra) in extras {
      let bonus = usage.bonus.entry(key).or_default();
      *bonus = bonus.saturating_add(extra * 60);
   }
   // What wasn't saved stays typed in, and extra time counts only once it is.
   let saved = save_config(&config) && {
      state.config = config;
      save_usage(&usage)
   };
   if !saved {
      toast("The settings couldn't be saved");
      return false;
   }
   state.usage = usage;
   state.edit = None;
   true
}

/// The id of the settings row `tag` is in, and which of its fields it is.
fn row_field(tag: u32) -> Option<(u32, u32)> {
   let offset = tag.checked_sub(tag::ROWS)?;
   Some((offset / 4, offset % 4))
}

// The server menu.

fn preset_label(minutes: u64) -> String {
   format!("{} a day", clock::minutes(minutes))
}

fn menu_rows(limit: Option<u64>) -> Vec<Choice> {
   let mut rows: Vec<Choice> = PRESETS
      .iter()
      .map(|&minutes| {
         let label = match limit {
            Some(current) if current == minutes => format!("✓ {}", preset_label(minutes)),
            Some(current) if minutes > current => {
               format!("{} (raise in the settings)", preset_label(minutes))
            },
            _ => preset_label(minutes),
         };
         Choice {
            label,
            icon: None,
            danger: false,
         }
      })
      .collect();
   rows.push(Choice {
      label:  "Settings…".to_owned(),
      icon:   None,
      danger: false,
   });
   rows
}

struct ServerTimeLimit;

#[sunbird_sdk::plugin(
   grants: [gateway, gateway_send],
   description: "Sets daily time limits for servers. Once a server's time is used up, it's blocked until midnight",
   version: "1.0.0",
   author: "Lumince",
   enabled: false,
)]
impl Plugin for ServerTimeLimit {
   async fn init() -> Result<(), String> {
      settings::define(&[
         Spec {
            key:         SHOW_TIMER.to_owned(),
            title:       "Time left button".to_owned(),
            description: Some(
               "Shows the time left on the open server under Home in the server list (Desktop)"
                  .to_owned(),
            ),
            kind:        Kind::Switch(SwitchSpec {
               default: true,
               holds:   None,
            }),
         },
         Spec {
            key:         PAUSE_AWAY.to_owned(),
            title:       "Pause while away".to_owned(),
            description: Some(
               "Stops counting once Discord marks you away after a while without input (Desktop)"
                  .to_owned(),
            ),
            kind:        Kind::Switch(SwitchSpec {
               default: true,
               holds:   None,
            }),
         },
         Spec {
            key:         OPTIONS.to_owned(),
            // A two-line description is a heading and its text, and leaves the
            // title for the button.
            title:       "Open".to_owned(),
            description: Some(
               "Settings\nChange limits, extra time and the block notice".to_owned(),
            ),
            kind:        Kind::Button(None),
         },
      ]);

      let config = storage::get(CONFIG);
      // Nothing saved yet and a failed read look the same, but only after a
      // failed one is a write refused. Going on without the limits would save
      // over them later.
      if config.is_none() && !save_config(&Config::default()) {
         return Err("the saved limits couldn't be read".to_owned());
      }
      let config = match config {
         Some(text) => Config::parse(&text).ok_or("invalid saved server limits")?,
         None => Config::default(),
      };
      let usage = storage::get(USAGE)
         .map(|text| Usage::parse(&text).ok_or("invalid saved server usage"))
         .transpose()?
         .filter(|usage| usage.day == today())
         .unwrap_or_else(|| {
            Usage {
               day: today(),
               ..Usage::default()
            }
         });

      let menu = MenuAction {
         row:         Choice {
            label:  "Time limit".to_owned(),
            icon:   None,
            danger: false,
         },
         priority:    0,
         conditional: false,
         children:    menu_rows(None),
      };
      let menu = match add_menu_action(tag::MENU, MenuTarget::Guild, &menu) {
         Ok(action) => Some(action),
         Err(UiError::NotOnThisPlatform) => None,
         Err(err) => {
            write(Level::Info, &format!("no server menu row: {}", err.name()));
            None
         },
      };
      // Discord tells the gateway when you go away, which pauses counting.
      let hook = intercept(tag::LOOP, SendOp::PresenceUpdate.op()).ok();

      STATE.with_borrow_mut(|state| {
         state.config = config;
         state.usage = usage;
         state.menu = menu;
         state.hook = hook;
      });
      if !STARTED.replace(true) {
         defer(tag::LOOP, 0);
      }
      Ok(())
   }

   async fn deferred(tag: u32, id: u64) {
      match tag {
         tag::LOOP => run().await,
         tag::NOTICE => notice(id).await,
         _ => {},
      }
   }

   fn gateway_send(_tag: u32, _op: u32, d: String) -> SendVerdict {
      // Only `afk` is read. The frame goes out as it came.
      if let Some(afk) = Json::parse(&d)
         .and_then(|json| json.get("afk"))
         .and_then(|afk| afk.boolean())
      {
         STATE.with_borrow_mut(|state| {
            // The second in which it changes counts for neither.
            if std::mem::replace(&mut state.usage.away, afk) != afk {
               state.last = now();
               state.carry = 0;
               if save_usage(&state.usage) {
                  state.unsaved = 0;
               }
            }
         });
      }
      SendVerdict::Keep
   }

   async fn setting_pressed(key: String) {
      if key == OPTIONS {
         open_options().await;
      }
   }

   fn menu_children(_tag: u32, _target: MenuTarget, id: u64) -> Vec<Choice> {
      menu_rows(STATE.with_borrow(|state| state.config.limit(id)))
   }

   async fn menu_action(_tag: u32, child: Option<u32>, _target: MenuTarget, id: u64) {
      let Some(child) = child.and_then(|child| usize::try_from(child).ok()) else {
         return;
      };
      let Some(&minutes) = PRESETS.get(child) else {
         open_options().await;
         return;
      };
      // Limits can be added or tightened here. Loosening them takes the options,
      // so that isn't one stray click.
      let set = STATE.with_borrow_mut(|state| {
         if state
            .config
            .limit(id)
            .is_some_and(|current| minutes > current)
         {
            return None;
         }
         let mut config = state.config.clone();
         config.limits.insert(id.to_string(), minutes);
         let saved = save_config(&config);
         if saved {
            state.config = config;
         }
         Some(saved)
      });
      match set {
         Some(true) => toast(&format!("Limited to {}", preset_label(minutes))),
         Some(false) => toast("The limit couldn't be saved"),
         None => toast("Raise or remove limits in the Server Time Limit settings"),
      }
   }

   async fn ui_event(tag: u32, event: Event, _place: Place) {
      match (tag, event) {
         (tag::TIMER, Event::Press) => open_options().await,

         (tag::CANCEL, Event::Press) => {
            STATE.with_borrow_mut(|state| state.edit = None);
         },
         // Closing it any other way saves what was changed.
         (tag::OPTIONS, Event::Dismissed) => {
            let changed = STATE.with_borrow_mut(|state| {
               let before = (state.config.to_json(), state.usage.to_json());
               let saved = save_options(state);
               state.edit = None;
               saved && before != (state.config.to_json(), state.usage.to_json())
            });
            if changed {
               toast("Settings saved");
            }
         },
         (tag::SAVE, Event::Press) => {
            if STATE.with_borrow_mut(save_options) {
               toast("Settings saved");
            }
         },

         (tag, event) => {
            STATE.with_borrow_mut(|state| {
               let Some(edit) = &mut state.edit else {
                  return;
               };
               match (tag, event) {
                  (tag::MESSAGE, Event::Input(text)) => edit.message = text,
                  (tag::ADD_OPEN, Event::Press) => edit.add_open(),
                  (tag, event) => {
                     let Some((id, field)) = row_field(tag) else {
                        return;
                     };
                     if matches!((field, &event), (2, Event::Press)) {
                        edit.remove_row(id);
                        return;
                     }
                     let Some(row) = edit.rows.iter_mut().find(|row| row.id == id) else {
                        return;
                     };
                     match (field, event) {
                        (0, Event::Input(text)) => row.limit = text,
                        (1, Event::Input(text)) => row.extra = text,
                        _ => {},
                     }
                  },
               }
            });
         },
      }
   }
}
