//! Port of Vencord's JumpToTop by Kaerion.
//! https://github.com/Vendicated/Vencord/tree/main/src/plugins/jumpToTop

use exports::sunbird::plugin::ui_handler::Event;
use sunbird::plugin::{
   host::{
      defer,
      sleep,
   },
   log::{
      Level,
      write,
   },
   stores::{
      Cell,
      sql,
   },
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
      current_place,
      discord_texts,
      mount,
      open_url,
   },
};
use sunbird_sdk::Slot;

/// How often the open channel is checked, since the host sends no event when
/// it changes.
const PLACE_POLL_MS: u32 = 500;
/// The most polls between two looks for a channel Discord's cache lacks. The
/// wait doubles up to it, since a new post is cached within a few seconds.
const MAX_WAIT: u32 = 60;

// A missing row or uncached parent leaves the button hidden until the next
// lookup.
async fn eligible(channel: u64, guild: Option<u64>) -> Option<bool> {
   let query = "SELECT CASE WHEN json_extract(CAST(c.v AS TEXT), '$.type') = 11 THEN \
                json_extract(CAST(p.v AS TEXT), '$.type') NOT IN (15, 16) ELSE 1 END FROM \
                channels c LEFT JOIN channels p ON p.k = substr(c.k, 1, 21) || \
                substr('00000000000000000000' || json_extract(CAST(c.v AS TEXT), '$.parent_id'), \
                -20) WHERE c.k = ?";
   let key = format!("{:020}:{channel:020}", guild.unwrap_or(0));
   match sql(query.to_owned(), vec![key]).await {
      Ok(found) => {
         match found.rows.first()?.first()? {
            Cell::Integer(value) => Some(*value != 0),
            _ => None,
         }
      },
      Err(err) => {
         write(Level::Warn, &format!("reading the channel: {err}"));
         None
      },
   }
}

fn jump_to_top(place: Place) {
   let Some(channel) = place.channel else {
      return;
   };
   let guild = place
      .guild
      .map_or_else(|| "@me".to_owned(), |guild| guild.to_string());
   // No message is older than the channel, so its own id finds the first one.
   if let Err(err) = open_url(&format!("discord://-/channels/{guild}/{channel}/{channel}")) {
      write(
         Level::Warn,
         &format!("opening the first message: {}", err.name()),
      );
   }
}

fn button(label: &str) -> Option<Mounted> {
   let look = Component::Button(Button {
      label:    label.to_owned(),
      icon:     Some(Icon::Mana("ArrowLargeUp".to_owned())),
      style:    ButtonStyle::Icon,
      active:   false,
      disabled: false,
   });
   match Node::create(0, &look).and_then(|node| mount(Slot::HeaderActions.name(), &node)) {
      Ok(mounted) => Some(mounted),
      Err(err) => {
         write(Level::Warn, &format!("no header button: {}", err.name()));
         None
      },
   }
}

struct JumpToTop;

#[sunbird_sdk::plugin(
   platform: "desktop",
   grants: [gateway],
   description: "Adds a button to jump to the first message in a channel",
   version: "1.0.0",
   author: "Kaerion",
   enabled: false,
   min_sunbird: "2026.12.20.1953",
)]
impl Plugin for JumpToTop {
   async fn init() -> Result<(), String> {
      defer(0, 0);
      Ok(())
   }

   async fn deferred(_tag: u32, _id: u64) {
      let label = "Jump To Top".to_owned();
      let asked = [("JUMP_TO_TOP".to_owned(), label.clone())];
      let label = discord_texts(&asked).pop().unwrap_or(label);
      let mut last = None;
      let mut wait = 1;
      let mut retry = 0;
      let mut checked = false;
      let mut _button = None;
      loop {
         let place = current_place();
         let key = place.channel.map(|id| (id, place.guild));
         if last != key {
            last = key;
            _button = None;
            checked = false;
            wait = 1;
            retry = 0;
         }
         if let Some((channel, guild)) = key
            && !checked
            && retry == 0
         {
            let allowed = eligible(channel, guild).await;
            let now = current_place();
            if (now.channel, now.guild) != (Some(channel), guild) {
               continue;
            }
            if let Some(allowed) = allowed {
               checked = true;
               if allowed {
                  _button = button(&label);
               }
            } else {
               retry = wait;
               wait = MAX_WAIT.min(wait * 2);
            }
         }
         sleep(PLACE_POLL_MS).await;
         retry = retry.saturating_sub(1);
      }
   }

   async fn ui_event(_tag: u32, event: Event, place: Place) {
      if matches!(event, Event::Press) {
         jump_to_top(place);
      }
   }
}
