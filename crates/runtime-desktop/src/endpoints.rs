use std::{env, fs, path::PathBuf, ptr, sync::OnceLock};

use phoenix_hook::{image::Image, x86};
use phoenix_sigs::locate::sunbird;

use crate::servers;

type ForStackFn = unsafe extern "C" fn(*mut u8, u8) -> *mut u8;
type StringFromFn = unsafe extern "C" fn(*mut [usize; 3], *const u8, usize) -> *mut [usize; 3];
type AllocFn = unsafe extern "C" fn(*mut [usize; 3], usize, usize, usize, usize);

/// How Discord makes a `String` on its own heap.
#[derive(Clone, Copy)]
enum Strings {
   From(StringFromFn),
   Alloc(AllocFn),
}

impl Strings {
   /// `value` as a `String` Discord can free, `[cap, ptr, len]`.
   fn make(self, value: &str) -> Option<[usize; 3]> {
      let mut fresh = [0usize; 3];
      match self {
         // SAFETY: Discord's `String::from`, copying `value`.
         Self::From(from) => {
            // SAFETY: as above.
            unsafe { from(&raw mut fresh, value.as_ptr(), value.len()) };
         },
         Self::Alloc(alloc) => {
            // SAFETY: a byte buffer of `value.len()`, uninitialized, which
            // answers `[tag, cap, ptr]`.
            unsafe { alloc(&raw mut fresh, value.len(), 0, 1, 1) };
            let [tag, cap, data] = fresh;
            if tag != 0 || data == 0 || cap < value.len() {
               return None;
            }
            // SAFETY: the buffer just allocated holds `cap` bytes.
            unsafe {
               ptr::copy_nonoverlapping(value.as_ptr(), ptr::with_exposed_provenance_mut(data), value.len());
            }
            fresh = [cap, data, value.len()];
         },
      }
      Some(fresh)
   }
}

const SLOTS: usize = 5;
const SLOT_SIZE: usize = size_of::<[usize; 3]>();
const MAX_URL: usize = 4096;
const GATEWAY: &[u8] = b"wss://gateway.discord.gg";
const REMOTE_AUTH: &[u8] = b"wss://remote-auth-gateway.discord.gg/?v=2";
const API_SUFFIX: &[u8] = b"/api/v9";
const NO_REMOTE_AUTH: &str = "wss://remote-auth.invalid/";
struct Target {
   api: String,
   origin: String,
   gateway: String,
}

struct Installed {
   strings: Strings,
   target: Target,
}

static INSTALLED: OnceLock<Installed> = OnceLock::new();
static ORIGINAL: OnceLock<ForStackFn> = OnceLock::new();

/// Phoenix's data directory, which `sunbird/` sits under.
pub fn data_dir() -> PathBuf {
   env::var_os("LIBDISCORD_DATA_DIR").map_or_else(default_data_dir, PathBuf::from)
}

#[cfg(target_os = "linux")]
fn default_data_dir() -> PathBuf {
   env::var_os("XDG_DATA_HOME")
      .filter(|dir| !dir.is_empty())
      .map(PathBuf::from)
      .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
      .unwrap_or_else(env::temp_dir)
      .join("discord-phoenix")
}

#[cfg(not(target_os = "linux"))]
fn default_data_dir() -> PathBuf {
   env::var_os("LOCALAPPDATA")
      .map_or_else(env::temp_dir, PathBuf::from)
      .join("DiscordPhoenix")
}

