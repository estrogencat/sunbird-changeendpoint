//! Where pictures are.

use crate::discovery::Instance;

const DISCORD: [&str; 2] = ["https://cdn.discordapp.com/", "https://media.discordapp.net/"];

/// The sizes Fluxer makes, up to the biggest asked for here.
const LADDER: [u32; 29] = [
   16, 20, 22, 24, 28, 32, 40, 44, 48, 56, 60, 64, 80, 96, 100, 128, 160, 240, 256, 300, 320, 480, 512, 600,
   640, 1024, 1280, 1536, 2048,
];

/// The smallest and biggest a kind of picture comes in.
type Sizes = (u32, u32);

const ICON: Sizes = (128, 1024);
const BANNER: Sizes = (480, 2048);
const ROLE_ICON: Sizes = (16, 512);
const EMOJI: Sizes = (32, 512);
const STICKER: Sizes = (128, 512);

/// Discord's folders of pictures that have an owner and a hash, with Fluxer's.
const HASHED: [(&str, &str, Sizes); 5] = [
   ("avatars", "avatars", ICON),
   ("icons", "icons", ICON),
   ("channel-icons", "icons", ICON),
   ("banners", "banners", BANNER),
   ("splashes", "splashes", BANNER),
];

/// How many default avatars Fluxer has.
const DEFAULTS: u64 = 6;

const FORMATS: [&str; 11] =
   ["png", "jpg", "jpeg", "webp", "gif", "apng", "avif", "heic", "heif", "jxl", "svg"];
const QUALITIES: [&str; 4] = ["low", "high", "lossless", "auto"];
/// The formats that can hold an animation. Fluxer stacks the frames into the
/// others.
const MOVING: [&str; 3] = ["gif", "webp", "apng"];
const VIDEOS: [&str; 5] = ["mp4", "webm", "mov", "m4v", "mkv"];

/// What Phoenix asked of a picture.
#[derive(Default)]
struct Asked<'a> {
   size:     Option<u32>,
   animated: bool,
   quality:  Option<&'a str>,
}

impl<'a> Asked<'a> {
   fn of(query: &'a str) -> Self {
      let mut asked = Self::default();
      for (key, value) in query.split('&').filter_map(|pair| pair.split_once('=')) {
         match key {
            "size" => asked.size = value.parse().ok(),
            "animated" => asked.animated = value == "true" || value == "1",
            "quality" => asked.quality = QUALITIES.contains(&value).then_some(value),
            _ => {},
         }
      }
      asked
   }

   /// The query for Fluxer, with its `?`.
   fn query(&self, (smallest, biggest): Sizes, animated: bool) -> String {
      let size = self.size.map(|wanted| {
         let step = LADDER.iter().copied().find(|step| *step >= wanted).unwrap_or(biggest);
         format!("size={}", step.clamp(smallest, biggest))
      });
      let parts: Vec<String> = [
         size,
         animated.then(|| "animated=true".to_owned()),
         self.quality.map(|quality| format!("quality={quality}")),
      ]
      .into_iter()
      .flatten()
      .collect();
      if parts.is_empty() {
         String::new()
      } else {
         format!("?{}", parts.join("&"))
      }
   }
}

