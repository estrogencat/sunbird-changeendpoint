//! What an account's gateway says about its servers, chats and settings, and
//! which messages it wants to hear about.

use std::collections::{
   HashMap,
   HashSet,
};

use serde::{
   Deserialize,
   Deserializer,
   de::DeserializeOwned,
};
use serde_json::Value;

/// `message_notifications` levels.
const ALL: u32 = 0;
const MENTIONS: u32 = 1;
const INHERIT: u32 = 3;
/// A message sent as `@silent`.
const SILENT: u64 = 1 << 12;
/// Message types that are someone writing: a plain one, a reply, a slash
/// command, a thread's first message and a context menu command.
const WRITTEN: [u8; 5] = [0, 19, 20, 21, 23];
const DM: u8 = 1;
const GROUP: u8 = 3;
const BLOCKED: u8 = 2;
/// Longer text gets cut, as a notification shows no more.
const MOST_TEXT: usize = 500;

/// An id as Spacebar servers send it, text or a number, 0 for none.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Id(pub u64);

impl<'de> Deserialize<'de> for Id {
   fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
      Ok(Self(match Value::deserialize(from)? {
         Value::String(id) => id.parse().unwrap_or(0),
         Value::Number(id) => id.as_u64().unwrap_or(0),
         _ => 0,
      }))
   }
}

/// A field that is missing, null or not what it should be, as its default, so
/// one odd entry never costs the rest.
fn loose<'de, D: Deserializer<'de>, T: DeserializeOwned + Default>(from: D) -> Result<T, D::Error> {
   Ok(serde_json::from_value(Value::deserialize(from)?).unwrap_or_default())
}

/// A list without the entries that don't read.
fn each<'de, D: Deserializer<'de>, T: DeserializeOwned>(from: D) -> Result<Vec<T>, D::Error> {
   let Value::Array(items) = Value::deserialize(from)? else {
      return Ok(Vec::new());
   };
   Ok(items
      .into_iter()
      .filter_map(|item| serde_json::from_value(item).ok())
      .collect())
}

#[derive(Clone, Deserialize)]
pub struct User {
   pub id:            Id,
   #[serde(default, deserialize_with = "loose")]
   username:          String,
   #[serde(default, deserialize_with = "loose")]
   global_name:       Option<String>,
   #[serde(default, deserialize_with = "loose")]
   avatar:            Option<String>,
   #[serde(default, deserialize_with = "loose")]
   discriminator:     Option<String>,
}

impl User {
   fn name(&self) -> &str {
      self
         .global_name
         .as_deref()
         .filter(|name| !name.is_empty())
         .unwrap_or(&self.username)
   }
}

#[derive(Deserialize)]
struct Named {
   id:   Id,
   #[serde(default, deserialize_with = "loose")]
   name: String,
}

#[derive(Default, Deserialize)]
struct Properties {
   #[serde(default, deserialize_with = "loose")]
   name:                          Option<String>,
   #[serde(default, deserialize_with = "loose")]
   icon:                          Option<String>,
   #[serde(default, deserialize_with = "loose")]
   default_message_notifications: Option<u32>,
}

#[derive(Deserialize)]
struct ReadyGuild {
   id:         Id,
   #[serde(flatten)]
   flat:       Properties,
   #[serde(default, deserialize_with = "loose")]
   properties: Properties,
   #[serde(default, deserialize_with = "each")]
   channels:   Vec<ReadyChannel>,
   #[serde(default, deserialize_with = "each")]
   threads:    Vec<ReadyChannel>,
   #[serde(default, deserialize_with = "each")]
   roles:      Vec<Named>,
}

#[derive(Deserialize)]
struct ReadyChannel {
   id:              Id,
   #[serde(default, deserialize_with = "loose", rename = "type")]
   kind:            u8,
   #[serde(default)]
   guild_id:        Id,
   #[serde(default)]
   parent_id:       Id,
   #[serde(default, deserialize_with = "loose")]
   name:            Option<String>,
   #[serde(default, deserialize_with = "loose")]
   icon:            Option<String>,
   #[serde(default)]
   last_message_id: Id,
   #[serde(default, deserialize_with = "each")]
   recipients:      Vec<User>,
}

