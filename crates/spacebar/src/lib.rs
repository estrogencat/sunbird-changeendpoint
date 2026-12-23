//! Spacebar servers, for every platform: which server each account is on,
//! where its requests go, and the fixes between what Spacebar and Phoenix
//! expect of each other. The platform says where it keeps things and what it
//! does about changes through [`Host`].

pub mod attachments;
pub mod channel_order;
pub mod discover;
pub mod gifs;
pub mod media;
pub mod notify;
pub mod sanitise;
pub mod servers;
pub mod tweaks;
pub mod voice;

use std::{
   path::PathBuf,
   sync::OnceLock,
};

use phoenix_runtime::fetch::{
   FetchError,
   Request,
   Response,
};
use serde_json::Value;

use crate::servers::Identity;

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
   /// An answer held attachment links.
   pub links:          fn(&[u8]),
   /// A server described a channel.
   pub channel:        fn(&Value),
}

static HOST: OnceLock<Host> = OnceLock::new();

/// Sets the platform, before anything else here is used.
pub fn start(host: Host) {
   let _ = HOST.set(host);
}

fn host() -> Option<&'static Host> {
   HOST.get()
}
