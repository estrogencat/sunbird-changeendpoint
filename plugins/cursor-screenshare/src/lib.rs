use std::cell::RefCell;

use exports::sunbird::plugin::ui_handler;
use sunbird::plugin::{
   discord::{
      cursor_screen,
      last_share,
      share_sources,
   },
   discord_write::share_screen,
   gateway::{
      Filter,
      Payload,
      Subscription,
      subscribe,
   },
   host::{
      current_user,
      defer,
      now,
      sleep,
   },
   json::Value,
   settings,
   types::{
      Icon,
      Place,
   },
   ui::{
      Button,
      ButtonStyle,
      Component,
      Mounted,
      Node,
      mount,
      toast,
   },
};
use sunbird_sdk::{
   Event,
   Slot,
};

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "follow",
      title = "Follow the cursor",
      description = "While sharing a screen, switch to the display under the cursor",
      default = true
   )]
   follow: bool,
   #[setting(
      key = "delay",
      title = "Switch delay (ms)",
      description = "How long the cursor must stay on another display before sharing it",
      min = 100.0,
      max = 3000.0,
      step = 100.0,
      default = 500.0
   )]
   delay:  f64,
}

#[derive(Default)]
struct State {
   hooks:      Vec<Subscription>,
   me:         Option<u64>,
   session:    Option<String>,
   key:        Option<String>,
   streaming:  bool,
   generation: u64,
   button:     Option<Mounted>,
}

thread_local! {
   static STATE: RefCell<State> = RefCell::default();
}

fn toggle(follow: bool) -> Option<Mounted> {
   let label = if follow {
      "Pause cursor following"
   } else {
      "Resume cursor following"
   };
   let button = Component::Button(Button {
      label:    label.to_owned(),
      icon:     Some(Icon::Mana("ScreenArrow".to_owned())),
      style:    ButtonStyle::Icon,
      active:   follow,
      disabled: false,
   });
   let node = Node::create(0, &button).ok()?;
   mount(Slot::AccountActions.name(), &node).ok()
}

impl State {
   fn refresh(&mut self) {
      self.generation = self.generation.wrapping_add(1);
      self.button = None;
      if self.streaming {
         let follow = Options::load().follow;
         self.button = toggle(follow);
         if follow {
            defer(0, self.generation);
         }
      }
   }

   fn voices(&mut self, data: &Value, guild: Option<u64>) {
      let states = data.get("voice_states");
      for state in states.as_ref().unwrap_or(data).items() {
         self.voice(&state, guild);
      }
   }

   fn voice(&mut self, state: &Value, guild: Option<u64>) {
      let Some(user) = state.get("user_id").and_then(|id| id.unsigned()) else {
         return;
      };
      if self.me != Some(user) {
         return;
      }
      let session = state.get("session_id").and_then(|id| id.text());
      let channel = state.get("channel_id").and_then(|id| id.unsigned());
      self.key = channel
         .filter(|_| self.session.is_none() || self.session == session)
         .map(|channel| {
            match state.get("guild_id").and_then(|id| id.unsigned()).or(guild) {
               Some(guild) => format!("guild:{guild}:{channel}:{user}"),
               None => format!("call:{channel}:{user}"),
            }
         });
      self.streaming = self.key.is_some()
         && state.get("self_stream").and_then(|flag| flag.boolean()) == Some(true);
   }

   fn update(&mut self, event: Event, data: &Value) {
      let was = self.streaming;
      let before = self.key.clone();
      match event {
         Event::Ready => {
            let ready_user = data
               .get("user")
               .and_then(|user| user.get("id"))
               .and_then(|id| id.unsigned());
            if let Some(front) = current_user()
               && ready_user != Some(front)
            {
               return;
            }
            self.me = ready_user;
            self.session = data.get("session_id").and_then(|id| id.text());
            self.key = None;
            self.streaming = false;
            for guild in data.get("guilds").into_iter().flat_map(|list| list.items()) {
               self.voices(&guild, guild.get("id").and_then(|id| id.unsigned()));
            }
         },
         Event::VoiceStateUpdate => self.voice(data, None),
         Event::VoiceStateUpdateBatch => {
            self.voices(data, data.get("guild_id").and_then(|id| id.unsigned()));
         },
         Event::StreamCreate | Event::StreamDelete => {
            if self.key.is_some() && data.get("stream_key").and_then(|key| key.text()) == self.key {
               self.streaming = event == Event::StreamCreate;
            }
         },
         _ => return,
      }
      if was != self.streaming || (self.streaming && (before != self.key || event == Event::Ready))
      {
         self.refresh();
      }
   }
}

fn target() -> Option<(String, String)> {
   let source = last_share()?.source;
   if !source.starts_with("screen-handle:") {
      return None;
   }
   let screen = cursor_screen()?;
   (screen != source).then_some((source, screen))
}

struct CursorScreenshare;

#[sunbird_sdk::plugin(
   grants: [discord_write, gateway],
   settings: Options,
   description: "Switches a running screen share to the display under your cursor (Windows x86-64)",
   warning: "Moving the cursor to another display can share everything on it.",
   version: "1.0.0",
   min_sunbird: "2026.12.24.1500",
   author: "Sunbird",
   platform: "windows-x86_64",
)]
impl Plugin for CursorScreenshare {
   async fn init() -> Result<(), String> {
      let all = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      let hooks = [
         Event::Ready,
         Event::VoiceStateUpdate,
         Event::VoiceStateUpdateBatch,
         Event::StreamCreate,
         Event::StreamDelete,
      ]
      .into_iter()
      .map(|event| subscribe(0, event.name(), all))
      .collect::<Result<Vec<_>, _>>()?;
      STATE.with_borrow_mut(|state| {
         state.hooks = hooks;
         state.me = current_user();
      });
      Ok(())
   }

   async fn account_switched(user: u64) {
      STATE.with_borrow_mut(|state| {
         state.me = Some(user);
         state.session = None;
         state.key = None;
         state.streaming = false;
         state.refresh();
      });
   }

   async fn gateway_event(_tag: u32, payload: &Payload) {
      if let Ok(event) = payload.event().parse() {
         STATE.with_borrow_mut(|state| state.update(event, &payload.json()));
      }
   }

   async fn setting_changed(_key: OptionsKey, _options: Options) {
      STATE.with_borrow_mut(State::refresh);
   }

   async fn ui_event(_tag: u32, event: ui_handler::Event, _place: Place) {
      if matches!(event, ui_handler::Event::Press) {
         settings::set("follow", &settings::Value::Switch(!Options::load().follow));
      }
   }

   async fn deferred(_tag: u32, generation: u64) {
      let active = || {
         STATE.with_borrow(|state| state.generation == generation && state.streaming)
            && Options::load().follow
      };
      let delay = Options::load().delay as u64;
      let mut pending = None;
      let mut deadline = None;
      while active() {
         let next = target();
         if pending != next {
            pending = next;
            deadline = Some(now() + delay);
         } else if let Some((source, screen)) = &pending
            && deadline.is_some_and(|at| now() >= at)
         {
            // Only try once per visit, even if Discord declines the switch.
            deadline = None;
            if let Ok(list) = share_sources().await
               && active()
               && list.screens.iter().any(|item| item.id == *screen)
               && cursor_screen().as_ref() == Some(screen)
               && let Some(share) = last_share()
               && share.source == *source
               && let Err(err) = share_screen(screen.clone(), Some(share.sound)).await
            {
               toast(&format!("Couldn't switch screens: {err}"));
            }
         }
         sleep(100).await;
      }
   }
}