pub fn media_url(url: &str) -> Option<String> {
   ORIGINAL.get()?;
   {
      static SEEN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
      let key: String = url
         .split(['?', '#'])
         .next()
         .unwrap_or(url)
         .splitn(5, '/')
         .take(4)
         .collect::<Vec<_>>()
         .join("/");
      let mut seen = SEEN
         .lock()
         .unwrap_or_else(std::sync::PoisonError::into_inner);
      if !seen.contains(&key) {
         log::info!("endpoints: media fetch {key}");
         seen.push(key);
      }
   }
   if let Some(external) = external_url(url) {
      return Some(
         relayed_media(&external)
            .or_else(|| without_proxy_options(&external))
            .unwrap_or(external),
      );
   }
   if let Some(relayed) = relayed_media(url) {
      return Some(relayed);
   }
   if let Some(direct) = without_proxy_options(url) {
      return Some(direct);
   }
   if DISCORD_APP_ASSETS
      .iter()
      .any(|prefix| url.starts_with(prefix))
   {
      return None;
   }
   INSTALLED.get()?;
   let server = signed_in_owner(url).map_or_else(servers::media_server, servers::media_server_of)?;
   let (cdn, media) = (server.cdn, server.media);
   let cdn = cdn.as_deref();
   if let Some(decoration) = decoration_url(url, cdn?) {
      return Some(decoration);
   }
   [
      ("https://cdn.discordapp.com/", cdn),
      ("https://media.discordapp.net/", media.as_deref().or(cdn)),
   ]
   .into_iter()
   .find_map(|(from, to)| Some(format!("{}/{}", to?, url.strip_prefix(from)?)))
   .inspect(|rewritten| {
      if !LOGGED_MEDIA.swap(true, std::sync::atomic::Ordering::Relaxed) {
         log::info!("endpoints: first media fetch rewritten to {rewritten}");
      }
   })
}

/// The signed-in account a user image belongs to. The account switcher shows
/// every account's avatar while another one is on screen, and the server list
/// every account's servers and unread DMs.
fn signed_in_owner(url: &str) -> Option<servers::Identity> {
   let path = url.strip_prefix("https://cdn.discordapp.com/")?;
   let mut parts = path.split('/');
   let user = match parts.next()? {
      kind @ ("avatars" | "banners" | "channel-icons") => {
         let id = parts.next()?;
         let own = id.parse().ok().and_then(servers::identity_of_user);
         if own.is_none() && kind != "banners" {
            let user = crate::account_dms::picture_owner(id.parse().ok()?)?;
            return Some(servers::identity_of_user(user).unwrap_or(servers::Identity::Discord));
         }
         id
      },
      "guilds" => parts.nth(2)?,
      "icons" => {
         let guild = parts.next()?.parse().ok()?;
         let user = crate::account_servers::owner(guild)?;
         // every account of another server is linked to it.
         return Some(servers::identity_of_user(user).unwrap_or(servers::Identity::Discord));
      },
      _ => return None,
   };
   servers::identity_of_user(user.parse().ok()?)
}

const DISCORD_APP_ASSETS: [&str; 2] = [
   "https://cdn.discordapp.com/app-assets/",
   "https://cdn.discordapp.com/app-icons/",
];

fn external_url(url: &str) -> Option<String> {
   let rest = url.strip_prefix("https://")?;
   let (host, rest) = rest.split_once('/')?;
   let image_proxy = host == "media.discordapp.net"
      || host
         .strip_prefix("images-ext-")
         .and_then(|shard| shard.strip_suffix(".discordapp.net"))
         .is_some_and(|shard| !shard.is_empty() && shard.bytes().all(|byte| byte.is_ascii_digit()));
   if !image_proxy {
      return None;
   }
   let rest = rest.strip_prefix("external/")?;
   let (_, rest) = rest.split_once('/')?;
   let (scheme, rest) = rest.split_once('/')?;
   matches!(scheme, "http" | "https").then(|| format!("{scheme}://{rest}"))
}

#[cfg(any(windows, target_os = "linux"))]
fn relayed_media(url: &str) -> Option<String> {
   crate::relay::media(url)
}

#[cfg(not(any(windows, target_os = "linux")))]
const fn relayed_media(_: &str) -> Option<String> {
   None
}

/// Options Phoenix adds for Discord's media proxy. Other hosts may refuse
/// them (fxtwitter answers 530), so they are dropped for any host that is
/// neither Discord's nor a server's CDN.
const PROXY_OPTIONS: [&str; 5] = ["format", "quality", "width", "height", "animated"];

