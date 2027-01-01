//! Changes your status while Discord shows you playing a game, and changes it
//! back after, a port of AutoDNDWhilePlaying for Vencord.
//!
//! The games come from the presence updates the client sends, so this sees what
//! Discord does, less what hides a game from it. Every signed-in account sends
//! its own and none says whose it is, so the status is read from the settings
//! of the account in front.

use std::cell::RefCell;

use exports::sunbird::plugin::gateway_send_handler::Verdict;
use sunbird::plugin::{
   discord_write::set_account_text,
   gateway_send::{
      SendHook,
      intercept,
   },
   host::{
      current_user,
      defer,
      now,
      sleep,
   },
   json::Value,
   log::{
      Level,
      write,
   },
   storage,
   stores::{
      Cell,
      sql,
   },
};
use sunbird_sdk::{
   SendOp,
   USER_SETTINGS,
   UserSettings,
};

/// The account's setting that holds the status.
const STATUS: &str = "status.status";
/// Where [`Saved`] is kept, for a Discord that closes during a game.
const BEFORE: &str = "before";
/// Discord's activity type for a game.
const PLAYING: i64 = 0;
/// What `deferred` is asked for: a game started or closed, or Discord started
/// with a status still to go back to.
const CHANGED: u32 = 0;
const LEFT_OVER: u32 = 1;
/// How long a game gets to be found after Discord starts.
const FIND_GAMES_MS: u32 = 60_000;
/// Discord writes its cache every 2.5 s or so (3.8 s at the 90th
/// percentile), so a read sooner than this after a change can still hold the
/// old status.
const CACHE_LAG_MS: u64 = 5_000;

/// The status a game sets.
#[derive(Clone, Copy, Default, PartialEq, Eq, sunbird_sdk::Choice)]
enum While {
   #[default]
   #[choice(value = "dnd", label = "Do Not Disturb")]
   Dnd,
   #[choice(value = "idle", label = "Idle")]
   Idle,
   #[choice(value = "invisible", label = "Invisible")]
   Invisible,
   #[choice(value = "online", label = "Online")]
   Online,
}

impl While {
   const fn name(self) -> &'static str {
      match self {
         Self::Dnd => "dnd",
         Self::Idle => "idle",
         Self::Invisible => "invisible",
         Self::Online => "online",
      }
   }
}

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "status",
      title = "Status while playing",
      description = "Your status goes back to what it was when the game closes",
      default = While::Dnd
   )]
   status:         While,
   #[setting(
      key = "keep-invisible",
      title = "Stay invisible",
      description = "Leaves your status alone when you are invisible as a game starts",
      default = true
   )]
   keep_invisible: bool,
   #[setting(
      key = "ignored",
      title = "Blacklist",
      description = "Games that don't change your status. One per line, by the name others see. \
                     Add your Custom RPC here if you use one. Case doesn't matter",
      default = "",
      multiline
   )]
   ignored:        String,
}

#[derive(Default)]
struct State {
   hook:       Option<SendHook>,
   /// Whether the last presence update had a game in it. None before the first
   /// one, and after a change that failed, so the next one tries again.
   playing:    Option<bool>,
   /// The status is being brought in line, and has to be `again` after.
   busy:       bool,
   again:      bool,
   written:    Option<Written>,
   /// Let a manual status change just before game exit reach the cache.
   restore_at: u64,
}

/// The last change of the status, which the cache may not hold yet.
struct Written {
   from: String,
   to:   String,
   at:   u64,
}

thread_local! {
   static STATE: RefCell<State> = RefCell::default();
}

/// Whether presence update `d` shows a game that counts.
fn plays(d: &str, ignored: &str) -> Option<bool> {
   let activities = Value::parse(d)?.get("activities")?.items();
   Some(activities.iter().any(|activity| {
      let name = activity
         .get("name")
         .and_then(|name| name.text())
         .unwrap_or_default()
         .trim()
         .to_lowercase();
      activity.get("type").and_then(|kind| kind.integer()) == Some(PLAYING)
         && !ignored
            .lines()
            .any(|line| line.trim().to_lowercase() == name)
   }))
}

/// What a game that started leaves for when it closes.
#[derive(sunbird_sdk::FromJson, sunbird_sdk::ToJson)]
struct Saved {
   account: u64,
   before:  String,
   /// The status the game set.
   set:     String,
}

impl Saved {
   fn load() -> Option<Self> {
      Self::parse(&storage::get(BEFORE)?)
   }
}

/// The status of the account in front.
async fn status() -> Result<String, String> {
   let rows = sql(USER_SETTINGS.to_owned(), Vec::new()).await?;
   let Some(Cell::Blob(proto)) = rows.rows.first().and_then(|row| row.first()) else {
      return Err("Discord's settings aren't in its cache".to_owned());
   };
   let cached = UserSettings::new(proto).status().unwrap_or("online");
   Ok(STATE.with_borrow(|state| {
      state
         .written
         .as_ref()
         .filter(|last| last.from == cached && now().saturating_sub(last.at) < CACHE_LAG_MS)
         .map_or(cached, |last| &last.to)
         .to_owned()
   }))
}

