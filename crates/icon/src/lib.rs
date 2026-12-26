//! Decodes the PNG a user chose as their app icon and draws it as the files
//! each platform reads: Android's launcher bitmaps, iOS's opaque squares, a
//! Windows `.ico` and a macOS `.icns`.

mod pack;

use std::io::Cursor;

pub use pack::{
   icns,
   ico,
};

/// Bounds the decode buffer at 64 MiB.
pub const MAX_SIDE: u32 = 4096;

/// The share of a macOS icon's canvas its rounded tile covers (824 of 1024).
const TILE: f32 = 824.0 / 1024.0;
/// A macOS tile's corner radius, as a share of the tile's side.
const TILE_RADIUS: f32 = 0.225;

#[derive(Debug, flub::Error)]
pub enum Error {
   #[error("{0}")]
   Decode(String),
   #[error("{width}x{height} is larger than {MAX_SIDE}x{MAX_SIDE}")]
   TooLarge { width: u32, height: u32 },
   #[error("the image is empty")]
   Empty,
   #[error("{0}")]
   Encode(String),
}

/// What an icon file shows of the image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
   Square,
   /// Masked to a circle, for Android's `android:roundIcon`.
   Round,
   /// An Android adaptive icon's foreground layer: opaque, with the image in
   /// the middle 72 dp of the 108 dp layer, which is all launchers show.
   Foreground,
   /// Flattened onto white, since iOS draws an icon's clear pixels black.
   Opaque,
   /// A macOS icon: an image without clear pixels becomes the rounded tile
   /// other apps' icons are, and one with them is drawn as it is.
   Tile,
}

/// A decoded image, cropped to the square at its centre.
pub struct Image {
   png:    Vec<u8>,
   side:   u16,
   /// Premultiplied RGBA, `side` by `side`.
   pixels: Vec<[f32; 4]>,
   opaque: bool,
}

impl Image {
   /// Decodes a PNG, keeping at most `keep` pixels a side, the largest size
   /// it will be drawn at.
   pub fn from_png(png: Vec<u8>, keep: u16) -> Result<Self, Error> {
      let invalid = |err: png::DecodingError| Error::Decode(err.to_string());
      let mut decoder = png::Decoder::new(Cursor::new(&png[..]));
      decoder.set_transformations(png::Transformations::normalize_to_color8());
      let mut reader = decoder.read_info().map_err(invalid)?;
      let (width, height) = reader.info().size();
      if width > MAX_SIDE || height > MAX_SIDE {
         return Err(Error::TooLarge { width, height });
      }
      let bytes = reader
         .output_buffer_size()
         .ok_or(Error::TooLarge { width, height })?;
      let mut buffer = vec![0; bytes];
      let frame = reader.next_frame(&mut buffer).map_err(invalid)?;
      let channels = match frame.color_type {
         png::ColorType::Grayscale => 1,
         png::ColorType::GrayscaleAlpha => 2,
         png::ColorType::Rgb => 3,
         png::ColorType::Rgba => 4,
         png::ColorType::Indexed => {
            return Err(Error::Decode("palette was not expanded".into()));
         },
      };
      let side = u16::try_from(frame.width.min(frame.height)).map_err(|_| {
         Error::TooLarge {
            width:  frame.width,
            height: frame.height,
         }
      })?;
      if side == 0 || keep == 0 {
         return Err(Error::Empty);
      }
      let left = (frame.width as usize - usize::from(side)) / 2;
      let top = (frame.height as usize - usize::from(side)) / 2;
      let kept = side.min(keep);
      let pixels = resample(side, kept, |x, y| {
         let at = (top + usize::from(y)) * frame.line_size + (left + usize::from(x)) * channels;
         let [red, green, blue, alpha] = match buffer.get(at..at + channels) {
            Some(&[gray]) => [gray, gray, gray, u8::MAX],
            Some(&[gray, alpha]) => [gray, gray, gray, alpha],
            Some(&[red, green, blue]) => [red, green, blue, u8::MAX],
            Some(&[red, green, blue, alpha]) => [red, green, blue, alpha],
            _ => [0; 4],
         };
         let alpha = f32::from(alpha) / 255.0;
         [
            f32::from(red) / 255.0 * alpha,
            f32::from(green) / 255.0 * alpha,
            f32::from(blue) / 255.0 * alpha,
            alpha,
         ]
      });
      // Half a step of 8-bit alpha, which resampling an opaque image stays
      // well within.
      let opaque = pixels.iter().all(|pixel| pixel[3] > 1.0 - 0.5 / 255.0);
      Ok(Self {
         png,
         side: kept,
         pixels,
         opaque,
      })
   }

