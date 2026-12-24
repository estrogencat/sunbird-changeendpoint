use std::{
   collections::{BTreeMap, BTreeSet, HashMap, HashSet},
   fs,
   path::{Path, PathBuf},
   sync::{Arc, LazyLock, Mutex, PoisonError},
   time::SystemTime,
};

pub const DISCORD_API: &str = "https://discord.com/api/v9";
pub const DISCORD_ORIGIN: &str = "https://discord.com";
pub const RELAY_GATEWAY: &str = "ws://127.0.0.1:8099/g";
const DISCORD_GATEWAY: &str = "wss://gateway.discord.gg";
const DISCORD_APIS: [&str; 6] = [
   "https://discord.com/api/v9",
   "https://discord.com/api/v10",
   "https://ptb.discord.com/api/v9",
   "https://canary.discord.com/api/v9",
   "https://discordapp.com/api/v9",
   "https://discord.com/api",
];

#[derive(serde::Deserialize, serde::Serialize, Clone, Debug, PartialEq, Eq)]
pub struct Server {
   #[serde(default, skip_serializing_if = "Option::is_none")]
   pub name: Option<String>,
   pub api: String,
   pub gateway: String,
   #[serde(default, skip_serializing_if = "Option::is_none")]
   pub origin: Option<String>,
   #[serde(default, skip_serializing_if = "Option::is_none")]
   pub cdn: Option<String>,
   #[serde(default, skip_serializing_if = "Option::is_none")]
   pub media: Option<String>,
}

/// What the Servers page edits, kept in `sunbird/servers.json`.
#[derive(serde::Deserialize, serde::Serialize, Default, Clone)]
pub struct Config {
   #[serde(default)]
   pub custom: BTreeMap<String, Server>,
   #[serde(default)]
   pub accounts: BTreeMap<String, String>,
   #[serde(default, skip_serializing_if = "Option::is_none")]
   pub login: Option<String>,
   /// Servers whose activity switch was flipped from its default.
   #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
   pub activities: BTreeMap<String, bool>,
   #[serde(default)]
   pub tweaks: Tweaks,
   /// Accounts whose link was taken away, which may go nowhere until they log
   /// in again.
   #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
   pub unlinked: BTreeSet<String>,
   /// Set once the links were lost, when an account without one could be on
   /// any server.
   #[serde(default, skip_serializing_if = "std::ops::Not::not")]
   pub lost: bool,
}

impl Config {
   /// Takes away the account's link to its server.
   pub fn unlink(&mut self, account: &str) {
      if self.accounts.remove(account).is_some() {
         self.unlinked.insert(account.to_owned());
      }
   }

   /// Forgets a server added by address, and the links to it.
   pub fn remove_server(&mut self, key: &str) {
      self.custom.remove(key);
      let on_it: Vec<String> = self
         .accounts
         .iter()
         .filter(|(_, linked)| *linked == key)
         .map(|(account, _)| account.clone())
         .collect();
      for account in on_it {
         self.unlink(&account);
      }
      if self.login.as_deref() == Some(key) {
         self.login = None;
      }
   }
}

/// Changes to what Spacebar servers send and expect, all on by default.
#[derive(serde::Deserialize, serde::Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(default)]
#[expect(clippy::struct_excessive_bools, reason = "one switch each on the Servers page")]
pub struct Tweaks {
   pub boosts: bool,
   pub verified: bool,
   pub claimed: bool,
   pub announce: bool,
   pub upload_limit: bool,
}

impl Default for Tweaks {
   fn default() -> Self {
      Self {
         boosts: true,
         verified: true,
         claimed: true,
         announce: true,
         upload_limit: true,
      }
   }
}

/// What the Spacebar plugin kept before the Servers page, read once to carry
/// it over.
#[derive(serde::Deserialize, Default)]
struct PluginStored {
   #[serde(default)]
   servers: HashMap<String, Server>,
   #[serde(default)]
   accounts: BTreeMap<String, String>,
   login: Option<String>,
}