#[derive(Deserialize)]
struct Relationship {
   #[serde(default)]
   id:       Id,
   #[serde(default, deserialize_with = "loose", rename = "type")]
   kind:     u8,
   #[serde(default, deserialize_with = "loose")]
   nickname: Option<String>,
}

#[derive(Deserialize)]
struct ReadState {
   #[serde(default)]
   id:              Id,
   #[serde(default)]
   channel_id:      Id,
   #[serde(default)]
   last_message_id: Id,
   #[serde(default, deserialize_with = "loose")]
   mention_count:   u32,
}

#[derive(Clone, Default, Deserialize)]
struct MuteConfig {
   #[serde(default, deserialize_with = "loose")]
   end_time: Option<String>,
}

const fn inherit() -> u32 {
   INHERIT
}

const fn yes() -> bool {
   true
}

#[derive(Clone, Deserialize)]
struct Override {
   #[serde(default)]
   channel_id:            Id,
   #[serde(default, deserialize_with = "loose")]
   muted:                 bool,
   #[serde(default, deserialize_with = "loose")]
   mute_config:           Option<MuteConfig>,
   #[serde(default = "inherit")]
   message_notifications: u32,
}

/// An account's notification settings for one server, or for its direct
/// messages.
#[derive(Clone, Deserialize)]
#[expect(clippy::struct_excessive_bools, reason = "the fields servers send")]
struct Settings {
   #[serde(default)]
   guild_id:              Id,
   #[serde(default, deserialize_with = "loose")]
   muted:                 bool,
   #[serde(default, deserialize_with = "loose")]
   mute_config:           Option<MuteConfig>,
   #[serde(default = "inherit")]
   message_notifications: u32,
   #[serde(default, deserialize_with = "loose")]
   suppress_everyone:     bool,
   #[serde(default, deserialize_with = "loose")]
   suppress_roles:        bool,
   #[serde(default = "yes")]
   mobile_push:           bool,
   #[serde(default, deserialize_with = "each")]
   channel_overrides:     Vec<Override>,
}

#[derive(Default, Deserialize)]
struct UserSettings {
   #[serde(default, deserialize_with = "loose")]
   status: Option<String>,
}

#[derive(Deserialize)]
struct OwnMember {
   #[serde(default)]
   user_id: Id,
   #[serde(default, deserialize_with = "each")]
   roles:   Vec<Id>,
}

#[derive(Deserialize)]
struct Ready {
   user:                User,
   #[serde(default, deserialize_with = "each")]
   users:               Vec<User>,
   #[serde(default, deserialize_with = "each")]
   guilds:              Vec<ReadyGuild>,
   #[serde(default, deserialize_with = "loose")]
   merged_members:      Vec<Value>,
   #[serde(default, deserialize_with = "each")]
   private_channels:    Vec<ReadyChannel>,
   #[serde(default, deserialize_with = "each")]
   relationships:       Vec<Relationship>,
   #[serde(default)]
   read_state:          Value,
   #[serde(default)]
   user_guild_settings: Value,
   #[serde(default, deserialize_with = "loose")]
   user_settings:       UserSettings,
}

struct Guild {
   name:     String,
   icon:     Option<String>,
   fallback: u32,
   roles:    HashMap<u64, String>,
   mine:     Vec<u64>,
}

struct Channel {
   guild:  u64,
   kind:   u8,
   name:   String,
   icon:   Option<String>,
   parent: u64,
   last:   u64,
}

#[derive(Deserialize)]
struct Member {
   #[serde(default, deserialize_with = "loose")]
   nick:  Option<String>,
}

#[derive(Deserialize)]
struct Attachment {
   #[serde(default, deserialize_with = "loose")]
   content_type: Option<String>,
}

