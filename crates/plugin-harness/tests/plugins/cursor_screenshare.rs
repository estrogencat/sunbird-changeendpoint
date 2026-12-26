use std::time::Duration;

use phoenix_runtime::MountSlot;
use plugin_harness::{
   App,
   Change,
   Event,
   scenario,
};

const DWELL: Duration = Duration::from_millis(800);

fn in_call(app: &App) -> [String; 2] {
   app.change(Change::SignedIn);
   app.join_voice(app.server());
   let screens = [app.screen("Main"), app.screen("Side")];
   app.cursor_screen(Some(&screens[0]));
   screens
}

scenario!(switches_once_after_the_delay_and_keeps_audio_off, |app| {
   let [main, side] = in_call(app);
   app.setting("delay").number(1000.0);
   app.share_source(&main, false);
   app.cursor_screen(Some(&side));
   app.elapse(Duration::from_millis(650));
   assert_eq!(app.share_requests(), 0);
   app.wait_until("sharing the side display", |app| {
      app.stream().is_some_and(|stream| stream.source == side)
   });
   assert!(!app.stream().unwrap().sound);
   app.elapse(Duration::from_millis(1200));
   assert_eq!(app.share_requests(), 1);
});

scenario!(ignores_a_brief_excursion_and_unavailable_displays, |app| {
   let [main, side] = in_call(app);
   app.share_from_picker(0);
   app.cursor_screen(Some(&side));
   app.elapse(Duration::from_millis(200));
   app.cursor_screen(Some(&main));
   app.elapse(DWELL);
   app.cursor_screen(None);
   app.elapse(DWELL);
   app.unplug_screen(&side);
   app.cursor_screen(Some(&side));
   app.elapse(DWELL);
   assert_eq!(app.share_requests(), 0);
});

scenario!(leaves_windows_and_cameras_alone, |app| {
   let [_, side] = in_call(app);
   app.share_from_picker(0);
   app.cursor_screen(Some(&side));
   for source in [app.front_window("Game"), app.camera("Webcam")] {
      app.share_source(&source, true);
      app.elapse(DWELL);
      assert_eq!(app.stream().unwrap().source, source);
   }
   assert_eq!(app.share_requests(), 0);
});

scenario!(stopping_during_the_delay_does_not_restart_a_share, |app| {
   let [_, side] = in_call(app);
   app.share_from_picker(0);
   app.cursor_screen(Some(&side));
   app.elapse(Duration::from_millis(200));
   app.join_voice(app.server());
   app.elapse(DWELL);
   assert_eq!(app.stream(), None);
   assert_eq!(app.share_requests(), 0);
});

scenario!(pauses_in_settings_and_resumes_from_the_account_bar, |app| {
   let [_, side] = in_call(app);
   app.share_from_picker(0);
   app.cursor_screen(Some(&side));
   app.setting("follow").switch(false);
   app.elapse(DWELL);
   assert_eq!(app.share_requests(), 0);
   app.button(MountSlot::AccountActions).press();
   app.wait_until("resuming cursor following", |app| {
      app.stream().is_some_and(|stream| stream.source == side)
   });
});

scenario!(only_follows_the_current_sessions_stream, |app| {
   let [_, side] = in_call(app);
   app.share_from_picker(0);
   let me = app.me();
   let key = format!(r#"{{"stream_key":"call:42:{me}"}}"#);
   let voice = |session: &str| {
      format!(
         r#"[{{"user_id":"{me}","channel_id":"42","session_id":"{session}","self_stream":false}}]"#
      )
   };
   app.gateway_json(Event::VoiceStateUpdateBatch, &voice("another"));
   app.gateway_json(Event::StreamCreate, &key);
   app.cursor_screen(Some(&side));
   app.elapse(DWELL);
   assert_eq!(app.share_requests(), 0);
   app.gateway_json(Event::VoiceStateUpdateBatch, &voice("session"));
   app.gateway_json(Event::StreamCreate, &key);
   app.wait_until("switching after stream creation", |app| {
      app.share_requests() == 1
   });
   app.gateway_json(Event::StreamDelete, &key);
   app.cursor_screen(Some(&app.screen("Third")));
   app.elapse(DWELL);
   assert_eq!(app.share_requests(), 1);
});

scenario!(unloading_cancels_a_pending_switch, |app| {
   let [_, side] = in_call(app);
   app.share_from_picker(0);
   app.cursor_screen(Some(&side));
   app.restart();
   app.elapse(DWELL);
   assert_eq!(app.share_requests(), 0);
});

scenario!(another_accounts_ready_keeps_following, |app| {
   let [_, side] = in_call(app);
   app.share_from_picker(0);
   let other = app.user();
   app.gateway_json(
      Event::Ready,
      &format!(r#"{{"user":{{"id":"{}"}},"session_id":"other","guilds":[]}}"#, other.id()),
   );
   app.cursor_screen(Some(&side));
   app.wait_until("switching after another account READY", |app| {
      app.stream().is_some_and(|stream| stream.source == side)
   });
});
