//! Loads a Spacebar account's pictures from its server, and attachments whose
//! link ran out once the server signed them again.

use std::{
   sync::{
      Arc,
      LazyLock,
      Mutex,
      PoisonError,
   },
   task::{
      Wake,
      Waker,
   },
};

use memchr::memmem;
use phoenix_spacebar::{
   links,
   media,
   servers::{
      self,
      Identity,
   },
};
use phoenix_ui_mobile::{
   Op,
   Prop,
};
use phoenix_wire::Value;

use crate::bridge;

/// In every address of Discord's CDN and media proxy.
const DISCORD_CDN: &[u8] = b".discordapp.";
/// In every signed attachment link.
const SIGNATURE: &[u8] = b"hm=";
/// The most props that wait for a link.
const MOST: usize = 256;

/// A view's prop with a link its server was asked to sign again.
struct Late {
   view:  i32,
   prop:  Prop,
   value: Value,
}

static LATE: Mutex<Vec<Late>> = Mutex::new(Vec::new());

struct Renewed;

impl Wake for Renewed {
   fn wake(self: Arc<Self>) {
      renew();
   }
}

static RENEWED: LazyLock<Waker> = LazyLock::new(|| Arc::new(Renewed).into());

/// Whether `batch` may hold a picture to load from somewhere else.
pub fn any(batch: &[u8]) -> bool {
   (memmem::find(batch, DISCORD_CDN).is_some()
      || memmem::find(batch, SIGNATURE).is_some()
      || !LATE.lock().unwrap_or_else(PoisonError::into_inner).is_empty())
      && !servers::routes().linked().is_empty()
}

/// Points the pictures in `ops` at their server. Returns whether it changed
/// any.
pub fn route(ops: &mut [Op]) -> bool {
   let mut changed = false;
   let mut late = LATE.lock().unwrap_or_else(PoisonError::into_inner);
   for op in ops {
      match op {
         Op::Create { id, props, .. } | Op::Update { id, props } => {
            for (prop, value) in props.iter_mut() {
               late.retain(|late| late.view != *id || late.prop != *prop);
               changed |= replace(value);
               if waits(value) && late.len() < MOST {
                  late.push(Late {
                     view:  *id,
                     prop:  *prop,
                     value: value.clone(),
                  });
               }
            }
         },
         Op::Delete { ids } => late.retain(|late| !ids.contains(&late.view)),
         _ => {},
      }
   }
   changed
}

/// Puts the links that came in where they were missing. Ones their server
/// didn't sign stay as they are.
fn renew() {
   bridge::apply_ops_with(|| {
      let mut late = LATE.lock().unwrap_or_else(PoisonError::into_inner);
      let (waiting, done): (Vec<_>, Vec<_>) =
         late.drain(..).partition(|late| any_text(&late.value, &mut links::asking));
      *late = waiting;
      drop(late);
      let count = done.len();
      let renewed: Vec<_> = done
         .into_iter()
         .filter_map(|Late { view, prop, mut value }| {
            replace(&mut value).then(|| Op::Update {
               id:    view,
               props: vec![(prop, value)],
            })
         })
         .collect();
      log::info!("pictures: {} of {count} expired links were renewed", renewed.len());
      renewed
   });
}

/// Whether `value` has a link that ran out and that its server signs again
/// now, which calls [`renew`].
fn waits(value: &Value) -> bool {
   any_text(value, &mut |text| {
      links::wait_for(text).is_some_and(|file| !links::ready(&file, &RENEWED))
   })
}

/// Whether any text in `value` is one `what` looks for.
fn any_text(value: &Value, what: &mut impl FnMut(&str) -> bool) -> bool {
   match value {
      Value::Str(text) => text.starts_with("https://") && what(text),
      Value::Arr(items) => items.iter().fold(false, |any, item| any_text(item, what) | any),
      Value::Obj(fields) => fields.iter().fold(false, |any, (_, item)| any_text(item, what) | any),
      Value::Map(pairs) => pairs.iter().fold(false, |any, (_, item)| any_text(item, what) | any),
      _ => false,
   }
}

/// Rewrites every address in `value`, which can sit in lists of spans or
/// sources too.
fn replace(value: &mut Value) -> bool {
   match value {
      Value::Str(text) => {
         if !text.starts_with("https://") {
            return false;
         }
         let routed = picture(text);
         let Some(url) = links::fresh(routed.as_deref().unwrap_or(text)).or(routed) else {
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