#[derive(Deserialize)]
pub struct Message {
   pub id:           Id,
   pub channel_id:   Id,
   #[serde(default)]
   guild_id:         Id,
   pub author:       User,
   #[serde(default, deserialize_with = "loose")]
   content:          String,
   #[serde(default, deserialize_with = "loose", rename = "type")]
   kind:             u8,
   #[serde(default, deserialize_with = "loose")]
   flags:            u64,
   #[serde(default, deserialize_with = "each")]
   mentions:         Vec<User>,
   #[serde(default, deserialize_with = "each")]
   mention_roles:    Vec<Id>,
   #[serde(default, deserialize_with = "loose")]
   mention_everyone: bool,
   #[serde(default, deserialize_with = "each")]
   attachments:      Vec<Attachment>,
   #[serde(default, deserialize_with = "each")]
   sticker_items:    Vec<Named>,
   #[serde(default, deserialize_with = "loose")]
   member:           Option<Member>,
}

/// A message to notify about, as the fields of Discord's own push messages.
#[derive(Clone, PartialEq, Eq)]
pub struct Push {
   pub fields:  Vec<(&'static str, String)>,
   pub channel: u64,
   pub message: u64,
}

#[derive(Default)]
pub struct World {
   me:       u64,
   /// Set to do not disturb, which silences everything.
   quiet:    bool,
   guilds:   HashMap<u64, Guild>,
   channels: HashMap<u64, Channel>,
   /// Names the account gave its friends.
   nicks:    HashMap<u64, String>,
   blocked:  HashSet<u64>,
   /// By server, 0 for direct messages.
   settings: HashMap<u64, Settings>,
   /// The newest message read in each channel.
   read:     HashMap<u64, u64>,
   /// Channels with unread mentions.
   pinged:   HashSet<u64>,
}

impl World {
   /// The account as its `READY` has it.
   pub fn ready(data: &str) -> Result<Self, serde_json::Error> {
      let ready = serde_json::from_str::<Ready>(data)?;
      let mut world = Self {
         me: ready.user.id.0,
         quiet: ready.user_settings.status.as_deref() == Some("dnd"),
         ..Self::default()
      };
      let known = ready.users.iter().map(|user| (user.id.0, user)).collect::<HashMap<_, _>>();
      for (index, guild) in ready.guilds.into_iter().enumerate() {
         let mine = ready.merged_members.get(index).map(|own| {
            serde_json::from_value::<Vec<OwnMember>>(own.clone()).unwrap_or_default()
         });
         let roles = mine
            .into_iter()
            .flatten()
            .find(|own| own.user_id.0 == world.me || own.user_id.0 == 0)
            .map(|own| own.roles.iter().map(|role| role.0).collect());
         world.add_guild(guild, roles.unwrap_or_default());
      }
      for mut channel in ready.private_channels {
         for person in &mut channel.recipients {
            if person.username.is_empty() && let Some(full) = known.get(&person.id.0) {
               *person = (*full).clone();
            }
         }
         world.add_channel(channel, 0);
      }
      for relationship in ready.relationships {
         world.relate(&relationship);
      }
      for settings in entries::<Settings>(ready.user_guild_settings) {
         world.settings.insert(settings.guild_id.0, settings);
      }
      for read in entries::<ReadState>(ready.read_state) {
         let channel = if read.channel_id.0 == 0 { read.id } else { read.channel_id };
         world.read.insert(channel.0, read.last_message_id.0);
         if read.mention_count > 0 {
            world.pinged.insert(channel.0);
         }
      }
      Ok(world)
   }

   fn add_guild(&mut self, guild: ReadyGuild, mine: Vec<u64>) {
      let id = guild.id.0;
      for channel in guild.channels.into_iter().chain(guild.threads) {
         self.add_channel(channel, id);
      }
      let (nested, flat) = (guild.properties, guild.flat);
      self.guilds.insert(id, Guild {
         name: nested.name.or(flat.name).unwrap_or_default(),
         icon: nested.icon.or(flat.icon),
         fallback: nested
            .default_message_notifications
            .or(flat.default_message_notifications)
            .unwrap_or(ALL),
         roles: guild.roles.into_iter().map(|role| (role.id.0, role.name)).collect(),
         mine,
      });
   }

