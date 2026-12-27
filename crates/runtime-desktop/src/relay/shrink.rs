//! Makes a picture as small as it was asked for, like Discord's servers do.

use std::io::Cursor;

use image::{
   AnimationDecoder,
   DynamicImage,
   Frame,
   ImageDecoder,
   ImageFormat,
   ImageReader,
   RgbaImage,
   codecs::{
      gif::{GifDecoder, GifEncoder, Repeat},
      png::PngDecoder,
      webp::WebPDecoder,
   },
   imageops,
};

/// Past this on a side a picture is left alone.
const LARGEST: u32 = 8192;
/// How large the picture of a video is when no size is asked for.
const VIDEO: u32 = 1280;
/// How closely an animation's colors are picked, from 1 for the closest to 30
/// for the fastest.
const SPEED: i32 = 10;

fn option<'a>(query: &'a str, name: &str) -> Option<&'a str> {
   query
      .split('&')
      .filter_map(|option| option.split_once('='))
      .find_map(|(key, value)| (key == name).then_some(value))
}

/// The most `query` lets a picture measure.
fn size(query: &str) -> Option<(u32, u32)> {
   let pixels = |name| option(query, name)?.parse().ok().filter(|side| (1..=4096).contains(side));
   match (pixels("size"), pixels("width"), pixels("height")) {
      (Some(both), ..) => Some((both, both)),
      (None, None, None) => None,
      (None, wide, tall) => Some((wide.unwrap_or(LARGEST), tall.unwrap_or(LARGEST))),
   }
}

/// What an address asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wanted {
   /// The most it may measure.
   wide:   u32,
   tall:   u32,
   /// Whether an animation should play.
   moving: bool,
}

impl Wanted {
   /// Reads `icons/1/a_ab.webp?size=48&animated=true` or
   /// `attachments/1/2/a.png?width=400&height=300`, or `None` when it names no
   /// size.
   pub fn of(address: &str) -> Option<Self> {
      let (path, query) = address.split_once('?')?;
      let (_, kind) = path.rsplit_once('.')?;
      if !["gif", "jpeg", "jpg", "png", "webp"].contains(&kind.to_ascii_lowercase().as_str()) {
         return None;
      }
      let (wide, tall) = size(query)?;
      // a GIF plays unless it's asked for as something else
      let plays = kind.eq_ignore_ascii_case("gif") && option(query, "format").is_none();
      Some(Self { wide, tall, moving: plays || option(query, "animated") == Some("true") })
   }

   /// What `address` asks for as the picture of a video.
   pub fn of_still(address: &str) -> Self {
      let query = address.split_once('?').map_or("", |(_, query)| query);
      let (wide, tall) = size(query).unwrap_or((VIDEO, VIDEO));
      Self { wide, tall, moving: false }
   }

   /// `picture` in this size as a file.
   pub fn png(self, picture: &RgbaImage) -> Option<Vec<u8>> {
      still(&self.fit(picture)).map(|(_, png)| png)
   }

   /// `body` in this size with its type, or `None` when it is fine as it is or
   /// can't be read.
   pub fn shrink(self, body: &[u8]) -> Option<(&'static str, Vec<u8>)> {
      let format = image::guess_format(body).ok()?;
      let (wide, tall) = ImageReader::with_format(Cursor::new(body), format).into_dimensions().ok()?;
      if wide.max(tall) > LARGEST {
         return None;
      }
      let small = wide <= self.wide && tall <= self.tall;
      let moves = match format {
         ImageFormat::Gif => true,
         ImageFormat::WebP => WebPDecoder::new(Cursor::new(body)).ok()?.has_animation(),
         // these are rare and only their first picture could be kept
         ImageFormat::Png if PngDecoder::new(Cursor::new(body)).ok()?.is_apng().ok()? => return None,
         _ => false,
      };
      if small && (self.moving || !moves) {
         return None;
      }
      if !moves {
         let mut decoder = ImageReader::with_format(Cursor::new(body), format).into_decoder().ok()?;
         // phones save photos lying down and note which way is up, a PNG can't
         let up = decoder.orientation().ok()?;
         let mut picture = DynamicImage::from_decoder(decoder).ok()?;
         picture.apply_orientation(up);
         return still(&self.fit(&picture.into_rgba8()));
      }
      let frames = match format {
         ImageFormat::Gif => {
            let decoder = GifDecoder::new(Cursor::new(body)).ok()?;
            debug_assert_eq!(decoder.dimensions(), (wide, tall));
            decoder.into_frames()
         },
         _ => WebPDecoder::new(Cursor::new(body)).ok()?.into_frames(),
      };
      if !self.moving {
         let first = frames.into_iter().next()?.ok()?;
         return still(&self.fit(first.buffer()));
      }
      let mut out = Vec::new();
      {
         let mut encoder = GifEncoder::new_with_speed(&mut out, SPEED);
         encoder.set_repeat(Repeat::Infinite).ok()?;
         for frame in frames {
            // one that ends early still plays up to there
            let Ok(frame) = frame else {
               break;
            };
            let delay = frame.delay();
            encoder.encode_frame(Frame::from_parts(self.fit(frame.buffer()), 0, 0, delay)).ok()?;
         }
      }
      (!out.is_empty()).then_some(("image/gif", out))
   }