fn without_proxy_options(url: &str) -> Option<String> {
   let (base, query) = url.split_once('?')?;
   let host = base.strip_prefix("https://")?.split('/').next()?;
   if host.ends_with(".discordapp.net") || host.ends_with(".discordapp.com") || serves_media(host) {
      return None;
   }
   let kept: Vec<&str> = query
      .split('&')
      .filter(|param| !PROXY_OPTIONS.contains(&param.split('=').next().unwrap_or(param)))
      .collect();
   if kept.len() == query.split('&').count() {
      return None;
   }
   Some(if kept.is_empty() {
      base.to_owned()
   } else {
      format!("{base}?{}", kept.join("&"))
   })
}

/// Whether `host` is a server's CDN, which takes the same options as
/// Discord's media proxy.
fn serves_media(host: &str) -> bool {
   servers::routes().servers().any(|(_, server)| {
      [&server.cdn, &server.media].into_iter().flatten().any(|url| {
         let rest = url.split_once("://").map_or(url.as_str(), |(_, rest)| rest);
         rest.split('/').next() == Some(host)
      })
   })
}

#[derive(serde::Deserialize)]
struct PluginStore {
   #[serde(default)]
   decorations: std::collections::HashMap<String, String>,
}

fn decoration_url(url: &str, cdn: &str) -> Option<String> {
   let rest = url.strip_prefix("https://cdn.discordapp.com/media/v1/collectibles-shop/")?;
   let sku = rest.split('/').next()?;
   let path = phoenix_runtime::state()?.storage_path("spacebar");
   let store = read_json::<PluginStore>(&path)?;
   let asset = store.decorations.get(sku)?;
   asset
      .bytes()
      .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
      .then(|| format!("{cdn}/avatar-decoration-presets/{asset}.png"))
}

static LOGGED_MEDIA: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn read_json<T: serde::de::DeserializeOwned>(path: &std::path::Path) -> Option<T> {
   serde_json::from_slice(&fs::read(path).ok()?).ok()
}

/// Accounts can sit on different servers, so the gateway goes through the
/// local relay, which picks the server from the token in IDENTIFY. The origin
/// stays Discord's: Discord refuses logins from any other (50067) and Spacebar
/// never checks it.
fn relayed() -> Target {
   let routes = servers::routes();
   let login = routes.login().map(|server| Target {
      api: server.api.clone(),
      origin: String::new(),
      gateway: String::new(),
   });
   let base = login.unwrap_or_else(|| Target {
      api: servers::DISCORD_API.to_owned(),
      origin: servers::DISCORD_ORIGIN.to_owned(),
      gateway: String::new(),
   });
   #[cfg(any(windows, target_os = "linux"))]
   let relay = crate::relay::gateway();
   #[cfg(not(any(windows, target_os = "linux")))]
   let relay = None;
   let gateway = relay.unwrap_or_else(|| {
      log::warn!("endpoints: no built-in relay, expecting one at {}", servers::RELAY_GATEWAY);
      servers::RELAY_GATEWAY.to_owned()
   });
   log::info!("endpoints: several servers, the gateway goes through the local relay");
   Target {
      origin: servers::DISCORD_ORIGIN.to_owned(),
      gateway,
      ..base
   }
}