fn number(text: &str) -> bool {
   !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// A file name as its name and format, when both are plain.
fn file(name: &str) -> Option<(&str, &str)> {
   let (stem, format) = name.rsplit_once('.')?;
   let plain = !stem.is_empty() && stem.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
   (plain && FORMATS.contains(&format)).then_some((stem, format))
}

/// A picture with a hash, in Fluxer's `folder`. A hash starting `a_` moves, and
/// Fluxer only keeps it still without that.
fn hashed(base: &str, folder: &str, name: &str, asked: &Asked, sizes: Sizes) -> Option<String> {
   let (hash, format) = file(name)?;
   let still = hash.strip_prefix("a_");
   let animated = still.is_some() && (format == "gif" || asked.animated) && MOVING.contains(&format);
   let hash = still.filter(|_| !animated).unwrap_or(hash);
   Some(format!("{base}/{folder}/{hash}.{format}{}", asked.query(sizes, animated)))
}

/// Fluxer's address of the picture Phoenix wants from Discord's at `url`, or
/// `None` when Fluxer has no such thing and it stays Discord's.
#[must_use]
pub fn on_server(url: &str, instance: &Instance) -> Option<String> {
   let media = instance.media.trim_end_matches('/');
   let rest = DISCORD
      .iter()
      .find_map(|host| url.strip_prefix(host))
      // some addresses are already on Fluxer's host, but still Discord's kind
      .or_else(|| url.strip_prefix(media)?.strip_prefix('/'))?;
   let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
   let asked = Asked::of(query);
   let parts: Vec<&str> = path.split('/').collect();
   match parts.as_slice() {
      // Fluxer picks by the user's id, which Discord's address doesn't hold
      ["embed", "avatars", name] => {
         let index: u64 = file(name)?.0.parse().ok()?;
         let base = instance.static_cdn.trim_end_matches('/');
         Some(format!("{base}/avatars/{}.png", index % DEFAULTS))
      },
      ["emojis", name] => {
         let (emoji, format) = file(name).filter(|(emoji, _)| number(emoji))?;
         let animated = (format == "gif" || asked.animated) && MOVING.contains(&format);
         Some(format!("{media}/emojis/{emoji}.{format}{}", asked.query(EMOJI, animated)))
      },
      ["stickers", name] => {
         let (sticker, format) = file(name).filter(|(sticker, _)| number(sticker))?;
         let animated = format == "gif" || asked.animated;
         Some(format!("{media}/stickers/{sticker}.webp{}", asked.query(STICKER, animated)))
      },
      ["guilds", guild, "users", user, folder @ ("avatars" | "banners"), name]
         if number(guild) && number(user) =>
      {
         let sizes = if *folder == "avatars" { ICON } else { BANNER };
         hashed(media, &format!("guilds/{guild}/users/{user}/{folder}"), name, &asked, sizes)
      },
      // Fluxer goes by the role alone, and its role icons never move
      ["role-icons", role, name] | ["role-icons", _, role, name] if number(role) => {
         let (hash, format) = file(name)?;
         Some(format!("{media}/role-icons/{role}/{hash}.{format}{}", asked.query(ROLE_ICON, false)))
      },
      [theirs, owner, name] if number(owner) => {
         let (_, ours, sizes) = HASHED.iter().find(|(kind, ..)| kind == theirs)?;
         hashed(media, &format!("{ours}/{owner}"), name, &asked, *sizes)
      },
      _ => None,
   }
}

/// Whether `url` is below `base`.
fn below(url: &str, base: &str) -> bool {
   let base = base.trim_end_matches('/');
   !base.is_empty()
      && url.strip_prefix(base).is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', '?']))
}

/// Whether `url` is on one of Fluxer's own media hosts. Those are always asked
/// by Sunbird itself, as they turn away what looks like Discord.
#[must_use]
pub fn is_own(url: &str, instance: &Instance) -> bool {
   // a self-hosted server has its API on the same host as its files
   below(url, &instance.media) || below(url, &instance.static_cdn) && !below(url, &instance.api)
}

/// Whether Fluxer's media host takes `key=value`. It refuses some bad values
/// instead of ignoring them.
fn taken(key: &str, value: &str) -> bool {
   match key {
      // the signature
      "ex" | "is" | "hm" | "uc" => true,
      "format" => FORMATS.contains(&value),
      "quality" => QUALITIES.contains(&value),
      "width" | "height" => value.parse::<u32>().is_ok_and(|side| (1..=16384).contains(&side)),
      "size" => number(value),
      "animated" => matches!(value, "true" | "false" | "1" | "0"),
      _ => false,
   }
}

/// `url`, on Fluxer's media host, without what only Discord's understands.
#[must_use]
pub fn tidied(url: &str) -> String {
   let Some((base, query)) = url.split_once('?') else {
      return url.to_owned();
   };
   let mut kept: Vec<(&str, &str)> = Vec::new();
   for (key, value) in query.split('&').filter_map(|pair| pair.split_once('=')) {
      if taken(key, value) {
         kept.retain(|(held, _)| *held != key);
         kept.push((key, value));
      }
   }
   // a video can only be changed into a picture, so needs a format for that
   if is_video(base) && !kept.iter().any(|(key, _)| *key == "format") {
      kept.retain(|(key, _)| !matches!(*key, "width" | "height" | "quality" | "animated"));
   }
   if kept.is_empty() {
      return base.to_owned();
   }
   let kept: Vec<String> = kept.iter().map(|(key, value)| format!("{key}={value}")).collect();
   format!("{base}?{}", kept.join("&"))
}

/// Whether `url` leads to a video.
#[must_use]
pub fn is_video(url: &str) -> bool {
   let path = url.split(['?', '#']).next().unwrap_or(url);
   path.rsplit_once('.').is_some_and(|(_, end)| VIDEOS.iter().any(|video| end.eq_ignore_ascii_case(video)))
}

/// A still picture of the video at `url`, which Fluxer's media host makes.
#[must_use]
pub fn still(url: &str) -> String {
   format!("{url}{}format=webp", if url.contains('?') { '&' } else { '?' })
}

#[cfg(test)]
mod tests {
   use super::{is_own, is_video, on_server, still, tidied};
   use crate::discovery::Instance;

   fn instance() -> Instance {
      Instance {
         name:       "Test".to_owned(),
         api:        "https://chat.example.test/api/v1".to_owned(),
         gateway:    "wss://chat.example.test/gateway".to_owned(),
         media:      "https://chat.example.test/media".to_owned(),
         static_cdn: "https://chat.example.test".to_owned(),
         webapp:     "https://chat.example.test".to_owned(),
      }
   }

   #[test]
   fn makes_a_still_of_videos() {
      assert_eq!(still("https://m.test/a.webm"), "https://m.test/a.webm?format=webp");
      assert_eq!(still("https://m.test/a.mp4?ex=1"), "https://m.test/a.mp4?ex=1&format=webp");
      assert!(is_video("https://m.test/a.MP4#x") && !is_video("https://m.test/mp4"));
      assert_eq!(tidied(&still("https://m.test/a.webm")), "https://m.test/a.webm?format=webp");
   }

   #[test]
   fn finds_every_kind_of_picture() {
      let instance = instance();
      for (discord, fluxer) in [
         ("avatars/1/abcd.png?size=64", "media/avatars/1/abcd.png?size=128"),
         ("avatars/1/a_abcd.webp?size=80", "media/avatars/1/abcd.webp?size=128"),
         ("avatars/1/a_abcd.webp?size=160&animated=true", "media/avatars/1/a_abcd.webp?size=160&animated=true"),
         ("avatars/1/a_abcd.gif?size=4096", "media/avatars/1/a_abcd.gif?size=1024&animated=true"),
         ("avatars/1/a_abcd.png?animated=true", "media/avatars/1/abcd.png"),
         ("icons/10/abcd.webp?size=96&quality=lossless", "media/icons/10/abcd.webp?size=128&quality=lossless"),
         ("banners/1/abcd.png?size=4096", "media/banners/1/abcd.png?size=2048"),
         ("banners/10/abcd.png?size=300", "media/banners/10/abcd.png?size=480"),
         ("splashes/10/abcd.jpg?size=600", "media/splashes/10/abcd.jpg?size=600"),
         ("channel-icons/20/abcd.png", "media/icons/20/abcd.png"),
         ("role-icons/12/a_abcd.png?size=20", "media/role-icons/12/a_abcd.png?size=20"),
         ("role-icons/10/12/abcd.png?size=4096", "media/role-icons/12/abcd.png?size=512"),
         ("guilds/10/users/1/avatars/a_abcd.gif", "media/guilds/10/users/1/avatars/a_abcd.gif?animated=true"),
         ("guilds/10/users/1/banners/abcd.webp?size=600", "media/guilds/10/users/1/banners/abcd.webp?size=600"),
         ("emojis/13.webp?size=48", "media/emojis/13.webp?size=48"),
         ("emojis/13.gif?size=16", "media/emojis/13.gif?size=32&animated=true"),
         ("emojis/13.webp?animated=true", "media/emojis/13.webp?animated=true"),
         ("emojis/13.png?animated=true", "media/emojis/13.png"),
         ("stickers/14.png?size=160", "media/stickers/14.webp?size=160"),
         ("stickers/14.gif?size=1024&passthrough=true", "media/stickers/14.webp?size=512&animated=true"),
         ("embed/avatars/5.png", "avatars/5.png"),
         ("embed/avatars/7.png?size=64", "avatars/1.png"),
      ] {
         let expected = format!("https://chat.example.test/{fluxer}");
         for host in ["https://cdn.discordapp.com/", "https://media.discordapp.net/"] {
            assert_eq!(on_server(&format!("{host}{discord}"), &instance), Some(expected.clone()), "{discord}");
         }
      }
   }

   #[test]
   fn can_be_asked_twice() {
      let instance = instance();
      let once = on_server("https://cdn.discordapp.com/avatars/1/a_abcd.gif?size=64", &instance).unwrap();
      assert_eq!(on_server(&once, &instance).unwrap(), once);
      assert_eq!(
         on_server("https://chat.example.test/media/channel-icons/20/abcd.png", &instance).unwrap(),
         "https://chat.example.test/media/icons/20/abcd.png",
      );
      assert!(on_server("https://chat.example.test/media/attachments/1/2/a.png", &instance).is_none());
   }

   #[test]
   fn leaves_discord_its_own() {
      let instance = instance();
      for path in [
         "attachments/1/2/a.png?ex=1&hm=2",
         "external/sig/https/example.test/a.png",
         "stickers/14.json",
         "app-icons/1/abcd.png",
         "app-assets/1/2.png",
         "badge-icons/abcd.png",
         "discovery-splashes/10/abcd.png",
         "avatar-decoration-presets/abcd.png",
         "assets/content/abcd",
         "avatars/1/../x.png",
         "avatars/x/abcd.png",
         "emojis/13",
      ] {
         assert_eq!(on_server(&format!("https://cdn.discordapp.com/{path}"), &instance), None, "{path}");
      }
      assert!(on_server("https://example.test/avatars/1/abcd.png", &instance).is_none());
   }

   #[test]
   fn knows_fluxer_hosts() {
      let instance = instance();
      assert!(is_own("https://chat.example.test/media/attachments/1/2/a.png?hm=1", &instance));
      assert!(is_own("https://chat.example.test/avatars/1.png", &instance));
      assert!(!is_own("https://chat.example.test/api/v1/users/@me", &instance));
      assert!(!is_own("https://chat.example.test.evil.test/media/a.png", &instance));
      assert!(!is_own("https://cdn.discordapp.com/avatars/1/abcd.png", &instance));
      let split = Instance {
         media: "https://media.example.test/".to_owned(),
         static_cdn: "https://static.example.test".to_owned(),
         ..instance
      };
      assert!(is_own("https://media.example.test/emojis/1.webp", &split));
      assert!(is_own("https://static.example.test/avatars/1.png", &split));
      assert!(!is_own("https://chat.example.test/a.png", &split));
   }

   #[test]
   fn tidies_attachment_addresses() {
      let signed = "https://media.example.test/attachments/1/2/a.png?ex=6b2e5daf&is=6b2d0c2f&hm=c9d3";
      assert_eq!(tidied(signed), signed);
      assert_eq!(
         tidied(&format!("{signed}&=&format=webp&quality=lossless&width=400&height=300&passthrough=true")),
         format!("{signed}&format=webp&quality=lossless&width=400&height=300"),
      );
      assert_eq!(
         tidied(&format!("{signed}&width=0&height=99999&format=exe&quality=93&width=10&width=20")),
         format!("{signed}&width=20"),
      );
      assert_eq!(tidied("https://media.example.test/a.png?=&name=x"), "https://media.example.test/a.png");
      assert_eq!(tidied("https://media.example.test/a.png"), "https://media.example.test/a.png");
      let video = "https://media.example.test/attachments/1/2/a.MP4?ex=1&hm=2";
      assert_eq!(tidied(&format!("{video}&width=10&height=10")), video);
      assert_eq!(tidied(&format!("{video}&format=webp&width=10")), format!("{video}&format=webp&width=10"));
      assert_eq!(
         tidied("https://media.example.test/avatars/1/a_b.webp?size=128&animated=true"),
         "https://media.example.test/avatars/1/a_b.webp?size=128&animated=true",
      );
   }
}