   /// The PNG as it was given.
   #[must_use]
   pub fn png(&self) -> &[u8] {
      &self.png
   }

   /// The image drawn as `shape`, `side` pixels square, as a PNG.
   pub fn render(&self, shape: Shape, side: u16) -> Result<Vec<u8>, Error> {
      if side == 0 {
         return Err(Error::Empty);
      }
      encode(side, &self.draw(shape, side))
   }

   /// The image drawn as `shape`, `side` pixels square, in straight RGBA.
   #[must_use]
   pub fn rgba(&self, shape: Shape, side: u16) -> Vec<[u8; 4]> {
      self.draw(shape, side).into_iter().map(straight).collect()
   }

   /// Premultiplied pixels of the image drawn as `shape`.
   fn draw(&self, shape: Shape, side: u16) -> Vec<[f32; 4]> {
      if side == 0 {
         return Vec::new();
      }
      match shape {
         Shape::Tile if self.opaque => {
            let inner = scaled(side, TILE);
            let margin = (side - inner) / 2;
            let image = self.resized(inner);
            let (half, radius) = (f32::from(inner) / 2.0, f32::from(inner) * TILE_RADIUS);
            let centre = f32::from(margin) + half;
            let mut pixels = vec![[0.0; 4]; usize::from(side) * usize::from(side)];
            for y in 0..inner {
               for x in 0..inner {
                  pixels[usize::from(y + margin) * usize::from(side) + usize::from(x + margin)] =
                     image[usize::from(y) * usize::from(inner) + usize::from(x)];
               }
            }
            // The distance inside a rounded square, negative outside it.
            masked(pixels, side, |x, y| {
               let (x, y) = (
                  (x - centre).abs() - half + radius,
                  (y - centre).abs() - half + radius,
               );
               radius - x.max(0.0).hypot(y.max(0.0)) - x.max(y).min(0.0)
            })
         },
         Shape::Square | Shape::Tile => self.resized(side),
         Shape::Round => {
            let radius = f32::from(side) / 2.0;
            masked(self.resized(side), side, |x, y| {
               radius - (x - radius).hypot(y - radius)
            })
         },
         Shape::Foreground => {
            let inner = scaled(side, 72.0 / 108.0);
            let margin = (side - inner) / 2;
            let image = self.resized(inner);
            let mut pixels = Vec::with_capacity(usize::from(side) * usize::from(side));
            for y in 0..side {
               let row = usize::from(y.saturating_sub(margin).min(inner - 1)) * usize::from(inner);
               for x in 0..side {
                  pixels.push(on_white(
                     image[row + usize::from(x.saturating_sub(margin).min(inner - 1))],
                  ));
               }
            }
            pixels
         },
         Shape::Opaque => self.resized(side).into_iter().map(on_white).collect(),
      }
   }

   fn resized(&self, side: u16) -> Vec<[f32; 4]> {
      let from = usize::from(self.side);
      resample(self.side, side, |x, y| {
         self.pixels[usize::from(y) * from + usize::from(x)]
      })
   }
}

/// `share` of `side`, rounded, and at least a pixel.
#[expect(
   clippy::cast_possible_truncation,
   clippy::cast_sign_loss,
   reason = "a share of a u16 fits one"
)]
fn scaled(side: u16, share: f32) -> u16 {
   ((f32::from(side) * share).round() as u16).clamp(1, side.max(1))
}

fn on_white([red, green, blue, alpha]: [f32; 4]) -> [f32; 4] {
   [
      red + 1.0 - alpha,
      green + 1.0 - alpha,
      blue + 1.0 - alpha,
      1.0,
   ]
}

/// `pixels` kept where `inside` is positive at the pixel's centre, with the
/// edge pixel covered by its share.
fn masked(mut pixels: Vec<[f32; 4]>, side: u16, inside: impl Fn(f32, f32) -> f32) -> Vec<[f32; 4]> {
   for (y, row) in (0..side).zip(pixels.chunks_mut(usize::from(side.max(1)))) {
      for (x, pixel) in (0..side).zip(row) {
         let coverage = (inside(f32::from(x) + 0.5, f32::from(y) + 0.5) + 0.5).clamp(0.0, 1.0);
         *pixel = pixel.map(|channel| channel * coverage);
      }
   }
   pixels
}