fn builtin() -> BTreeMap<String, Server> {
   let server = |name: &str, api: &str, gateway: &str, cdn: &str, origin: &str| Server {
      name: Some(name.to_owned()),
      api: api.to_owned(),
      gateway: gateway.to_owned(),
      origin: Some(origin.to_owned()),
      cdn: Some(cdn.to_owned()),
      media: None,
   };
   BTreeMap::from([
      (
         "spacebar".to_owned(),
         server(
            "Spacebar",
            "https://api.rory.server.spacebar.chat/api/v9",
            "wss://gateway.rory.server.spacebar.chat",
            "https://cdn.rory.server.spacebar.chat",
            "https://rory.server.spacebar.chat",
         ),
      ),
      (
         "hazletbar".to_owned(),
         server(
            "Hazletbar",
            "https://api.softgaypaws.com/api/v9",
            "wss://gateway.softgaypaws.com",
            "https://cdn.softgaypaws.com",
            "https://api.softgaypaws.com",
         ),
      ),
      (
         "harmony".to_owned(),
         server(
            "Harmony",
            "https://api.harmony.melodychat.org/api/v9",
            "wss://gateway.harmony.melodychat.org",
            "https://cdn.harmony.melodychat.org",
            "https://api.harmony.melodychat.org",
         ),
      ),
      (
         "itchat".to_owned(),
         server(
            "ITChat",
            "https://muc.it-voip.4siwi.net:8097/api/v9",
            "wss://proxy.it-voip.4siwi.net:8098",
            "https://share.it-voip.4siwi.net:8099",
            "https://muc.it-voip.4siwi.net:8097",
         ),
      ),
   ])
}

#[must_use]
pub fn is_builtin(key: &str) -> bool {
   builtin().contains_key(key)
}

/// Built-in servers known to take activities. Stricter ones like Harmony close
/// the gateway over them.
const ACTIVITY_SERVERS: [&str; 3] = ["spacebar", "hazletbar", "itchat"];

#[must_use]
pub fn activity_default(key: &str) -> bool {
   ACTIVITY_SERVERS.contains(&key)
}

/// Moves accounts and settings from a server added by address to the built-in
/// one with the same API, so it isn't listed twice.
fn fold_into_builtins(config: &mut Config) {
   let builtin = builtin();
   let doubles: Vec<(String, String)> = config
      .custom
      .iter()
      .filter_map(|(key, server)| {
         let api = server.api.trim_end_matches('/');
         let (builtin_key, _) = builtin.iter().find(|(_, known)| known.api == api)?;
         Some((key.clone(), builtin_key.clone()))
      })
      .collect();
   for (custom, builtin_key) in doubles {
      config.custom.remove(&custom);
      for server in config.accounts.values_mut() {
         if *server == custom {
            server.clone_from(&builtin_key);
         }
      }
      if config.login.as_ref() == Some(&custom) {
         config.login = Some(builtin_key.clone());
      }
      if let Some(on) = config.activities.remove(&custom) {
         config.activities.insert(builtin_key, on);
      }
   }
}

#[derive(Default)]
pub struct Routes {
   servers: BTreeMap<String, Server>,
   accounts: HashMap<u64, String>,
   linked: Vec<(u64, String)>,
   /// Accounts whose server is gone.
   homeless: HashSet<u64>,
   lost: bool,
   login: Option<String>,
   activities: BTreeMap<String, bool>,
   tweaks: Tweaks,
}

impl Routes {
   fn of(config: Config) -> Self {
      let mut servers = builtin();
      for (key, server) in config.custom {
         if let (false, Some(server)) = (servers.contains_key(&key), usable(server)) {
            servers.insert(key, server);
         }
      }
      let (linked, gone): (Vec<_>, Vec<_>) = config
         .accounts
         .into_iter()
         .filter_map(|(id, key)| Some((id.parse::<u64>().ok()?, key)))
         .partition(|(_, key)| servers.contains_key(key));
      Self {
         accounts: linked.iter().cloned().collect(),
         linked,
         homeless: config
            .unlinked
            .iter()
            .filter_map(|id| id.parse().ok())
            .chain(gone.into_iter().map(|(id, _)| id))
            .collect(),
         lost: config.lost,
         login: config.login.filter(|key| servers.contains_key(key)),
         activities: config.activities,
         tweaks: config.tweaks,
         servers,
      }
   }

