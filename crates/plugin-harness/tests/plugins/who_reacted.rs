use phoenix_runtime::Decoration;
use plugin_harness::{
   Api,
   App,
   Change,
   Message,
   Method,
   scenario,
};
use serde::Serialize;

#[derive(Serialize)]
struct Reactor {
   id:     &'static str,
   avatar: Option<&'static str>,
}

const WITH_AVATAR: Reactor = Reactor {
   id:     "4194304",
   avatar: Some("abc"),
};
const WITHOUT_AVATAR: Reactor = Reactor {
   id:     "8388608",
   avatar: None,
};

fn reactors(emoji: &str) -> Api {
   Api::Other {
      method: Method::Get,
      path:   format!("/channels/1/messages/900/reactions/{emoji}?limit=3&type=0"),
   }
}

/// Each reaction's pictures and text.
fn drawn(app: &App) -> Vec<(Vec<String>, String)> {
   app.decorations(Decoration::MessageReactions, 900)
      .into_iter()
      .flat_map(|drawn| drawn.pieces)
      .map(|piece| {
         let pictures = piece.icons.into_iter().filter_map(|icon| icon.uri);
         (pictures.collect(), piece.text)
      })
      .collect()
}

scenario!(draws_the_first_reactors_and_how_many_more, |app| {
   app.draw_message(
      &Message::new(900)
         .reacted("👍", None, 5)
         .reacted("blob", Some(77), 1),
   );
   app.reply_with(reactors("%F0%9F%91%8D"), 200, &[
      WITH_AVATAR,
      WITHOUT_AVATAR,
   ]);
   app.reply_with(reactors("blob%3A77"), 200, &[WITH_AVATAR]);

   let avatar = "https://cdn.discordapp.com/avatars/4194304/abc.png?size=32".to_owned();
   let default = "https://cdn.discordapp.com/embed/avatars/2.png".to_owned();
   // The second reaction is fetched a moment after the first.
   app.wait_until("both reactions are drawn", |app| !drawn(app).is_empty());
   assert_eq!(drawn(app), [
      (vec![avatar.clone(), default], "+3".to_owned()),
      (vec![avatar], String::new()),
   ]);
});

scenario!(asks_again_once_a_reaction_changes, |app| {
   app.draw_message(&Message::new(900).reacted("👍", None, 1));
   app.reply_with(reactors("%F0%9F%91%8D"), 200, &[WITH_AVATAR]);
   assert_eq!(drawn(app).len(), 1);
   assert_eq!(drawn(app).len(), 1);
   assert_eq!(app.requests().len(), 1);

   app.draw_message(&Message::new(900).reacted("👍", None, 2));
   app.reply_with(reactors("%F0%9F%91%8D"), 200, &[
      WITH_AVATAR,
      WITHOUT_AVATAR,
   ]);
   app.change(Change::Reacted { message: 900 });

   app.wait_until("the new reactor is drawn", |app| {
      drawn(app)
         .first()
         .is_some_and(|(pictures, _)| pictures.len() == 2)
   });
});

scenario!(draws_nothing_when_discord_refuses, |app| {
   app.draw_message(&Message::new(900).reacted("👍", None, 1));
   app.reply(reactors("%F0%9F%91%8D"), 403);

   assert!(drawn(app).is_empty());
   assert!(drawn(app).is_empty());
   assert_eq!(app.requests().len(), 1);
});
