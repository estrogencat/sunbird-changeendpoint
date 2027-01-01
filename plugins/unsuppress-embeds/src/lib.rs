use std::{
   cell::RefCell,
   collections::HashSet,
};

use sunbird::plugin::{
   discord_write::{
      Write,
      WriteMethod,
      send,
   },
   entities::{
      Message,
      MessageFlags,
   },
   log::{
      Level,
      write,
   },
   ui::{
      Action,
      Choice,
      MenuSide,
      MessageAction,
      UiError,
      add_message_action,
      toast,
   },
};
use sunbird_sdk::MenuRow;

thread_local! {
   static ACTION: RefCell<Option<Action>> = const { RefCell::new(None) };
   static PENDING: RefCell<HashSet<u64>> = RefCell::new(HashSet::new());
}

fn can_toggle(message: &Message) -> bool {
   message.flags().contains(MessageFlags::SUPPRESS_EMBEDS)
      || !message.embeds().is_empty()
      || message
         .snapshots()
         .iter()
         .any(|snapshot| !snapshot.embeds().is_empty())
}

async fn toggle(message: &Message) {
   let (Some(id), Some(channel)) = (message.id(), message.channel()) else {
      toast("Message is not available");
      return;
   };
   if !PENDING.with_borrow_mut(|pending| pending.insert(id)) {
      return;
   }

   let flags = message.flags();
   let suppressed = flags.contains(MessageFlags::SUPPRESS_EMBEDS);
   let raw = message.encode_flags(flags ^ MessageFlags::SUPPRESS_EMBEDS);
   let result = send(Write {
      method: WriteMethod::Patch,
      path:   format!("/channels/{channel}/messages/{id}"),
      body:   Some(format!("{{\"flags\":{raw}}}")),
   })
   .await;
   PENDING.with_borrow_mut(|pending| pending.remove(&id));

   match result {
      Ok(response) if (200..300).contains(&response.status) => {
         toast(if suppressed {
            "Embeds unsuppressed"
         } else {
            "Embeds suppressed"
         });
      },
      Ok(response) if response.status == 403 => {
         toast("Could not update embeds (missing permission)")
      },
      Ok(response) => {
         toast(&format!(
            "Could not update embeds (HTTP {})",
            response.status
         ))
      },
      Err(err) => toast(&format!("Could not update embeds ({})", err.name())),
   }
}

struct UnsuppressEmbeds;

#[sunbird_sdk::plugin(
   grants: [discord_write],
   description: "Suppresses or unsuppresses embeds on messages from the message menu",
   version: "1.0.1",
   min_sunbird: "2026.12.20.1653",
   author: "hakuxyz, amaanq",
)]
impl Plugin for UnsuppressEmbeds {
   async fn init() -> Result<(), String> {
      let action = add_message_action(0, &MessageAction {
         row:         Choice {
            label:  "Toggle embed suppression".to_owned(),
            icon:   None,
            danger: false,
         },
         priority:    0,
         conditional: true,
         children:    vec![],
      })
      .map_err(|err| err.name())?;
      // Phones have one place for it.
      if let Err(err) = action.place(MenuSide::Before, MenuRow::Delete.name())
         && err != UiError::NotOnThisPlatform
      {
         write(
            Level::Warn,
            &format!("unsuppress-embeds: the row stays last: {}", err.name()),
         );
      }
      ACTION.set(Some(action));
      Ok(())
   }

   fn action_visible(_tag: u32, message: &Message) -> bool {
      message.id().is_some() && can_toggle(message)
   }

   async fn message_action(_tag: u32, _child: Option<u32>, message: &Message) {
      toggle(message).await;
   }
}