   #[must_use]
   pub const fn tweaks(&self) -> Tweaks {
      self.tweaks
   }

   pub fn servers(&self) -> impl Iterator<Item = (&str, &Server)> {
      self
         .servers
         .iter()
         .map(|(key, server)| (key.as_str(), server))
   }

   #[must_use]
   pub fn server(&self, key: &str) -> Option<&Server> {
      self.servers.get(key)
   }

   /// Accounts and the server each one is on, by user ID.
   #[must_use]
   pub fn linked(&self) -> &[(u64, String)] {
      &self.linked
   }

   /// The server key new logins go to, `discord` included.
   #[must_use]
   pub fn login_key(&self) -> String {
      self.login_choices().1
   }

   #[must_use]
   pub fn login(&self) -> Option<&Server> {
      self.servers.get(self.login.as_deref()?)
   }

   /// The servers new logins can go to, as `(value, label)`, and the chosen one.
   #[must_use]
   pub fn login_choices(&self) -> (Vec<(String, String)>, String) {
      let mut choices: Vec<(String, String)> = self
         .servers
         .iter()
         .map(|(key, server)| {
            (
               key.clone(),
               server.name.clone().unwrap_or_else(|| key.clone()),
            )
         })
         .collect();
      choices.sort();
      choices.push(("discord".to_owned(), "Discord".to_owned()));
      let chosen = self.login.clone().unwrap_or_else(|| "discord".to_owned());
      (choices, chosen)
   }

   /// Whether the server gets activities. Servers added by address start
   /// without.
   #[must_use]
   pub fn shows_activity(&self, key: &str) -> bool {
      self
         .activities
         .get(key)
         .copied()
         .unwrap_or_else(|| activity_default(key))
   }

   #[must_use]
   pub fn of_user(&self, id: u64) -> Option<&Server> {
      self.servers.get(self.accounts.get(&id)?)
   }

   /// The server account `id` is on, or `None` when that isn't known and its
   /// token must stay here. Accounts from before there were links are on the
   /// built-in Spacebar server.
   #[must_use]
   pub fn home(&self, id: u64) -> Option<&Server> {
      self
         .of_user(id)
         .or_else(|| (!self.lost && !self.homeless.contains(&id)).then(legacy).flatten())
   }

