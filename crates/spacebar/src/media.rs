//! Where images come from. Phoenix loads every picture from Discord's CDN,
//! which has none of a Spacebar server's.

use std::{
   collections::HashMap,
   fs,
   sync::atomic::{
      AtomicBool,
      Ordering,
   },
};

use crate::servers::{
   self,
   Identity,
   Kind,
};

/// Discord's image options, which only its media proxy and Spacebar's CDNs
/// take. Other hosts may refuse them (fxtwitter answers 530).
const PROXY_OPTIONS: [&str; 5] = ["format", "quality", "width", "height", "animated"];

/// Pictures of games and apps, which only Discord has.
const DISCORD_APP_ASSETS: [&str; 2] = [
   "https://cdn.discordapp.com/app-assets/",
   "https://cdn.discordapp.com/app-icons/",
];

/// The link inside one of Discord's image proxy, or `None` for any other.
#[must_use]
pub fn external_url(url: &str) -> Option<String> {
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

/// `url` without Discord's image options, or `None` when it has none or its
/// host takes them.
#[must_use]
pub fn without_proxy_options(url: &str) -> Option<String> {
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
#[must_use]
pub fn serves_media(host: &str) -> bool {
   servers::routes().servers().any(|(_, server)| {
      [&server.cdn, &server.media].into_iter().flatten().any(|url| {
         let rest = url.split_once("://").map_or(url.as_str(), |(_, rest)| rest);
         rest.split('/').next() == Some(host)
      })
   })
}

/// `url` on the CDN of its account's server. `owner` is the signed-in account
/// it belongs to, if it's known, or else it is the one's on screen.
#[must_use]
pub fn on_server(url: &str, owner: Option<Identity>) -> Option<String> {
   static LOGGED: AtomicBool = AtomicBool::new(false);
   if DISCORD_APP_ASSETS.iter().any(|prefix| url.starts_with(prefix)) {
      return None;
   }
   let server = owner.map_or_else(servers::media_server, servers::media_server_of)?;
   if server.kind == Kind::Fluxer {
      return phoenix_fluxer::media::on_server(url, &crate::fluxer::instance(&server));
   }
   let cdn = server.cdn.as_deref();
   if let Some(decoration) = decoration_url(url, cdn?) {
      return Some(decoration);
   }
   [
      ("https://cdn.discordapp.com/", cdn),
      ("https://media.discordapp.net/", server.media.as_deref().or(cdn)),
   ]
   .into_iter()
   .find_map(|(from, to)| Some(format!("{}/{}", to?, url.strip_prefix(from)?)))
   .inspect(|rewritten| {
      if !LOGGED.swap(true, Ordering::Relaxed) {
         log::info!("endpoints: first media fetch rewritten to {rewritten}");
      }
   })
}

#[derive(serde::Deserialize)]
struct PluginStore {
   #[serde(default)]
   decorations: HashMap<String, String>,
}

fn decoration_url(url: &str, cdn: &str) -> Option<String> {
   let rest = url.strip_prefix("https://cdn.discordapp.com/media/v1/collectibles-shop/")?;
   let sku = rest.split('/').next()?;
   let path = phoenix_runtime::state()?.storage_path("spacebar");
   let store = serde_json::from_slice::<PluginStore>(&fs::read(path).ok()?).ok()?;
   let asset = store.decorations.get(sku)?;
   asset
      .bytes()
      .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
      .then(|| format!("{cdn}/avatar-decoration-presets/{asset}.png"))
}