pub fn install(image: &Image<'static>) {
   let target = relayed();
   let found = match sunbird::endpoints(image) {
      Ok(found) if sunbird::endpoints_hookable(image, found.func) => found,
      Ok(found) => {
         log::warn!(
            "endpoints: prologue changed @ {:#x}, staying on Discord",
            found.func
         );
         return;
      },
      Err(err) => {
         log::warn!("endpoints: {err}, staying on Discord");
         return;
      },
   };
   let api = target.api.clone();
   // SAFETY: the located function, of the kind `alloc` says.
   let strings = unsafe {
      if found.alloc {
         Strings::Alloc(std::mem::transmute::<usize, AllocFn>(found.string_from))
      } else {
         Strings::From(std::mem::transmute::<usize, StringFromFn>(found.string_from))
      }
   };
   let _ = INSTALLED.set(Installed {
      strings,
      target,
   });
   let trampoline = match unsafe {
      image.hook_entry(
         found.func,
         for_stack as *const () as usize,
      )
   } {
      Ok(trampoline) => trampoline,
      Err(err) => {
         log::warn!("endpoints: {err}, staying on Discord");
         return;
      },
   };
   let _ = ORIGINAL.set(unsafe { std::mem::transmute::<usize, ForStackFn>(trampoline) });
   match sunbird::preferred_regions_skip(image)
      .and_then(|je| unsafe { image.write_code(je, &[0xEB]) }.map_err(|err| err.to_string()))
   {
      Ok(()) => log::info!("endpoints: voice state updates leave out preferred_regions"),
      Err(err) => log::warn!("endpoints: preferred_regions stays in voice state updates: {err}"),
   }
   match sunbird::dave_downgrade_allow(image)
      .and_then(|jne| unsafe { image.write_code(jne, &[0xEB]) }.map_err(|err| err.to_string()))
   {
      Ok(()) => log::info!("endpoints: voice accepts DAVE protocol version 0"),
      Err(err) => log::warn!("endpoints: voice still refuses DAVE version 0: {err}"),
   }
   match install_token_user_id(image) {
      Ok(()) => log::info!("endpoints: user IDs are read from JWT tokens too"),
      Err(err) => log::warn!("endpoints: JWT tokens name no user: {err}"),
   }
   log::info!("endpoints: hooked @ {:#x} for {api}", found.func);
}

#[repr(C)]
#[derive(Clone, Copy)]
struct UserId {
   tag: u64,
   id: u64,
}

type TokenUserIdFn = unsafe fn(*const *const u8) -> UserId;

struct TokenParser {
   original: TokenUserIdFn,
   data: usize,
   len: usize,
}

static TOKEN_PARSER: OnceLock<TokenParser> = OnceLock::new();

fn install_token_user_id(image: &Image<'static>) -> Result<(), String> {
   let found = sunbird::token_user_id(image)?;
   if !found.prologue.at(image, found.func) {
      return Err(format!("prologue changed @ {:#x}", found.func));
   }
   let trampoline = unsafe {
      image.hook_entry(
         found.func,
         token_user_id as *const () as usize,
      )
   }
   .map_err(|err| err.to_string())?;
   let _ = TOKEN_PARSER.set(TokenParser {
      original: unsafe { std::mem::transmute::<usize, TokenUserIdFn>(trampoline) },
      data: found.data,
      len: found.len,
   });
   Ok(())
}

unsafe fn token_user_id(token: *const *const u8) -> UserId {
   let parser = TOKEN_PARSER.wait();
   let parsed = unsafe { (parser.original)(token) };
   if parsed.tag == 1 || token.is_null() {
      return parsed;
   }
   let jwt = std::panic::catch_unwind(|| {
      let word = |at: usize| {
         Some(usize::from_le_bytes(
            x86::read_memory(at, 8)?.try_into().ok()?,
         ))
      };
      let inner = word(token as usize)?;
      let data = word(inner + parser.data)?;
      let len = word(inner + parser.len)?;
      if len == 0 || len > MAX_URL {
         return None;
      }
      servers::jwt_user_id(&x86::read_memory(data, len)?)
   });
   match jwt {
      Ok(Some(id)) => UserId { tag: 1, id },
      _ => parsed,
   }
}

fn read_string(slot: usize) -> Option<Vec<u8>> {
   let bytes = x86::read_memory(slot, SLOT_SIZE)?;
   let words: Vec<usize> = bytes
      .as_chunks::<{ size_of::<usize>() }>()
      .0
      .iter()
      .map(|word| usize::from_le_bytes(*word))
      .collect();
   if words.len() != 3 {
      return None;
   }
   (0..3).find_map(|at| {
      let data = words[at];
      let len = words
         .iter()
         .enumerate()
         .filter(|&(other, &len)| other != at && len > 0 && len <= MAX_URL)
         .map(|(_, &len)| len)
         .min()?;
      x86::read_memory(data, len).filter(|bytes| bytes.len() == len)
   })
}