   fn apis(&self) -> impl Iterator<Item = &str> {
      self.servers.values().map(|server| server.api.as_str())
   }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Identity {
   Discord,
   Jwt(u64),
   Unreadable,
}

pub enum Route {
   Keep,
   Rewrite(String),
   Block,
}

static FALLBACK: LazyLock<Option<Server>> = LazyLock::new(|| builtin().remove("spacebar"));
static ROUTES: Mutex<Option<(Option<SystemTime>, Arc<Routes>)>> = Mutex::new(None);
static ACTIVE: Mutex<Option<(Option<SystemTime>, Option<u64>)>> = Mutex::new(None);
static VIEWER: Mutex<Option<Identity>> = Mutex::new(None);
static SEEN: Mutex<BTreeMap<u64, Identity>> = Mutex::new(BTreeMap::new());

/// Sunbird's folder, or the working directory's in tests.
fn home() -> PathBuf {
   crate::host().map_or_else(PathBuf::new, |host| (host.home)())
}

fn notify() {
   if let Some(host) = crate::host() {
      (host.changed)();
   }
}

fn viewer_file() -> PathBuf {
   home().join("viewer")
}

/// The account last on screen, remembered across restarts so images load
/// from its server before it fetches any history.
fn viewer() -> Option<Identity> {
   let mut current = VIEWER.lock().unwrap_or_else(PoisonError::into_inner);
   if current.is_none() {
      *current = fs::read_to_string(viewer_file())
         .ok()
         .and_then(|text| match text.trim() {
            "discord" => Some(Identity::Discord),
            id => id.parse().ok().map(Identity::Jwt),
         });
   }
   *current
}

fn storage_file() -> PathBuf {
   home().join("storage").join("spacebar.json")
}

fn modified(path: &Path) -> Option<SystemTime> {
   fs::metadata(path).and_then(|meta| meta.modified()).ok()
}

fn config_file() -> PathBuf {
   home().join("servers.json")
}

/// The plugin's servers, links and login choice, the first time Sunbird runs
/// with the Servers page.
fn carried_over() -> Config {
   let stored = fs::read(storage_file())
      .ok()
      .and_then(|bytes| serde_json::from_slice::<PluginStored>(&bytes).ok())
      .unwrap_or_default();
   let builtin = builtin();
   Config {
      custom: stored
         .servers
         .into_iter()
         .filter(|(key, _)| !builtin.contains_key(key))
         .collect(),
      accounts: stored.accounts,
      login: stored.login,
      // Only the plugin's accounts can be older than their links.
      lost: !storage_file().exists(),
      ..Config::default()
   }
}

/// The saved config, or an empty one that trusts no account without a link
/// when it doesn't read.
fn parse(bytes: &[u8]) -> Config {
   // Notepad and PowerShell put a mark first that JSON has no place for.
   let text = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
   serde_json::from_slice(text).unwrap_or_else(|err| {
      log::warn!("servers: servers.json is unreadable ({err}), starting empty");
      Config {
         lost: true,
         ..Config::default()
      }
   })
}

#[must_use]
pub fn config() -> Config {
   let mut config = fs::read(config_file()).map_or_else(|_| carried_over(), |bytes| parse(&bytes));
   fold_into_builtins(&mut config);
   config
}

static WRITING: Mutex<()> = Mutex::new(());

/// Changes the saved config. Routing picks the change up on its next request.
pub fn update(change: impl FnOnce(&mut Config)) -> std::io::Result<()> {
   let _writing = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
   let mut config = config();
   change(&mut config);
   let path = config_file();
   if let Some(dir) = path.parent() {
      fs::create_dir_all(dir)?;
   }
   let staged = path.with_extension("json.tmp");
   fs::write(
      &staged,
      serde_json::to_vec_pretty(&config).map_err(std::io::Error::other)?,
   )?;
   fs::rename(&staged, &path)?;
   *ROUTES.lock().unwrap_or_else(PoisonError::into_inner) = None;
   notify();
   Ok(())
}

fn usable(mut server: Server) -> Option<Server> {
   let web = |url: &str| url.starts_with("https://") || url.starts_with("http://");
   let socket = |url: &str| url.starts_with("wss://") || url.starts_with("ws://");
   if !web(&server.api) || !socket(&server.gateway) {
      return None;
   }
   server.api = server.api.trim_end_matches('/').to_owned();
   server.gateway = server.gateway.trim_end_matches('/').to_owned();
   Some(server)
}

pub fn routes() -> Arc<Routes> {
   let path = config_file();
   let stamp = modified(&path);
   let mut cache = ROUTES.lock().unwrap_or_else(PoisonError::into_inner);
   if let Some((seen, routes)) = cache.as_ref()
      && *seen == stamp
   {
      return routes.clone();
   }
   let routes = Arc::new(Routes::of(config()));
   *cache = Some((stamp, routes.clone()));
   routes
}

/// Links the account a login answered with to the server it logged in to.
pub fn record_login(token: &str, server: &str) {
   let Identity::Jwt(id) = identity(token) else {
      return;
   };
   match update(|config| {
      let id = id.to_string();
      config.unlinked.remove(&id);
      config.accounts.insert(id, server.to_owned());
   }) {
      Ok(()) => log::info!("servers: account {id} is on {server}"),
      Err(err) => log::warn!("servers: could not link account {id}: {err}"),
   }
}

/// The server key a login request goes to, when `url` is one. `None` for
/// requests that carry a token.
#[must_use]
pub fn login_target(method: &str, url: &str, authorization: Option<&str>) -> Option<String> {
   let routes = routes();
   if authorization.is_some() || !method.eq_ignore_ascii_case("POST") {
      return None;
   }
   let rest = api_rest(url, &routes)?;
   if !rest.starts_with("/auth/") {
      return None;
   }
   let key = routes.login_key();
   (key != "discord" && routes.server(&key).is_some()).then_some(key)
}

/// The account the platform says is on screen.
fn front() -> Option<Identity> {
   (crate::host()?.front)()
}

/// The account on screen.
#[must_use]
pub fn viewing() -> Option<Identity> {
   viewer()
}

/// The built-in Spacebar server, for accounts from before there were links.
fn legacy<'a>() -> Option<&'a Server> {
   FALLBACK.as_ref()
}

fn active_user() -> Option<u64> {
   #[derive(serde::Deserialize)]
   struct Session {
      user_id: Option<String>,
   }
   let path = (crate::host()?.session)()?;
   let stamp = modified(&path);
   let mut cache = ACTIVE.lock().unwrap_or_else(PoisonError::into_inner);
   if let Some((seen, user)) = cache.as_ref()
      && *seen == stamp
   {
      return *user;
   }
   let user = fs::read(&path)
      .ok()
      .and_then(|bytes| serde_json::from_slice::<Session>(&bytes).ok())
      .and_then(|session| session.user_id?.parse().ok());
   *cache = Some((stamp, user));
   user
}

#[must_use]
pub fn bare_token(authorization: &str) -> &str {
   authorization
      .strip_prefix("Bearer ")
      .or_else(|| authorization.strip_prefix("Bot "))
      .unwrap_or(authorization)
      .trim()
}

/// Notes whose account each signed-in user is, so a switch to one can pick
/// its image server before it loads anything.
fn remember(authorization: &str, who: Identity) {
   let user = match who {
      Identity::Jwt(id) => Some(id),
      Identity::Discord => discord_user_id(bare_token(authorization)),
      Identity::Unreadable => None,
   };
   if let Some(user) = user {
      SEEN.lock().unwrap_or_else(PoisonError::into_inner).insert(user, who);
   }
}

/// Discord tokens open with the user ID in base64.
#[must_use]
pub fn discord_user_id(token: &str) -> Option<u64> {
   let first = token.split('.').next()?;
   std::str::from_utf8(&base64url(first.as_bytes())?).ok()?.parse().ok()
}

/// Whose account `user` is, once it is linked or has made a request.
pub fn identity_of_user(user: u64) -> Option<Identity> {
   if routes().accounts.contains_key(&user) {
      return Some(Identity::Jwt(user));
   }
   SEEN.lock().unwrap_or_else(PoisonError::into_inner).get(&user).copied()
}

/// The middle of a [`disguise`]d token, which no Discord token has.
const DISGUISE: &str = "sunbird";

fn to_base64url(bytes: &[u8]) -> String {
   const LETTERS: &[u8; 64] =
      b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
   let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
   for chunk in bytes.chunks(3) {
      let word = chunk
         .iter()
         .enumerate()
         .fold(0u32, |word, (at, &byte)| word | u32::from(byte) << (16 - 8 * at));
      for at in 0..=chunk.len() {
         out.push(char::from(LETTERS[(word >> (18 - 6 * at)) as usize & 63]));
      }
   }
   out
}

/// A Spacebar `token` in the shape of a Discord one, which opens with the
/// user's id, or `None` when it isn't Spacebar's or already is.
#[must_use]
pub fn disguise(token: &str) -> Option<String> {
   if undisguised(token).is_some() {
      return None;
   }
   let Identity::Jwt(id) = identity(token) else {
      return None;
   };
   let user = to_base64url(id.to_string().as_bytes());
   Some(format!("{user}.{DISGUISE}.{}", token.replace('.', "~")))
}

/// The token inside a [`disguise`]d one.
#[must_use]
pub fn undisguised(token: &str) -> Option<String> {
   let mut parts = token.splitn(3, '.');
   let (_, middle, inner) = (parts.next()?, parts.next()?, parts.next()?);
   (middle == DISGUISE).then(|| inner.replace('~', "."))
}

/// A gateway payload with its token undisguised, or `None` when it has none.
#[must_use]
pub fn undisguised_payload(payload: &[u8]) -> Option<Vec<u8>> {
   let marker = format!(".{DISGUISE}.");
   if !payload.windows(marker.len()).any(|window| window == marker.as_bytes()) {
      return None;
   }
   let mut value = serde_json::from_slice::<serde_json::Value>(payload).ok()?;
   let token = value.get_mut("d")?.get_mut("token")?;
   *token = serde_json::Value::String(undisguised(token.as_str()?)?);
   serde_json::to_vec(&value).ok()
}

/// Whether `url` is on a known Spacebar server's API.
#[must_use]
pub fn is_spacebar(url: &str) -> bool {
   routes()
      .apis()
      .any(|api| {
         url.strip_prefix(api).is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', '?']))
      })
}

pub fn identity(authorization: &str) -> Identity {
   if let Some(token) = undisguised(bare_token(authorization)) {
      return identity(&token);
   }
   let token = bare_token(authorization);
   let mut parts = token.split('.');
   let header = parts.next().unwrap_or_default();
   let is_jwt = base64url(header.as_bytes())
      .is_some_and(|json| serde_json::from_slice::<JwtHeader>(&json).is_ok());
   if !is_jwt {
      return Identity::Discord;
   }
   jwt_user_id(token.as_bytes()).map_or(Identity::Unreadable, Identity::Jwt)
}

#[derive(serde::Deserialize)]
struct JwtHeader {
   #[serde(rename = "alg")]
   _alg: String,
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum Snowflake {
   Text(String),
   Number(u64),
}

#[derive(serde::Deserialize)]
struct Claims {
   id: Snowflake,
}

#[must_use]
pub fn jwt_user_id(token: &[u8]) -> Option<u64> {
   let mut parts = token.split(|&byte| byte == b'.');
   let (_, payload, _) = (parts.next()?, parts.next()?, parts.next()?);
   if parts.next().is_some() {
      return None;
   }
   match serde_json::from_slice::<Claims>(&base64url(payload)?)
      .ok()?
      .id
   {
      Snowflake::Text(id) => id.parse().ok(),
      Snowflake::Number(id) => Some(id),
   }
}

#[must_use]
pub fn base64url(text: &[u8]) -> Option<Vec<u8>> {
   let value = |byte: u8| match byte {
      b'A'..=b'Z' => Some(byte - b'A'),
      b'a'..=b'z' => Some(byte - b'a' + 26),
      b'0'..=b'9' => Some(byte - b'0' + 52),
      b'-' | b'+' => Some(62),
      b'_' | b'/' => Some(63),
      _ => None,
   };
   let mut out = Vec::with_capacity(text.len() * 3 / 4);
   let mut acc = 0u32;
   let mut bits = 0;
   for &byte in text.iter().take_while(|&&byte| byte != b'=') {
      acc = ((acc << 6) | u32::from(value(byte)?)) & 0xFF_FFFF;
      bits += 6;
      if bits >= 8 {
         bits -= 8;
         out.push((acc >> bits).to_le_bytes()[0]);
      }
   }
   Some(out)
}

fn api_rest<'a>(url: &'a str, routes: &Routes) -> Option<&'a str> {
   DISCORD_APIS
      .into_iter()
      .chain(routes.apis())
      .filter(|base| {
         url.strip_prefix(base)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', '?']))
      })
      .max_by_key(|base| base.len())
      .map(|base| &url[base.len()..])
}

