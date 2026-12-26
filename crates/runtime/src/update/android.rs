//! Android Discord builds from the channel pin and the Vendetta tracker.

use std::collections::BTreeMap;

use crate::fetch;

const TRACKER: &str = "https://tracker.vendetta.rocks/tracker";
const LARGEST: usize = 1 << 30;
pub const DENSITIES: [(&str, u32); 7] = [
   ("ldpi", 120),
   ("mdpi", 160),
   ("tvdpi", 213),
   ("hdpi", 240),
   ("xhdpi", 320),
   ("xxhdpi", 480),
   ("xxxhdpi", 640),
];

#[derive(serde::Deserialize)]
pub struct Index {
   pub latest: BTreeMap<String, u32>,
}

pub fn latest() -> Result<Index, String> {
   let body = fetch::get(&format!("{TRACKER}/index")).map_err(|err| err.to_string())?;
   parse_index(&body)
}

fn parse_index(body: &[u8]) -> Result<Index, String> {
   let mut index: Index = serde_json::from_slice(body).map_err(|err| format!("Tracker: {err}"))?;
   index.latest.retain(|channel, code| {
      matches!(channel.as_str(), "alpha" | "beta" | "stable") && VALID_CODES.contains(code)
   });
   if index.latest.is_empty() {
      return Err("The tracker returned no versions.".to_owned());
   }
   Ok(index)
}

const VALID_CODES: std::ops::RangeInclusive<u32> = 1..=2_100_000_000;

pub fn version_code(input: &str) -> Result<u32, &'static str> {
   input
      .trim()
      .parse::<u32>()
      .ok()
      .filter(|code| VALID_CODES.contains(code))
      .ok_or("Enter a valid Android version code.")
}

#[derive(serde::Deserialize)]
struct Builds {
   android: Option<Build>,
}

#[derive(Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Build {
   pub version_code: u32,
   pub version_name: String,
   pub url:          String,
   splits:           BTreeMap<String, Split>,
   /// An explicit choice stays on the selected version, including on retry.
   #[serde(skip)]
   pub manual:       bool,
}

#[derive(Clone, serde::Deserialize)]
struct Split {
   sha256: String,
   size:   usize,
}

pub struct Download<'a> {
   pub name:   String,
   pub size:   usize,
   pub sha256: Option<&'a str>,
}

pub fn pinned() -> Result<Option<Build>, String> {
   let url = super::channel().android_builds();
   let body = fetch::get(&url).map_err(|err| err.to_string())?;
   let builds =
      serde_json::from_slice::<Builds>(&body).map_err(|err| format!("discord.json: {err}"))?;
   if let Some(build) = &builds.android {
      if !build.url.starts_with("https://") || build.splits.is_empty() {
         return Err("Invalid Android build in discord.json".to_owned());
      }
      if let Some((name, _)) = build.splits.iter().find(|(_, split)| split.size > LARGEST) {
         return Err(format!("discord.json: {name} is too large"));
      }
   }
   Ok(builds.android)
}

impl Build {
   #[must_use]
   pub fn selected(code: u32) -> Self {
      Self {
         version_code: code,
         version_name: code.to_string(),
         url:          format!("{TRACKER}/download/{code}/"),
         splits:       BTreeMap::new(),
         manual:       true,
      }
   }

   /// A retry keeps the selected version and any hashes already known.
   pub fn apply_pin(&mut self, pin: Option<Self>) {
      if let Some(mut build) = pin.filter(|build| build.version_code == self.version_code) {
         build.manual = true;
         *self = build;
      }
   }

   /// A pin supplies the full split list. Only an unverified pick needs a
   /// request per candidate, stopping at the nearest available density.
   pub fn wanted(&self, abi: &str, dpi: u32, locale: &str) -> Result<Vec<Download<'_>>, String> {
      self.splits_for(abi, dpi, locale, |name| {
         size(&format!("{}{name}", self.url))
      })
   }

   fn splits_for(
      &self,
      abi: &str,
      dpi: u32,
      locale: &str,
      probe: impl Fn(&str) -> Result<Option<usize>, String>,
   ) -> Result<Vec<Download<'_>>, String> {
      let mut downloads = Vec::new();
      let mut add = |name: &str| -> Result<bool, String> {
         let (size, sha256) = if self.manual && self.splits.is_empty() {
            let Some(size) = probe(name)? else {
               return Ok(false);
            };
            (size, None)
         } else {
            let Some(split) = self.splits.get(name) else {
               return Ok(false);
            };
            (split.size, Some(split.sha256.as_str()))
         };
         downloads.push(Download {
            name: name.to_owned(),
            size,
            sha256,
         });
         Ok(true)
      };
      for name in ["base", abi] {
         if !add(name)? {
            return Err(format!("Discord {} has no {name} split", self.version_code));
         }
      }
      let mut densities = DENSITIES;
      densities.sort_by_key(|(_, bucket)| (bucket.abs_diff(dpi), u32::MAX - bucket));
      for (density, _) in densities {
         if add(&format!("config.{density}"))? {
            break;
         }
      }
      let language = locale.split(['-', '_']).next().unwrap_or_default();
      if language != "en"
         && (2..=3).contains(&language.len())
         && language.bytes().all(|b| b.is_ascii_lowercase())
      {
         add(&format!("config.{language}"))?;
         // Android names some language splits by their legacy codes.
         let legacy = match language {
            "he" => Some("iw"),
            "id" => Some("in"),
            "yi" => Some("ji"),
            _ => None,
         };
         if let Some(code) = legacy {
            add(&format!("config.{code}"))?;
         }
      }
      add("config.en")?;
      if downloads.iter().map(|split| split.size as u64).sum::<u64>() > LARGEST as u64 {
         return Err("The combined Discord download is too large.".to_owned());
      }
      Ok(downloads)
   }
}

