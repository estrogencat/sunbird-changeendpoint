//! What the Servers page is made of on every platform.

use crate::{
   discover,
   servers::{self, Server, Tweaks},
};

#[derive(Clone, Copy)]
pub enum Tweak {
   Boosts,
   Verified,
   Claimed,
   Announce,
   UploadLimit,
}

impl Tweak {
   pub const ALL: [Self; 5] =
      [Self::Boosts, Self::Verified, Self::Claimed, Self::Announce, Self::UploadLimit];

   /// Its id, title and what it does.
   #[must_use]
   pub const fn text(self) -> (&'static str, &'static str, &'static str) {
      match self {
         Self::Boosts => (
            "boosts",
            "Unlock Server Boost Perks",
            "Shows every server at boost level 3, so you can use animated icons, banners, role icons and more emoji. Spacebar has no boosting, but most servers allow these anyway.",
         ),
         Self::Verified => (
            "verified",
            "Skip Email Verification",
            "Treats your account as verified, so servers that need a verified email or phone let you chat. Useful on servers that can't send emails.",
         ),
         Self::Claimed => (
            "claimed",
            "Skip Claiming Bot Accounts",
            "Lets bots chat without an email and password. Only this app sees them as claimed, nothing changes on the server. Turn it off if you want to claim a bot.",
         ),
         Self::Announce => (
            "announce",
            "Show When You Come Online",
            "Lets friends and server members see you come online. Spacebar only tells them when you connect as offline, so Sunbird does that and the server switches you to online. Invisible stays invisible.",
         ),
         Self::UploadLimit => (
            "upload-limit",
            "Use the Server's Limits",
            "Lets you send files as big and messages as long as the server allows, instead of Discord's limits.",
         ),
      }
   }

   #[must_use]
   pub const fn get(self, tweaks: Tweaks) -> bool {
      match self {
         Self::Boosts => tweaks.boosts,
         Self::Verified => tweaks.verified,
         Self::Claimed => tweaks.claimed,
         Self::Announce => tweaks.announce,
         Self::UploadLimit => tweaks.upload_limit,
      }
   }

   pub const fn set(self, tweaks: &mut Tweaks, on: bool) {
      match self {
         Self::Boosts => tweaks.boosts = on,
         Self::Verified => tweaks.verified = on,
         Self::Claimed => tweaks.claimed = on,
         Self::Announce => tweaks.announce = on,
         Self::UploadLimit => tweaks.upload_limit = on,
      }
   }
}


/// What `server` is called.
#[must_use]
pub fn label(key: &str, server: &Server) -> String {
   server.name.clone().unwrap_or_else(|| key.to_owned())
}

/// The host and port in `url`.
#[must_use]
pub fn host(url: &str) -> &str {
   let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
   rest.split('/').next().unwrap_or(rest)
}


/// Finds the server at `address` and adds it, named after what it calls
/// itself. Runs off the UI thread, it waits on the network.
pub fn add_server(address: &str) -> Result<String, String> {
   let found = discover::discover(address)?;
   let host = discover::host_of(address).to_ascii_lowercase();
   let name = found.name.unwrap_or_else(|| host.clone());
   let slug: String = host
      .chars()
      .map(|char| {
         if char.is_ascii_alphanumeric() {
            char
         } else {
            '-'
         }
      })
      .collect();
   servers::update(|config| {
      let mut key = format!("custom-{slug}");
      let mut n = 2;
      while config.custom.contains_key(&key) || servers::is_builtin(&key) {
         key = format!("custom-{slug}-{n}");
         n += 1;
      }
      config.custom.insert(
         key,
         Server {
            name: Some(name.clone()),
            ..found.server
         },
      );
   })
   .map_err(|err| format!("Could not save: {err}"))?;
   Ok(name)
}