   /// `picture` as large as fits, or as it is when it fits already.
   fn fit(self, picture: &RgbaImage) -> RgbaImage {
      let (wide, tall) = picture.dimensions();
      if wide <= self.wide && tall <= self.tall {
         return picture.clone();
      }
      let [from, to] = if u64::from(self.wide) * u64::from(tall) < u64::from(self.tall) * u64::from(wide) {
         [wide, self.wide]
      } else {
         [tall, self.tall]
      };
      let side = |side: u32| {
         let scaled = u64::from(side) * u64::from(to) / u64::from(from.max(1));
         u32::try_from(scaled).unwrap_or(1).max(1)
      };
      imageops::thumbnail(picture, side(wide), side(tall))
   }
}

fn still(picture: &RgbaImage) -> Option<(&'static str, Vec<u8>)> {
   let mut out = Cursor::new(Vec::new());
   DynamicImage::ImageRgba8(picture.clone()).write_to(&mut out, ImageFormat::Png).ok()?;
   Some(("image/png", out.into_inner()))
}

#[cfg(test)]
mod tests {
   use image::{Delay, ImageEncoder, Rgba, codecs::jpeg::JpegEncoder};

   use super::*;

   fn gif(side: u32, frames: u8) -> Vec<u8> {
      let mut out = Vec::new();
      {
         let mut encoder = GifEncoder::new_with_speed(&mut out, 30);
         for shade in 0..frames {
            let picture = RgbaImage::from_pixel(side, side, Rgba([shade * 40, 0, 0, 255]));
            let frame = Frame::from_parts(picture, 0, 0, Delay::from_numer_denom_ms(50, 1));
            encoder.encode_frame(frame).unwrap();
         }
      }
      out
   }

   fn png(wide: u32, tall: u32) -> Vec<u8> {
      still(&RgbaImage::new(wide, tall)).unwrap().1
   }

   fn wanted(address: &str) -> Wanted {
      Wanted::of(address).unwrap()
   }

   fn frames(body: &[u8]) -> Vec<Frame> {
      GifDecoder::new(Cursor::new(body)).unwrap().into_frames().collect_frames().unwrap()
   }

   #[test]
   fn reads_what_is_asked_for() {
      let is = |wide, tall, moving| Wanted { wide, tall, moving };
      assert_eq!(wanted("a.b/icons/1/ab.png?size=48"), is(48, 48, false));
      assert_eq!(wanted("a.b/icons/1/a_ab.gif?size=64"), is(64, 64, true));
      let webp = "a.b/avatars/1/a_ab.webp?quality=lossless&size=80&animated=true";
      assert_eq!(wanted(webp), is(80, 80, true));
      assert_eq!(wanted("a.b/attachments/1/2/a.gif?width=40&height=30"), is(40, 30, true));
      assert_eq!(wanted("a.b/attachments/1/2/a.gif?format=webp&width=40"), is(40, LARGEST, false));
      for none in ["a.b/icons/1/ab.png", "a.b/x.png?size=0", "a.b/x.png?ex=5", "a.b/x.mp4?width=5"] {
         assert_eq!(Wanted::of(none), None, "{none}");
      }
   }

   #[test]
   fn an_animation_plays_on_in_small() {
      let (kind, body) = wanted("x/a_1.gif?size=16").shrink(&gif(64, 5)).unwrap();
      let frames = frames(&body);
      assert_eq!((kind, frames.len()), ("image/gif", 5));
      assert_eq!(frames[0].buffer().dimensions(), (16, 16));
      assert_eq!(frames[4].delay().numer_denom_ms(), (50, 1));
   }

   #[test]
   fn a_still_picture_of_an_animation_is_one_picture() {
      for size in [16, 512] {
         let (kind, body) = wanted(&format!("x/a_1.png?size={size}")).shrink(&gif(64, 5)).unwrap();
         let side = image::load_from_memory(&body).unwrap().width();
         assert_eq!((kind, side), ("image/png", size.min(64)));
      }
   }

   #[test]
   fn turns_a_phone_photo_the_right_way_up() {
      let mut photo = Vec::new();
      let mut encoder = JpegEncoder::new(&mut photo);
      // one entry, orientation 6: turned a quarter clockwise
      let exif = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
      encoder.set_exif_metadata(exif.to_vec()).unwrap();
      encoder.encode_image(&DynamicImage::new_rgb8(400, 200)).unwrap();
      let (_, body) = wanted("x/1.jpg?width=100&height=100").shrink(&photo).unwrap();
      let picture = image::load_from_memory(&body).unwrap();
      assert_eq!((picture.width(), picture.height()), (50, 100));
   }

   #[test]
   fn keeps_the_shape_and_what_is_small_enough() {
      let (_, body) = wanted("x/1.png?size=100").shrink(&png(400, 200)).unwrap();
      let picture = image::load_from_memory(&body).unwrap();
      assert_eq!((picture.width(), picture.height()), (100, 50));
      let (_, body) = wanted("x/1.png?width=300&height=100").shrink(&png(400, 200)).unwrap();
      let picture = image::load_from_memory(&body).unwrap();
      assert_eq!((picture.width(), picture.height()), (200, 100));
      assert_eq!(wanted("x/1.png?size=512").shrink(&png(400, 200)), None);
      assert_eq!(wanted("x/a_1.gif?size=64").shrink(&gif(64, 3)), None);
      assert_eq!(wanted("x/1.png?size=16").shrink(b"not a picture"), None);
   }
}