   fn add_channel(&mut self, channel: ReadyChannel, guild: u64) {
      let people = || {
         channel
            .recipients
            .iter()
            .filter(|person| person.id.0 != self.me)
            .map(User::name)
            .collect::<Vec<_>>()
            .join(", ")
      };
      let name = channel.name.clone().filter(|name| !name.is_empty()).unwrap_or_else(people);
      self.channels.insert(channel.id.0, Channel {
         guild: if guild == 0 { channel.guild_id.0 } else { guild },
         kind: channel.kind,
         name,
         icon: channel.icon,
         parent: channel.parent_id.0,
         last: channel.last_message_id.0,
      });
   }

   fn relate(&mut self, with: &Relationship) {
      if with.kind == BLOCKED {
         self.blocked.insert(with.id.0);
      } else {
         self.blocked.remove(&with.id.0);
      }
      match &with.nickname {
         Some(nick) if !nick.is_empty() => {
            self.nicks.insert(with.id.0, nick.clone());
         },
         _ => {
            self.nicks.remove(&with.id.0);
         },
      }
   }

   /// Follows what changed since `READY`. Messages go to [`Self::push`].
   pub fn apply(&mut self, event: &str, data: &str) {
      fn read<T: DeserializeOwned>(data: &str) -> Option<T> {
         serde_json::from_str(data).ok()
      }
      match event {
         "GUILD_CREATE" => {
            if let Some(guild) = read::<ReadyGuild>(data) {
               let mine = self.guilds.remove(&guild.id.0).map(|old| old.mine);
               self.add_guild(guild, mine.unwrap_or_default());
            }
         },
         "GUILD_DELETE" => {
            if let Some(guild) = read::<Named>(data) {
               self.guilds.remove(&guild.id.0);
               self.channels.retain(|_, channel| channel.guild != guild.id.0);
            }
         },
         "GUILD_MEMBER_UPDATE" => {
            #[derive(Deserialize)]
            struct Update {
               #[serde(default)]
               guild_id: Id,
               user:     User,
               #[serde(default, deserialize_with = "each")]
               roles:    Vec<Id>,
            }
            if let Some(update) = read::<Update>(data).filter(|update| update.user.id.0 == self.me)
               && let Some(guild) = self.guilds.get_mut(&update.guild_id.0)
            {
               guild.mine = update.roles.iter().map(|role| role.0).collect();
            }
         },
         "CHANNEL_CREATE" | "CHANNEL_UPDATE" | "THREAD_CREATE" | "THREAD_UPDATE" => {
            if let Some(channel) = read::<ReadyChannel>(data) {
               self.add_channel(channel, 0);
            }
         },
         "CHANNEL_DELETE" | "THREAD_DELETE" => {
            if let Some(channel) = read::<Named>(data) {
               self.channels.remove(&channel.id.0);
            }
         },
         "RELATIONSHIP_ADD" | "RELATIONSHIP_UPDATE" => {
            if let Some(with) = read::<Relationship>(data) {
               self.relate(&with);
            }
         },
         "RELATIONSHIP_REMOVE" => {
            if let Some(with) = read::<Relationship>(data) {
               self.blocked.remove(&with.id.0);
               self.nicks.remove(&with.id.0);
            }
         },
         "USER_GUILD_SETTINGS_UPDATE" => {
            if let Some(settings) = read::<Settings>(data) {
               self.settings.insert(settings.guild_id.0, settings);
            }
         },
         "USER_SETTINGS_UPDATE" => {
            if let Some(status) = read::<UserSettings>(data).and_then(|settings| settings.status) {
               self.quiet = status == "dnd";
            }
         },
         _ => {},
      }
   }

   /// Notes that everything up to `message` in `channel` was read, and whether
   /// that is news.
   pub fn acked(&mut self, channel: u64, message: u64) -> bool {
      let read = self.read.entry(channel).or_default();
      let news = message > *read;
      *read = message.max(*read);
      news
   }

   /// The newest message in any channel.
   #[must_use]
   pub fn newest(&self) -> u64 {
      self.channels.values().map(|channel| channel.last).max().unwrap_or(0)
   }

   #[must_use]
   pub const fn me(&self) -> u64 {
      self.me
   }

