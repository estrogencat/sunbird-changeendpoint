use phoenix_runtime::{
   Tweak,
   discord,
};
use plugin_harness::{
   Event,
   Message,
   scenario,
};

scenario!(only_a_confirmed_read_resets_the_dm, |app| {
   let user = app.user().id();
   for (channel, id) in [(1, 900), (2, 901)] {
      let _ = app.receive(
         Event::MessageCreate,
         &Message::new(id).by(user).in_channel(channel),
      );
   }

   // A bulk ACK with no matching read state must not reset every DM.
   for path in ["read-states/ack-bulk", "channels/1/messages/900/ack"] {
      let url = format!("https://discord.com/api/v9/{path}");
      let response = discord::watch_response("POST", &url).expect("the ACK response hook");
      let _ = discord::run_response_hooks(response, 204, Vec::new());
      app.elapse(std::time::Duration::from_millis(10));
   }

   let _ = app.receive(
      Event::MessageCreate,
      &Message::new(902).by(user).in_channel(1),
   );
   let _ = app.receive(
      Event::MessageCreate,
      &Message::new(903).by(user).in_channel(2),
   );
   assert_eq!(app.tweaks(), [Tweak::SilenceAlert(903)]);
});

scenario!(group_mentions_and_read_receipts, |app| {
   app.setting("channelToAffect").pick("group_dm");
   app.setting("allowMentions").switch(true);
   app.setting("allowEveryone").switch(true);
   let user = app.user().id();
   let send = |id: u64, kind: u8, extra: &str| {
      app.gateway_json(
         Event::MessageCreate,
         &format!(
            r#"{{"id":"{id}","channel_id":"{kind}","channel_type":{kind},"author":{{"id":"{user}"}}{extra}}}"#
         ),
      );
   };
   send(900, 1, "");
   send(901, 1, "");
   send(902, 3, "");
   send(903, 3, r#","mention_everyone":true"#);
   send(904, 3, &format!(r#","mentions":[{{"id":"{}"}}]"#, app.me()));
   send(905, 3, "");
   app.gateway_json(Event::MessageAck, r#"{"channel_id":"3","message_id":"905"}"#);
   send(906, 3, "");
   assert_eq!(app.tweaks(), [Tweak::SilenceAlert(905)]);
});
