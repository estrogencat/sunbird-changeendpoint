//! Loads the pictures of accounts on other servers from there, and attachments
//! whose link ran out once the server signed them again. iPhones also get
//! Fluxer's GIFs in a format they can play.

use std::{
   collections::VecDeque,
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
   fluxer,
   links,
   media,
   page,
   servers::{
      self,
      Identity,
   },
};
use phoenix_ui_mobile::{
   Op,
   Prop,
   ViewKind,
   decode,
   encode,
   prop,
};
use phoenix_wire::{
   DispatchEvent,
   Key,
   Value,
   decode_dispatch,
};

use crate::bridge::{
   self,
   Action,
};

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
   !servers::routes().linked().is_empty()
      && (memmem::find(batch, DISCORD_CDN).is_some()
         || memmem::find(batch, SIGNATURE).is_some()
         || !LATE.lock().unwrap_or_else(PoisonError::into_inner).is_empty()
         || fluxers(batch))
}

/// Whether `batch` names a host with Fluxer's pictures, for someone who has an
/// account there.
fn fluxers(batch: &[u8]) -> bool {
   let routes = servers::routes();
   routes.linked().iter().filter_map(|(user, _)| routes.fluxer_home(*user)).any(|server| {
      [&server.cdn, &server.statics]
         .into_iter()
         .flatten()
         .any(|url| memmem::find(batch, page::host(url).as_bytes()).is_some())
   })
}

/// The views that last got one of Fluxer's files, and what it was.
static SHOWN: Mutex<VecDeque<(i32, String)>> = Mutex::new(VecDeque::new());
const FAILED: Key = prop!("error").key();

/// Notes what `view` shows, without the address, which others could open.
fn note(view: i32, kind: Option<&ViewKind>, value: &Value) {
   let Value::Str(url) = value else {
      return;
   };
   let host = page::host(url);
   if !url.starts_with("https://") || !fluxer::has_media(host) {
      return;
   }
   let (path, query) = url.split_once('?').unwrap_or((url, ""));
   let end = path.rsplit_once('.').map_or("file", |(_, end)| end).chars().take(5).collect::<String>();
   let format = query.split('&').find_map(|pair| pair.strip_prefix("format=")).unwrap_or_default();
   let kind = kind.map_or("view", ViewKind::as_str);
   let mut shown = SHOWN.lock().unwrap_or_else(PoisonError::into_inner);
   shown.retain(|(id, _)| *id != view);
   shown.push_back((view, format!("{kind} with a {end} file {format} from {host}")));
   if shown.len() > MOST {
      shown.pop_front();
   }
}

/// Says when the app couldn't show one of Fluxer's files, which it doesn't
/// do itself.
pub fn failed(dispatch: &[u8]) {
   let mut shown = SHOWN.lock().unwrap_or_else(PoisonError::into_inner);
   if shown.is_empty() || memmem::find(dispatch, &FAILED.get().to_le_bytes()).is_none() {
      return;
   }
   for item in decode_dispatch(dispatch).unwrap_or_default() {
      if let DispatchEvent::View { node, event, .. } = item.event
         && event == FAILED
         && let Some((_, what)) = shown.iter().position(|(id, _)| *id == node).and_then(|at| shown.remove(at))
      {
         log::warn!("pictures: the app couldn't show a {what}");
      }
   }
}

/// Does that for `batch` alone, for one that nothing else may change. It keeps
/// every word list in its place.
pub fn only(batch: &[u8]) -> Action {
   let Ok(mut ops) = decode(batch) else {
      return Action::Pass;
   };
   if any(batch) && route(&mut ops) {
      Action::Replace(encode(&ops))
   } else {
      Action::Pass
   }
}

/// Points the pictures in `ops` at their server. Returns whether it changed
/// any.
pub fn route(ops: &mut [Op]) -> bool {
   let mut changed = false;
   let mut late = LATE.lock().unwrap_or_else(PoisonError::into_inner);
   for op in ops {
      let kind = if let Op::Create { kind, .. } = &*op { Some(kind.clone()) } else { None };
      match op {
         Op::Create { id, props, .. } | Op::Update { id, props } => {
            for (prop, value) in props.iter_mut() {
               late.retain(|late| late.view != *id || late.prop != *prop);
               changed |= replace(value);
               if *prop == prop!("uri") {
                  note(*id, kind.as_ref(), value);
               }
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
         late.drain(..).partition(|late| any_text(&late.value, &mut |text| links::asking(text) || fluxer::films::asking(text)));
      *late = waiting;
      drop(late);
      let count = done.len();
      let renewed: Vec<_> = done
         .into_iter()
         .filter_map(|Late { view, prop, mut value }| {
            if !replace(&mut value) {
               return None;
            }
            if prop == prop!("uri") {
               note(view, None, &value);
            }
            Some(Op::Update {
               id:    view,
               props: vec![(prop, value)],
            })
         })
         .collect();
      log::info!("pictures: {} of {count} late links came in", renewed.len());
      renewed
   });
}

/// Whether `value` has a link that ran out and that its server signs again
/// now, or a video that is looked up in another format. Either calls [`renew`].
fn waits(value: &Value) -> bool {
   any_text(value, &mut |text| {
      links::wait_for(text).is_some_and(|file| !links::ready(&file, &RENEWED)) || fluxer::finds_mp4(text, &RENEWED)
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
         if let Some(film) = fluxer::films::mp4(text) {
            *text = film;
            return true;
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
   if let Some(own) = fluxer::own_media(url) {
      return (own != url).then_some(own);
   }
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