   /// Channels with something unread after `since` that may be worth a
   /// notification, newest first, each with what to look after.
   #[must_use]
   pub fn unread(&self, since: u64, now: &str) -> Vec<(u64, u64)> {
      let mut found = self
         .channels
         .iter()
         .filter_map(|(&id, channel)| {
            let after = self.read.get(&id).copied().unwrap_or(0).max(since);
            (channel.last > after && self.listens(channel, id, now)).then_some((channel.last, id, after))
         })
         .collect::<Vec<_>>();
      found.sort_unstable_by(|one, other| other.cmp(one));
      found.into_iter().map(|(_, id, after)| (id, after)).collect()
   }

   /// Whether an unread message in `channel` could notify.
   fn listens(&self, channel: &Channel, id: u64, now: &str) -> bool {
      !self.quiet
         && match self.level(channel, id, now) {
            Some(ALL) => true,
            Some(MENTIONS) => self.pinged.contains(&id),
            _ => false,
         }
   }

   /// The level `channel` notifies at, or `None` when it is muted.
   fn level(&self, channel: &Channel, id: u64, now: &str) -> Option<u32> {
      let fallback = self.guilds.get(&channel.guild).map_or(ALL, |guild| guild.fallback);
      let Some(settings) = self.settings.get(&channel.guild) else {
         return Some(fallback);
      };
      if !settings.mobile_push {
         return None;
      }
      let of = |id: u64| {
         settings
            .channel_overrides
            .iter()
            .find(|channel| id != 0 && channel.channel_id.0 == id)
      };
      // A thread goes by its channel, and that by its category.
      let above = self.channels.get(&channel.parent).map_or(0, |parent| parent.parent);
      let chain = [of(id), of(channel.parent), of(above)];
      if chain
         .iter()
         .flatten()
         .any(|channel| lasts(channel.muted, channel.mute_config.as_ref(), now))
      {
         return None;
      }
      if channel.guild == 0 {
         return Some(ALL);
      }
      let level = chain
         .iter()
         .flatten()
         .map(|channel| channel.message_notifications)
         .chain([settings.message_notifications, fallback])
         .find(|&level| level < INHERIT)
         .unwrap_or(ALL);
      // A muted server still lets mentions through.
      let muted = lasts(settings.muted, settings.mute_config.as_ref(), now);
      Some(if muted { level.max(MENTIONS) } else { level })
   }

   /// Whether `message` mentions the account.
   fn mentioned(&self, message: &Message, guild: u64) -> bool {
      let settings = self.settings.get(&guild);
      let roles = self.guilds.get(&guild).map_or(&[][..], |guild| &guild.mine);
      message.mentions.iter().any(|user| user.id.0 == self.me)
         || (message.mention_everyone && !settings.is_some_and(|settings| settings.suppress_everyone))
         || (!settings.is_some_and(|settings| settings.suppress_roles)
            && message.mention_roles.iter().any(|role| roles.contains(&role.0)))
   }

   /// The notification `message` is worth at `now`, if any.
   #[must_use]
   pub fn push(&self, message: &Message, now: &str) -> Option<Push> {
      let (author, id) = (message.author.id.0, message.channel_id.0);
      if self.quiet
         || author == self.me
         || self.blocked.contains(&author)
         || message.flags & SILENT != 0
         || !WRITTEN.contains(&message.kind)
         || message.id.0 <= self.read.get(&id).copied().unwrap_or(0)
      {
         return None;
      }
      let unknown = Channel {
         guild:  message.guild_id.0,
         kind:   if message.guild_id.0 == 0 { DM } else { 0 },
         name:   String::new(),
         icon:   None,
         parent: 0,
         last:   0,
      };
      let channel = self.channels.get(&id).unwrap_or(&unknown);
      match self.level(channel, id, now)? {
         ALL => {},
         MENTIONS if self.mentioned(message, channel.guild) => {},
         _ => return None,
      }
      Some(self.describe(message, channel))
   }