/// The tracker refuses HEAD. A one-byte GET gives the full size in
/// Content-Range.
fn size(url: &str) -> Result<Option<usize>, String> {
   let response = fetch::send(&fetch::Request {
      url:              url.to_owned(),
      method:           "GET".to_owned(),
      headers:          vec![("Range".to_owned(), "bytes=0-0".to_owned())],
      body:             None,
      follow_redirects: true,
   })
   .map_err(|err| err.to_string())?;
   match response.status {
      404 => return Ok(None),
      206 => {},
      status => return Err(format!("{url}: HTTP {status}")),
   }
   response
      .headers
      .iter()
      .find(|(key, _)| key.eq_ignore_ascii_case("content-range"))
      .and_then(|(_, value)| value.strip_prefix("bytes 0-0/")?.parse().ok())
      .filter(|size| (1..=LARGEST).contains(size))
      .map(Some)
      .ok_or_else(|| format!("{url}: invalid split size"))
}

#[cfg(test)]
mod tests {
   use super::*;

   const ABI: &str = "config.arm64_v8a";

   #[test]
   fn tracker_lists_the_latest_build_per_channel() {
      let index =
         parse_index(br#"{"latest":{"alpha":361204,"beta":360112,"stable":359024}}"#).unwrap();
      assert_eq!(index.latest["alpha"], 361_204);
      assert_eq!(index.latest["beta"], 360_112);
      assert_eq!(index.latest["stable"], 359_024);
      assert!(parse_index(br#"{"latest":{"alpha":0}}"#).is_err());
      assert!(parse_index(br#"{"latest":[]}"#).is_err());
      assert_eq!(version_code(" 356207 "), Ok(356_207));
      for input in ["", "0", "-1", "356.7", "1/base", "4294967296"] {
         assert!(version_code(input).is_err());
      }
   }

   fn pin() -> Build {
      serde_json::from_str(
         r#"{
            "versionCode":359211, "versionName":"359.11 - Alpha", "url":"https://example.org/",
            "splits":{"base":{"size":20,"sha256":"base hash"},
                      "config.arm64_v8a":{"size":10,"sha256":"abi hash"}}
         }"#,
      )
      .unwrap()
   }

   #[test]
   fn selecting_the_pin_keeps_all_hashes_and_never_probes_the_tracker() {
      let mut build = Build::selected(359_211);
      build.apply_pin(Some(pin()));
      build.apply_pin(None);
      let splits = build
         .splits_for(ABI, 480, "en", |_| unreachable!())
         .unwrap();
      assert_eq!(splits[0].sha256, Some("base hash"));
      assert_eq!(splits[1].sha256, Some("abi hash"));
      assert!(
         build
            .splits_for("config.armeabi_v7a", 480, "en", |_| unreachable!())
            .is_err()
      );
   }

   #[test]
   fn manual_picks_keep_the_code_and_find_the_nearest_available_splits() {
      for code in [356_207, 361_204] {
         let mut build = Build::selected(code);
         build.apply_pin(Some(pin()));
         assert_eq!(build.version_code, code);
         assert_eq!(build.url, format!("{TRACKER}/download/{code}/"));
         let available = ["base", ABI, "config.xhdpi", "config.iw", "config.en"];
         let splits = build
            .splits_for(ABI, 470, "he-IL", |name| {
               Ok(available.contains(&name).then_some(12))
            })
            .unwrap();
         assert!(splits.iter().map(|split| split.name.as_str()).eq(available));
         assert!(splits.iter().all(|split| split.sha256.is_none()));
         assert!(build.splits_for(ABI, 480, "en", |_| Ok(None)).is_err());
         assert!(
            build
               .splits_for(ABI, 480, "en", |_| Err("offline".to_owned()))
               .is_err()
         );
      }
   }
}