extern "C" fn for_stack(out: *mut u8, stack: u8) -> *mut u8 {
   let original = ORIGINAL.wait();
   let out = unsafe { original(out, stack) };
   if let Some(installed) = INSTALLED.get() {
      rewrite(out, installed);
   }
   out
}

fn rewrite(out: *mut u8, installed: &Installed) {
   let slots: Vec<Option<Vec<u8>>> = (0..SLOTS)
      .map(|index| read_string(out as usize + index * SLOT_SIZE))
      .collect();
   let find = |want: &[u8]| slots.iter().position(|slot| slot.as_deref() == Some(want));
   let api = slots.iter().position(|slot| {
      slot
         .as_deref()
         .is_some_and(|text| text.starts_with(b"https://") && text.ends_with(API_SUFFIX))
   });
   let origin = api
      .and_then(|index| slots[index].as_deref())
      .and_then(|text| find(&text[..text.len() - API_SUFFIX.len()]));
   let target = &installed.target;
   let plan = [
      (api, target.api.as_str()),
      (origin, target.origin.as_str()),
      (find(GATEWAY), target.gateway.as_str()),
      (find(REMOTE_AUTH), NO_REMOTE_AUTH),
   ];
   if plan.iter().any(|(slot, _)| slot.is_none()) {
      let seen: Vec<String> = (0..SLOTS)
         .map(|index| {
            let at = out as usize + index * SLOT_SIZE;
            let words = x86::read_memory(at, SLOT_SIZE).unwrap_or_default();
            let text = slots[index].as_deref().map_or_else(
               || "?".to_owned(),
               |text| String::from_utf8_lossy(text).into_owned(),
            );
            format!("{index}: {words:02x?} {text}")
         })
         .collect();
      log::error!(
         "endpoints: the endpoint table changed shape, staying on Discord ({})",
         seen.join("; ")
      );
      return;
   }
   for (slot, value) in plan {
      let Some(slot) = slot else {
         continue;
      };
      let Some(fresh) = installed.strings.make(value) else {
         log::error!("endpoints: Discord could not make room for {value}");
         continue;
      };
      unsafe { ptr::write_unaligned(out.add(slot * SLOT_SIZE).cast::<[usize; 3]>(), fresh) };
   }
   log::info!("endpoints: API {}, gateway {}", target.api, target.gateway);
}

#[cfg(test)]
mod tests {
   use super::{external_url, without_proxy_options};

   #[test]
   fn drops_proxy_options_on_other_hosts() {
      assert_eq!(
         without_proxy_options(
            "https://gif.fxtwitter.com/tweet_video/a.webp?format=webp&width=386&height=330"
         )
         .as_deref(),
         Some("https://gif.fxtwitter.com/tweet_video/a.webp")
      );
      assert_eq!(
         without_proxy_options("https://example.test/a.gif?ex=1&hm=2&animated=true").as_deref(),
         Some("https://example.test/a.gif?ex=1&hm=2")
      );
      assert_eq!(without_proxy_options("https://example.test/a.gif?ex=1"), None);
      assert_eq!(
         without_proxy_options("https://media.discordapp.net/attachments/1/2/a.png?width=10"),
         None
      );
   }

   #[test]
   fn unwraps_discord_external_image_proxies() {
      for host in [
         "media.discordapp.net",
         "images-ext-1.discordapp.net",
         "images-ext-2.discordapp.net",
      ] {
         let url = format!(
            "https://{host}/external/hash/https/images.example.test/image.png?width=320"
         );
         assert_eq!(
            external_url(&url).as_deref(),
            Some("https://images.example.test/image.png?width=320")
         );
      }
   }

   #[test]
   fn ignores_unrelated_or_malformed_external_urls() {
      for url in [
         "https://cdn.discordapp.com/external/hash/https/example.test/image.png",
         "https://images-ext-one.discordapp.net/external/hash/https/example.test/image.png",
         "https://images-ext-1.discordapp.net/external/hash/ftp/example.test/image.png",
         "http://images-ext-1.discordapp.net/external/hash/https/example.test/image.png",
      ] {
         assert_eq!(external_url(url), None);
      }
   }
}