   fn describe(&self, message: &Message, channel: &Channel) -> Push {
      let author = &message.author;
      let nick = message.member.as_ref().and_then(|member| member.nick.clone());
      let name = nick
         .filter(|nick| !nick.is_empty())
         .or_else(|| self.nicks.get(&author.id.0).cloned())
         .unwrap_or_else(|| author.name().to_owned());
      let mut fields = vec![
         ("type", "MESSAGE_CREATE".to_owned()),
         ("receiving_user_id", self.me.to_string()),
         ("channel_id", message.channel_id.0.to_string()),
         ("channel_type", channel.kind.to_string()),
         ("message_id", message.id.0.to_string()),
         ("message_type_", message.kind.to_string()),
         ("message_flags", message.flags.to_string()),
         ("message_content", self.text(message)),
         ("user_id", author.id.0.to_string()),
         ("user_username", name),
         ("user_discriminator", author.discriminator.clone().unwrap_or_else(|| "0".to_owned())),
      ];
      if let Some(avatar) = author.avatar.clone() {
         fields.push(("user_avatar", avatar));
      }
      if channel.guild != 0 || channel.kind == GROUP {
         fields.push(("channel_name", channel.name.clone()));
      }
      if let Some(icon) = channel.icon.clone() {
         fields.push(("channel_icon", icon));
      }
      if let Some(guild) = self.guilds.get(&channel.guild) {
         fields.push(("guild_id", channel.guild.to_string()));
         fields.push(("guild_name", guild.name.clone()));
         if let Some(icon) = guild.icon.clone() {
            fields.push(("guild_icon", icon));
         }
      }
      Push {
         fields,
         channel: message.channel_id.0,
         message: message.id.0,
      }
   }

   /// What `message` says, with names in place of ids.
   fn text(&self, message: &Message) -> String {
      let mut out = String::new();
      let mut rest = message.content.as_str();
      while let Some(at) = rest.find('<') {
         out.push_str(&rest[..at]);
         rest = &rest[at..];
         let Some((named, len)) = self.named(rest, message) else {
            out.push('<');
            rest = &rest[1..];
            continue;
         };
         out.push_str(&named);
         rest = &rest[len..];
      }
      out.push_str(rest);
      if out.trim().is_empty() {
         attached(message).clone_into(&mut out);
      }
      if let Some((cut, _)) = out.char_indices().nth(MOST_TEXT) {
         out.truncate(cut);
         out.push('…');
      }
      out
   }

   /// What the mention or emoji at the start of `text` reads as, and its
   /// length.
   fn named(&self, text: &str, message: &Message) -> Option<(String, usize)> {
      let end = text.find('>')?;
      let inner = &text[1..end];
      let named = if let Some(role) = inner.strip_prefix("@&") {
         let role = role.parse::<u64>().ok()?;
         let guild = self
            .channels
            .get(&message.channel_id.0)
            .map_or(message.guild_id.0, |channel| channel.guild);
         format!("@{}", self.guilds.get(&guild)?.roles.get(&role)?)
      } else if let Some(user) = inner.strip_prefix('@') {
         let user = user.trim_start_matches('!').parse::<u64>().ok()?;
         let person = message.mentions.iter().find(|person| person.id.0 == user)?;
         format!("@{}", person.name())
      } else if let Some(channel) = inner.strip_prefix('#') {
         format!("#{}", self.channels.get(&channel.parse::<u64>().ok()?)?.name)
      } else {
         let emoji = inner.strip_prefix("a:").or_else(|| inner.strip_prefix(':'))?;
         let (name, id) = emoji.split_once(':')?;
         id.parse::<u64>().ok()?;
         format!(":{name}:")
      };
      Some((named, end + 1))
   }
}

fn attached(message: &Message) -> &'static str {
   if !message.sticker_items.is_empty() {
      return "Sent a sticker";
   }
   match message.attachments.first().map(|file| file.content_type.as_deref().unwrap_or("")) {
      Some(kind) if kind.starts_with("image/") => "Sent an image",
      Some(kind) if kind.starts_with("video/") => "Sent a video",
      Some(kind) if kind.starts_with("audio/") => "Sent an audio file",
      Some(_) => "Sent a file",
      None => "Sent a message",
   }
}

