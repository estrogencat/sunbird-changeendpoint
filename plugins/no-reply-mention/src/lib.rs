use std::cell::RefCell;

use exports::sunbird::plugin::discord_write_handler;
use sunbird::plugin::{
   discord::{
      Interceptor,
      Method,
      Request,
      Route,
   },
   discord_write::intercept_requests,
   entities::Body,
   tweaks::{
      Held,
      take,
   },
};
use sunbird_sdk::{
   Api,
   Tweak,
};

thread_local! {
   static HELD: RefCell<Option<Held>> = const { RefCell::new(None) };
   static HOOK: RefCell<Option<Interceptor>> = const { RefCell::new(None) };
}

struct NoReplyMention;

#[sunbird_sdk::plugin(
   grants: [discord_write],
   description: "Your replies start without pinging the person you reply to. The @ switch over the message box turns the ping on for one reply",
   version: "0.3.0",
   author: "amaanq",
)]
impl Plugin for NoReplyMention {
   async fn init() -> Result<(), String> {
      if let Ok(held) = take(Tweak::RepliesWithoutPing.name()) {
         HELD.set(Some(held));
         return Ok(());
      }
      // Without the switch, the ping comes off as the reply is sent.
      let hook = intercept_requests(0, &Route {
         method:   Some(Method::Post),
         endpoint: Api::Messages.into(),
      });
      HOOK.set(Some(hook));
      Ok(())
   }

   fn discord_request(
      _tag: u32,
      _request: Request,
      body: &Body,
   ) -> discord_write_handler::RequestVerdict {
      for message in body.messages() {
         if message.reply_to().is_none() {
            continue;
         }
         if !message.reply_ping() {
            continue;
         }
         let _ = message.set_reply_ping(false);
      }
      discord_write_handler::RequestVerdict::Keep
   }
}