/// Area-averages the `from`-pixel square `pixel` reads to `to` pixels square.
fn resample(from: u16, to: u16, pixel: impl Fn(u16, u16) -> [f32; 4]) -> Vec<[f32; 4]> {
   let taps = taps(from, to);
   let width = usize::from(to);
   let mut rows = Vec::with_capacity(usize::from(from) * width);
   for y in 0..from {
      for column in &taps {
         rows.push(weighted(
            column.iter().map(|&(x, weight)| (pixel(x, y), weight)),
         ));
      }
   }
   let mut out = Vec::with_capacity(width * width);
   for row in &taps {
      for x in 0..width {
         out.push(weighted(
            row.iter()
               .map(|&(y, weight)| (rows[usize::from(y) * width + x], weight)),
         ));
      }
   }
   out
}

/// For each of `to` pixels, the `from` pixels under it and their share of it.
/// Drawing larger than the image repeats its nearest pixel.
fn taps(from: u16, to: u16) -> Vec<Vec<(u16, f32)>> {
   let scale = f32::from(from) / f32::from(to);
   (0..to)
      .map(|at| {
         let start = f32::from(at) * scale;
         let end = start + scale;
         #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "within 0..from"
         )]
         let (first, last) = (
            (start.floor() as u16).min(from - 1),
            (end.ceil() as u16).clamp(1, from),
         );
         let mut taps = (first..last)
            .filter_map(|source| {
               let cover = end.min(f32::from(source) + 1.0) - start.max(f32::from(source));
               (cover > 0.0).then_some((source, cover))
            })
            .collect::<Vec<_>>();
         if taps.is_empty() {
            taps.push((first, 1.0));
         }
         let total = taps.iter().map(|&(_, cover)| cover).sum::<f32>();
         for (_, cover) in &mut taps {
            *cover /= total;
         }
         taps
      })
      .collect()
}

#[expect(
   clippy::suboptimal_flops,
   reason = "wasm has no fused multiply-add, so mul_add becomes a slow libm call"
)]
fn weighted(samples: impl Iterator<Item = ([f32; 4], f32)>) -> [f32; 4] {
   let mut sum = [0.0; 4];
   for (pixel, weight) in samples {
      for (total, channel) in sum.iter_mut().zip(pixel) {
         *total += channel * weight;
      }
   }
   sum
}

fn straight([red, green, blue, alpha]: [f32; 4]) -> [u8; 4] {
   let straight = |channel: f32| if alpha > 0.0 { channel / alpha } else { 0.0 };
   [
      byte(straight(red)),
      byte(straight(green)),
      byte(straight(blue)),
      byte(alpha),
   ]
}

fn encode(side: u16, pixels: &[[f32; 4]]) -> Result<Vec<u8>, Error> {
   let data = pixels
      .iter()
      .flat_map(|&pixel| straight(pixel))
      .collect::<Vec<_>>();
   let failed = |err: png::EncodingError| Error::Encode(err.to_string());
   let mut png = Vec::new();
   let mut encoder = png::Encoder::new(&mut png, u32::from(side), u32::from(side));
   encoder.set_color(png::ColorType::Rgba);
   encoder.set_depth(png::BitDepth::Eight);
   let mut writer = encoder.write_header().map_err(failed)?;
   writer.write_image_data(&data).map_err(failed)?;
   writer.finish().map_err(failed)?;
   Ok(png)
}

#[expect(
   clippy::cast_possible_truncation,
   clippy::cast_sign_loss,
   reason = "clamped to 0..=255 first"
)]
fn byte(channel: f32) -> u8 {
   (channel * 255.0).round().clamp(0.0, 255.0) as u8
}

#[cfg(test)]
mod tests {
   use super::*;

   pub fn png(width: u32, height: u32, pixel: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
      let mut data = Vec::new();
      for y in 0..height {
         for x in 0..width {
            data.extend(pixel(x, y));
         }
      }
      let mut out = Vec::new();
      let mut encoder = png::Encoder::new(&mut out, width, height);
      encoder.set_color(png::ColorType::Rgba);
      encoder.set_depth(png::BitDepth::Eight);
      let mut writer = encoder.write_header().unwrap();
      writer.write_image_data(&data).unwrap();
      writer.finish().unwrap();
      out
   }

   /// A drawn PNG's side and RGBA pixels.
   pub fn decode(png: &[u8]) -> (u32, Vec<[u8; 4]>) {
      let mut reader = png::Decoder::new(Cursor::new(png)).read_info().unwrap();
      let mut buffer = vec![0; reader.output_buffer_size().unwrap()];
      let frame = reader.next_frame(&mut buffer).unwrap();
      assert_eq!(
         (frame.width, frame.color_type),
         (frame.height, png::ColorType::Rgba)
      );
      let pixels = buffer.as_chunks::<4>().0.to_vec();
      (frame.width, pixels)
   }

   const BLUE: [u8; 4] = [0, 0, 255, 255];

