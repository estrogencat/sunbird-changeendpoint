//! Loads a Spacebar account's pictures from its server.

use memchr::memmem;
use phoenix_spacebar::{
   media,
   servers::{
      self,
      Identity,
   },
};
use phoenix_ui_mobile::Op;
use phoenix_wire::Value;

/// In every address of Discord's CDN and media proxy.
const DISCORD_CDN: &[u8] = b".discordapp.";

/// Whether `batch` may hold a picture to load from somewhere else.
pub fn any(batch: &[u8]) -> bool {
   memmem::find(batch, DISCORD_CDN).is_some() && !servers::routes().linked().is_empty()
}

/// Points the pictures in `ops` at their server. Returns whether it changed
/// any.
pub fn route(ops: &mut [Op]) -> bool {
   let mut changed = false;
   for op in ops {
      if let Op::Create { props, .. } | Op::Update { props, .. } = op {
         for (_, value) in props.iter_mut() {
            changed |= replace(value);
         }
      }
   }
   changed
}

/// Rewrites every address in `value`, which can sit in lists of spans or
/// sources too.
fn replace(value: &mut Value) -> bool {
   match value {
      Value::Str(text) => {
         let Some(url) = text.starts_with("https://").then(|| picture(text)).flatten() else {
            return false;
         };
         *text = url;
         true
      },
      Value::Arr(items) => items.iter_mut().fold(false, |changed, item| replace(item) | changed),
      Value::Obj(fields) => {
         fields.iter_mut().fold(false, |changed, (_, item)| replace(item) | changed)
      },
      Value::Map(pairs) => {
         pairs.iter_mut().fold(false, |changed, (_, item)| replace(item) | changed)
      },
      _ => false,
   }
}

/// Where the picture at `url` really is, or `None` to leave it. Discord
/// accounts keep Discord's proxy, which hides them from other sites.
pub fn picture(url: &str) -> Option<String> {
   let owner = owner(url);
   if owner.is_none() {
      servers::media_server()?;
   }
   if let Some(external) = media::external_url(url) {
      return Some(media::without_proxy_options(&external).unwrap_or(external));
   }
   media::on_server(url, owner)
}

/// The signed-in account whose own avatar or banner `url` is, which the
/// account switcher shows while another one is on screen.
fn owner(url: &str) -> Option<Identity> {
   let path = url.strip_prefix("https://cdn.discordapp.com/")?;
   let mut parts = path.split('/');
   let user = match parts.next()? {
      "avatars" | "banners" => parts.next()?,
      "guilds" => parts.nth(2)?,
      _ => return None,
   };
   servers::identity_of_user(user.parse().ok()?)
}