/// Changes the status of the account in front.
async fn change(from: String, to: String) -> Result<(), String> {
   set_account_text(STATUS.to_owned(), to.clone()).await?;
   STATE.with_borrow_mut(|state| {
      state.written = Some(Written {
         from,
         to,
         at: now(),
      })
   });
   Ok(())
}

/// Sets the game's status and keeps the one before it.
async fn start(options: &Options) -> Result<(), String> {
   let account = current_user().ok_or("no account is signed in")?;
   let before = status().await?;
   if current_user() != Some(account) {
      return Ok(());
   }
   let set = options.status.name().to_owned();
   if before == set || (before == "invisible" && options.keep_invisible) {
      return Ok(());
   }
   let saved = Saved {
      account,
      before,
      set,
   };
   // Kept first, so a status that did change can always go back.
   let changed = match storage::set(BEFORE, &saved.to_json()) {
      Ok(()) => change(saved.before, saved.set).await,
      Err(err) => Err(format!("it can't be saved for later: {}", err.name())),
   };
   if changed.is_err() {
      storage::delete(BEFORE);
   }
   changed
}

/// Goes back to the status before the game.
async fn go_back(saved: Saved) -> Result<(), String> {
   // Waits until the account the game changed is in front again.
   if current_user() != Some(saved.account) {
      return Ok(());
   }
   // Whoever changed it during the game keeps what they picked.
   let current = status().await?;
   if current_user() != Some(saved.account) {
      return Ok(());
   }
   if current == saved.set {
      change(saved.set, saved.before).await?;
   }
   storage::delete(BEFORE);
   Ok(())
}

/// Brings the status in line with whether a game runs.
async fn sync() -> Result<(), String> {
   let (playing, restore_at) =
      STATE.with_borrow(|state| (state.playing == Some(true), state.restore_at));
   match (playing, Saved::load()) {
      (true, None) => start(&Options::load()).await,
      (false, Some(saved)) if now() >= restore_at => go_back(saved).await,
      _ => Ok(()),
   }
}

struct AutoDndWhilePlaying;

#[sunbird_sdk::plugin(
   platform: "desktop",
   settings: Options,
   grants: [discord_write, gateway, gateway_send],
   description: "Sets you to Do Not Disturb while you play a game, and puts your status back after",
   version: "1.0.0",
   author: "Lumince",
   enabled: false,
   min_sunbird: "2026.12.30.2051",
)]
impl Plugin for AutoDndWhilePlaying {
   async fn init() -> Result<(), String> {
      let hook = intercept(0, SendOp::PresenceUpdate.op())
         .map_err(|err| format!("presence updates can't be read: {err:?}"))?;
      STATE.with_borrow_mut(|state| state.hook = Some(hook));
      if Saved::load().is_some() {
         defer(LEFT_OVER, 0);
      }
      Ok(())
   }

   async fn account_switched(_user: u64) {
      // What was written is another account's.
      STATE.with_borrow_mut(|state| state.written = None);
      if Saved::load().is_some() {
         defer(CHANGED, 0);
      }
   }

   async fn stopping() {
      drop(STATE.with_borrow_mut(|state| state.hook.take()));
      while STATE.with_borrow(|state| state.busy) {
         sleep(10).await;
      }
      if let Some(saved) = Saved::load()
         && let Err(err) = go_back(saved).await
      {
         write(Level::Warn, &format!("status: {err}"));
      }
   }

   fn gateway_send(_tag: u32, _op: u32, d: String) -> Verdict {
      if let Some(playing) = plays(&d, &Options::load().ignored) {
         let before = STATE.with_borrow_mut(|state| {
            let before = state.playing.replace(playing);
            if before == Some(true) && !playing {
               state.restore_at = now() + CACHE_LAG_MS;
            }
            before
         });
         // The account to go back on may not have been in front before.
         if before != Some(playing) || (!playing && Saved::load().is_some()) {
            defer(CHANGED, 0);
         }
      }
      Verdict::Keep
   }

   async fn deferred(tag: u32, _id: u64) {
      if tag == LEFT_OVER {
         // Discord sends no update while nothing changes.
         sleep(FIND_GAMES_MS).await;
      }
      let wait = STATE.with_borrow(|state| state.restore_at.saturating_sub(now()));
      if wait > 0 && STATE.with_borrow(|state| state.playing == Some(false)) {
         sleep(u32::try_from(wait).unwrap_or_default()).await;
      }
      if STATE.with_borrow_mut(|state| {
         state.again = state.busy;
         std::mem::replace(&mut state.busy, true)
      }) {
         return;
      }
      loop {
         let synced = sync().await;
         if let Err(err) = &synced {
            write(Level::Warn, &format!("status: {err}"));
         }
         let again = STATE.with_borrow_mut(|state| {
            state.busy = std::mem::take(&mut state.again);
            if synced.is_err() && !state.busy {
               state.playing = None;
            }
            state.busy
         });
         if !again {
            return;
         }
      }
   }
}