/// `{"entries": [..]}`, or the bare list older servers send.
fn entries<T: DeserializeOwned>(from: Value) -> Vec<T> {
   let list = match from {
      Value::Object(mut fields) => fields.remove("entries").unwrap_or_default(),
      other => other,
   };
   each(list).unwrap_or_default()
}

/// Whether a mute is on at `now`, both times as ISO 8601 in UTC.
fn lasts(muted: bool, config: Option<&MuteConfig>, now: &str) -> bool {
   muted && config.and_then(|config| config.end_time.as_deref()).is_none_or(|end| end > now)
}

/// `seconds` after the epoch as ISO 8601 in UTC, which compares as text.
pub fn iso(seconds: u64) -> String {
   let (days, rest) = (seconds / 86_400, seconds % 86_400);
   // Days to a date by Howard Hinnant's method, with years from March.
   let shifted = days + 719_468;
   let era = shifted / 146_097;
   let of_era = shifted % 146_097;
   let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
   let of_year = of_era - (365 * year + year / 4 - year / 100);
   let march = (5 * of_year + 2) / 153;
   let day = of_year - (153 * march + 2) / 5 + 1;
   let month = if march < 10 { march + 3 } else { march - 9 };
   let year = year + era * 400 + u64::from(month <= 2);
   format!(
      "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}",
      rest / 3600,
      rest / 60 % 60,
      rest % 60
   )
}

#[cfg(test)]
mod tests {
   use serde_json::json;

   use super::{
      Message,
      World,
      iso,
   };

   const NOW: &str = "2026-12-23T12:00:00";

   fn world(settings: &serde_json::Value) -> World {
      World::ready(
         &json!({
            "user": { "id": "1", "username": "me" },
            "users": [{ "id": "2", "username": "ann", "global_name": "Ann" }],
            "guilds": [{
               "id": "10",
               "properties": { "name": "Home", "icon": "abc", "default_message_notifications": 1 },
               "channels": [
                  { "id": "100", "type": 4, "name": "talk" },
                  { "id": "101", "type": 0, "name": "general", "parent_id": "100", "last_message_id": "500" },
                  { "id": 102, "type": 0, "name": "quiet", "parent_id": null, "last_message_id": "600" }
               ],
               "roles": [{ "id": "7", "name": "Cats" }]
            }],
            "merged_members": [[{ "user_id": "1", "roles": ["7"] }]],
            "private_channels": [
               { "id": "200", "type": 1, "recipients": [{ "id": "2" }], "last_message_id": "700" }
            ],
            "relationships": [{ "id": "3", "type": 2 }, { "id": "2", "type": 1, "nickname": "Annie" }],
            "read_state": { "entries": [{ "id": "101", "last_message_id": "499", "mention_count": 1 }, "odd"] },
            "user_guild_settings": { "entries": settings },
            "user_settings": { "status": "online" }
         })
         .to_string(),
      )
      .unwrap()
   }

   fn message(channel: &str, more: serde_json::Value) -> Message {
      let mut message = json!({
         "id": "900", "channel_id": channel, "content": "hi", "type": 0,
         "author": { "id": "2", "username": "ann", "avatar": "pic" }
      });
      message
         .as_object_mut()
         .unwrap()
         .extend(more.as_object().unwrap().clone());
      serde_json::from_value(message).unwrap()
   }

   fn field(push: &super::Push, name: &str) -> Option<String> {
      push.fields.iter().find(|(key, _)| *key == name).map(|(_, value)| value.clone())
   }

   #[test]
   fn a_direct_message_notifies() {
      let push = world(&json!([])).push(&message("200", json!({})), NOW).unwrap();
      assert_eq!(field(&push, "user_username").as_deref(), Some("Annie"));
      assert_eq!(field(&push, "channel_type").as_deref(), Some("1"));
      assert_eq!(field(&push, "receiving_user_id").as_deref(), Some("1"));
      assert_eq!(field(&push, "guild_id"), None);
   }

