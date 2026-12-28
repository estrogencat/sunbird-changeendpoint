//! Other servers, for every platform: which server each account is on, where
//! its requests go, and the fixes between what Spacebar and Phoenix expect of
//! each other. Fluxer accounts go through [`fluxer`] instead. The platform
//! says where it keeps things and what it does about changes through [`Host`].

pub mod answers;
pub mod attachments;
pub mod bots;
pub mod calls;
pub mod channel_order;
pub mod discover;
pub mod fluxer;
pub mod gifs;
pub mod invites;
pub mod leave;
pub mod links;
pub mod media;
pub mod members;
pub mod notify;
pub mod page;
pub mod profile;
pub mod reactions;
pub mod sanitise;
pub mod servers;
pub mod session;
pub mod spoilers;
pub mod theme_perk;
pub mod tweaks;
pub mod voice;

use std::{
   path::PathBuf,
   sync::OnceLock,
};

use phoenix_runtime::{
   discord::DiscordError,
   fetch::{
      FetchError,
      Request,
      Response,
   },
};
use serde_json::Value;

use crate::servers::Identity;

pub type SendAs = fn(
   holds: &dyn Fn(&str) -> bool,
   method: &str,
   url: &str,
   headers: Vec<(String, String)>,
   body: Vec<u8>,
) -> Result<Response, DiscordError>;

/// What the platform does for this crate.
pub struct Host {
   /// Sunbird's folder.
   pub home:           fn() -> PathBuf,
   /// Phoenix's `session.json`, which names the account it opens with.
   pub session:        fn() -> Option<PathBuf>,
   pub fetch:          fn(&Request) -> Result<Response, FetchError>,
   /// The account on screen, when the platform can tell.
   pub front:          fn() -> Option<Identity>,
   /// An account loaded message history.
   pub history_loaded: fn(Identity),
   /// The servers, or the account on screen, changed.
   pub changed:        fn(),
   /// Sends a request to any API as an account whose token the first argument
   /// picks.
   pub send_as:        SendAs,
   /// A server described a channel.
   pub channel:        fn(&Value),
   /// Opens a page in the person's browser.
   pub open:           fn(&str),
}

static HOST: OnceLock<Host> = OnceLock::new();

/// Sets the platform, before anything else here is used.
pub fn start(host: Host) {
   phoenix_fluxer::kept::keep_in(host.home);
   let _ = HOST.set(host);
}

fn host() -> Option<&'static Host> {
   HOST.get()
}