/// What `url` asks an API for, past its address.
#[must_use]
pub fn rest_of(url: &str) -> Option<String> {
   api_rest(url, &routes()).map(str::to_owned)
}

/// Makes `viewer` the account whose server images come from.
pub fn set_viewer(viewer: Identity) {
   if viewer == Identity::Unreadable {
      return;
   }
   let changed = VIEWER
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .replace(viewer)
      != Some(viewer);
   if changed {
      let text = if let Identity::Jwt(id) = viewer {
         log::info!("servers: viewing account {id}");
         id.to_string()
      } else {
         log::info!("servers: viewing a Discord account");
         "discord".to_owned()
      };
      let _ = fs::write(viewer_file(), text);
      notify();
   }
}

/// The account on screen loads message history, so its token names the
/// account whose server the images come from before any switch does.
fn loads_history(method: &str, rest: &str) -> bool {
   method.eq_ignore_ascii_case("GET")
      && rest
         .split('?')
         .next()
         .and_then(|path| path.strip_prefix("/channels/"))
         .and_then(|path| path.strip_suffix("/messages"))
         .is_some_and(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
}

pub fn route(method: &str, url: &str, authorization: Option<&str>) -> Route {
   let routes = routes();
   let Some(rest) = api_rest(url, &routes) else {
      return Route::Keep;
   };
   let who = authorization.map(identity);
   if let (Some(authorization), Some(who)) = (authorization, who) {
      remember(authorization, who);
   }
   if let Some(viewer @ (Identity::Discord | Identity::Jwt(_))) = who
      && loads_history(method, rest)
   {
      if let Some(host) = crate::host() {
         (host.history_loaded)(viewer);
      }
      // the account switched from may still load some after the switch.
      if front().is_none_or(|front| front == viewer) {
         set_viewer(viewer);
      }
   }
   let base = match who {
      // a login nobody picked a server for is Discord's, never sent elsewhere.
      None => routes
         .login()
         .map_or(DISCORD_API, |server| server.api.as_str()),
      Some(Identity::Discord) => DISCORD_API,
      Some(Identity::Jwt(id)) => {
         let Some(server) = routes.home(id) else {
            log::warn!("servers: an account with no known server made a request, blocked");
            return Route::Block;
         };
         server.api.as_str()
      },
      Some(Identity::Unreadable) => {
         log::warn!("servers: a request carried an unreadable token, blocked");
         return Route::Block;
      },
   };
   let moved = match who {
      Some(Identity::Jwt(id)) => crate::profile::moved(id, method, rest),
      _ => None,
   };
   let next = format!("{base}{}", moved.as_deref().unwrap_or(rest));
   if next == url {
      Route::Keep
   } else {
      Route::Rewrite(next)
   }
}

pub struct Gateway {
   pub url: String,
   /// Spacebar servers get payloads trimmed to their schemas.
   pub spacebar: bool,
   pub takes: Takes,
}

/// What a server takes in a presence.
#[derive(Clone, Copy, Debug)]
pub struct Takes {
   pub activities: bool,
   /// Refuses an activity without `created_at`, which others refuse on some.
   pub dates: bool,
}

/// The gateway the account behind `token` connects to, or `None` when no
/// known server holds it.
#[must_use]
pub fn gateway_for(token: &str) -> Option<Gateway> {
   match identity(token) {
      Identity::Discord => Some(Gateway {
         url: DISCORD_GATEWAY.to_owned(),
         spacebar: false,
         takes: Takes {
            activities: true,
            dates: false,
         },
      }),
      Identity::Jwt(id) => {
         let routes = routes();
         let key = routes.accounts.get(&id);
         Some(Gateway {
            url: routes.home(id)?.gateway.clone(),
            spacebar: true,
            takes: Takes {
               activities: key.is_none_or(|key| routes.shows_activity(key)),
               dates: key.is_some_and(|key| key == "harmony"),
            },
         })
      },
      Identity::Unreadable => None,
   }
}

/// The server `identity`'s images come from, `None` for Discord's.
#[must_use]
pub fn media_server_of(identity: Identity) -> Option<Server> {
   match identity {
      Identity::Jwt(id) => routes().home(id).cloned(),
      Identity::Discord | Identity::Unreadable => None,
   }
}

/// The server images of no account in particular come from, the one of the
/// account on screen.
#[must_use]
pub fn media_server() -> Option<Server> {
   if let Some(front) = front()
      && viewer() != Some(front)
   {
      log::info!("servers: images came from another account's server than the one on screen");
      set_viewer(front);
   }
   let routes = routes();
   match viewer() {
      Some(identity @ (Identity::Jwt(_) | Identity::Discord)) => return media_server_of(identity),
      Some(Identity::Unreadable) | None => {},
   }
   active_user()
      .map_or_else(|| routes.login(), |id| routes.home(id))
      .cloned()
}

#[cfg(test)]
mod tests {
   use super::*;

   fn jwt() -> String {
      let part = |json: &str| to_base64url(json.as_bytes());
      format!("{}.{}.c2ln-_", part(r#"{"alg":"ES512"}"#), part(r#"{"id":"1234567890123456789"}"#))
   }

   #[test]
   fn disguises_spacebar_tokens() {
      let token = jwt();
      let disguised = disguise(&token).unwrap();
      assert_eq!(discord_user_id(&disguised), Some(1_234_567_890_123_456_789));
      assert_eq!(disguised.split('.').count(), 3);
      assert_eq!(undisguised(&disguised), Some(token));
      assert!(identity(&disguised) == Identity::Jwt(1_234_567_890_123_456_789));
      // it is only ever put on once.
      assert_eq!(disguise(&disguised), None);
   }

   #[test]
   fn leaves_discord_tokens() {
      let token = format!("{}.abcdef.a-signature_here", to_base64url(b"80351110224678912"));
      assert_eq!(disguise(&token), None);
      assert_eq!(undisguised(&token), None);
      assert!(identity(&token) == Identity::Discord);
   }

   #[test]
   fn undisguises_payloads() {
      let disguised = disguise(&jwt()).unwrap();
      let payload = format!(r#"{{"op":2,"d":{{"token":"{disguised}","large_threshold":250}}}}"#);
      let bare = undisguised_payload(payload.as_bytes()).unwrap();
      let bare = serde_json::from_slice::<serde_json::Value>(&bare).unwrap();
      assert_eq!(bare["d"]["token"], jwt());
      assert_eq!(bare["d"]["large_threshold"], 250);
      assert_eq!(undisguised_payload(br#"{"op":1,"d":5}"#), None);
   }

   #[test]
   fn unlinked_accounts_go_nowhere() {
      let mut config = Config::default();
      config.custom.insert("mine".to_owned(), Server {
         name: None,
         api: "https://api.example.test/api/v9".to_owned(),
         gateway: "wss://gateway.example.test".to_owned(),
         origin: None,
         cdn: None,
         media: None,
      });
      for (account, server) in [("1", "mine"), ("2", "hazletbar"), ("3", "gone")] {
         config.accounts.insert(account.to_owned(), server.to_owned());
      }
      let api = |config: &Config, id| Routes::of(config.clone()).home(id).map(|server| server.api.clone());
      assert_eq!(api(&config, 1).as_deref(), Some("https://api.example.test/api/v9"));
      // its server is in no list.
      assert_eq!(api(&config, 3), None);
      // never linked, so from before there were links.
      assert_eq!(api(&config, 4), legacy().map(|server| server.api.clone()));
      config.remove_server("mine");
      config.unlink("2");
      let saved = serde_json::to_vec(&config).unwrap();
      let config = parse(&saved);
      assert_eq!(api(&config, 1), None);
      assert_eq!(api(&config, 2), None);
   }

   #[test]
   fn lost_links_are_not_guessed() {
      assert!(Routes::of(parse(b"{")).home(1).is_none());
      assert!(Routes::of(parse(b"\xEF\xBB\xBF{\"accounts\":{\"1\":\"itchat\"}}")).of_user(1).is_some());
   }

   #[test]
   fn logins_are_discords_until_a_server_is_picked() {
      let routes = Routes {
         servers: builtin(),
         ..Routes::default()
      };
      assert_eq!(routes.login_key(), "discord");
      assert!(routes.login().is_none());
   }
}