   #[test]
   fn a_server_goes_by_its_level() {
      let world = world(&json!([]));
      assert!(world.push(&message("101", json!({})), NOW).is_none());
      let mentioned = message("101", json!({ "mentions": [{ "id": "1" }], "content": "<@1> <@&7> <#102> <:cat:5> a<b" }));
      let push = world.push(&mentioned, NOW).unwrap();
      assert_eq!(field(&push, "message_content").as_deref(), Some("@ @Cats #quiet :cat: a<b"));
      assert_eq!(field(&push, "guild_name").as_deref(), Some("Home"));
      assert!(world.push(&message("101", json!({ "mention_roles": ["7"] })), NOW).is_some());
      assert!(world.push(&message("101", json!({ "mention_everyone": true })), NOW).is_some());
   }

   #[test]
   fn own_settings_win_over_the_servers() {
      let all = json!([{ "guild_id": "10", "message_notifications": 0, "suppress_everyone": true,
         "channel_overrides": [{ "channel_id": "102", "message_notifications": 1 }] }]);
      let world = world(&all);
      assert!(world.push(&message("101", json!({})), NOW).is_some());
      assert!(world.push(&message("102", json!({ "mention_everyone": true })), NOW).is_none());
      assert!(world.push(&message("102", json!({ "mentions": [{ "id": "1" }] })), NOW).is_some());
   }

   #[test]
   fn mutes_hold_until_they_end() {
      let mention = || message("101", json!({ "mentions": [{ "id": "1" }] }));
      let muted = |end: &str| {
         world(&json!([{ "guild_id": "10", "channel_overrides": [
            { "channel_id": "100", "muted": true, "mute_config": { "end_time": end } }] }]))
      };
      assert!(muted("2026-12-24T00:00:00.000Z").push(&mention(), NOW).is_none());
      assert!(muted("2026-12-22T00:00:00.000Z").push(&mention(), NOW).is_some());
      let server = world(&json!([{ "guild_id": "10", "muted": true, "message_notifications": 0 }]));
      assert!(server.push(&message("101", json!({})), NOW).is_none());
      assert!(server.push(&mention(), NOW).is_some());
      let dm = world(&json!([{ "guild_id": null, "channel_overrides": [{ "channel_id": "200", "muted": true }] }]));
      assert!(dm.push(&message("200", json!({})), NOW).is_none());
   }

   #[test]
   fn some_messages_never_notify() {
      let mut world = world(&json!([]));
      for more in [
         json!({ "author": { "id": "1", "username": "me" } }),
         json!({ "author": { "id": "3", "username": "blocked" } }),
         json!({ "flags": 4096 }),
         json!({ "type": 7 }),
      ] {
         assert!(world.push(&message("200", more), NOW).is_none());
      }
      assert!(world.acked(200, 900));
      assert!(!world.acked(200, 899));
      assert!(world.push(&message("200", json!({})), NOW).is_none());
      world.apply("USER_SETTINGS_UPDATE", r#"{"status":"dnd"}"#);
      assert!(world.push(&message("200", json!({ "id": "901" })), NOW).is_none());
   }

   #[test]
   fn finds_what_was_missed() {
      let world = world(&json!([]));
      assert_eq!(world.unread(0, NOW), [(200, 0), (101, 499)]);
      assert_eq!(world.unread(600, NOW), [(200, 600)]);
   }

   #[test]
   fn an_empty_message_says_what_it_holds() {
      let world = world(&json!([]));
      let text = |more| field(&world.push(&message("200", more), NOW).unwrap(), "message_content").unwrap();
      assert_eq!(text(json!({ "content": "", "attachments": [{ "content_type": "image/png" }] })), "Sent an image");
      assert_eq!(text(json!({ "content": "", "sticker_items": [{ "id": "1", "name": "x" }] })), "Sent a sticker");
      assert_eq!(text(json!({ "content": "é".repeat(600) })).chars().count(), 501);
   }

   #[test]
   fn writes_dates() {
      assert_eq!(iso(0), "1970-01-01T00:00:00");
      assert_eq!(iso(951_782_400), "2000-02-29T00:00:00");
      assert_eq!(iso(1_798_029_045), "2026-12-23T12:30:45");
   }
}
