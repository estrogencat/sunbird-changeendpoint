use phoenix_runtime::Tweak;
use plugin_harness::{
   Draft,
   scenario,
};

scenario!(leaves_a_ping_the_user_turned_on, |app| {
   assert_eq!(app.tweaks(), [Tweak::RepliesWithoutPing]);
   let sent = app
      .post(Draft::new("on it").replying_to(900))
      .expect("the reply is sent");
   assert!(sent.pings_reply());
});

scenario!(stops_a_reply_from_pinging_without_the_switch, |app| {
   app.lack(Tweak::RepliesWithoutPing);
   app.restart();
   let sent = app
      .post(Draft::new("on it").replying_to(900))
      .expect("the reply is sent");

   assert!(!sent.pings_reply());
   assert_eq!(sent.content(), "on it");
});