   #[test]
   fn refuses_what_it_cannot_draw() {
      let wide = png(MAX_SIDE + 1, 1, |_, _| [0; 4]);
      assert!(matches!(
         Image::from_png(wide, 432),
         Err(Error::TooLarge { .. })
      ));
      assert!(matches!(
         Image::from_png(b"GIF89a".to_vec(), 432),
         Err(Error::Decode(_))
      ));
      let icon = Image::from_png(png(4, 4, |_, _| BLUE), 432).unwrap();
      for shape in [
         Shape::Square,
         Shape::Round,
         Shape::Foreground,
         Shape::Opaque,
         Shape::Tile,
      ] {
         assert!(matches!(icon.render(shape, 0), Err(Error::Empty)));
         assert_eq!(icon.rgba(shape, 0), [] as [[u8; 4]; 0]);
      }
   }

   #[test]
   fn draws_each_shape_at_its_size() {
      // 300x200 crops to x 50..250.
      let icon = Image::from_png(
         png(300, 200, |x, y| {
            if (50..250).contains(&x) && !(x < 150 && y < 100) {
               BLUE
            } else {
               [0; 4]
            }
         }),
         432,
      )
      .unwrap();

      let (side, square) = decode(&icon.render(Shape::Square, 144).unwrap());
      assert_eq!(side, 144);
      assert_eq!(square[0][3], 0);
      assert_eq!([square[143], square[144 * 144 - 1]], [BLUE; 2]);
      assert_eq!(icon.rgba(Shape::Square, 144), square);

      let (side, round) = decode(&icon.render(Shape::Round, 144).unwrap());
      assert_eq!(side, 144);
      assert_eq!(round[144 * 144 - 1][3], 0);
      assert_eq!(round[100 * 144 + 100], BLUE);

      let (side, foreground) = decode(&icon.render(Shape::Foreground, 324).unwrap());
      assert_eq!(side, 324);
      assert!(foreground.iter().all(|pixel| pixel[3] == 255));
      assert_eq!(foreground[0], [255; 4]);
      assert_eq!(foreground[324 * 324 - 1], BLUE);

      let (_, opaque) = decode(&icon.render(Shape::Opaque, 120).unwrap());
      assert_eq!([opaque[0], opaque[119]], [[255; 4], BLUE]);

      // Clear pixels mean the image brings its own outline.
      assert_eq!(decode(&icon.render(Shape::Tile, 144).unwrap()).1, square);
   }

   #[test]
   fn rounds_an_opaque_image_into_a_tile() {
      let icon = Image::from_png(png(64, 64, |_, _| BLUE), 1024).unwrap();
      let (side, tile) = decode(&icon.render(Shape::Tile, 1024).unwrap());
      let at = |x: usize, y: usize| tile[y * side as usize + x];
      // The tile spans 100..924, and its corners are cut.
      assert_eq!([at(512, 512), at(102, 512), at(512, 921)], [BLUE; 3]);
      assert_eq!([at(98, 512)[3], at(104, 104)[3], at(920, 920)[3]], [0; 3]);
      // Larger than the image it came from, so every pixel repeats one.
      assert_eq!(at(300, 700), BLUE);
   }

   #[test]
   fn reads_gray_and_palette_images() {
      let encode = |color, palette: Option<(Vec<u8>, Vec<u8>)>, data: &[u8]| {
         let mut out = Vec::new();
         let mut encoder = png::Encoder::new(&mut out, 2, 2);
         encoder.set_color(color);
         encoder.set_depth(png::BitDepth::Eight);
         if let Some((palette, transparency)) = palette {
            encoder.set_palette(palette);
            encoder.set_trns(transparency);
         }
         let mut writer = encoder.write_header().unwrap();
         writer.write_image_data(data).unwrap();
         writer.finish().unwrap();
         out
      };

      let gray = Image::from_png(encode(png::ColorType::Grayscale, None, &[200; 4]), 432).unwrap();
      let (_, pixels) = decode(&gray.render(Shape::Square, 48).unwrap());
      assert!(pixels.iter().all(|&pixel| pixel == [200, 200, 200, 255]));

      // Index 0 is clear red, index 1 opaque blue.
      let palette = Some((vec![255, 0, 0, 0, 0, 255], vec![0, 255]));
      let indexed = encode(png::ColorType::Indexed, palette, &[0, 1, 1, 0]);
      let (_, pixels) = decode(
         &Image::from_png(indexed, 432)
            .unwrap()
            .render(Shape::Square, 48)
            .unwrap(),
      );
      assert_eq!(pixels[0][3], 0);
      assert_eq!(pixels[47], BLUE);
   }
}
