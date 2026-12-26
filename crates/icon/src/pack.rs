//! The desktop icon containers: a Windows `.ico` and a macOS `.icns`.

use crate::{
   Error,
   Image,
   Shape,
};

/// The sizes Explorer and the taskbar ask for at 100 to 200 percent scaling.
/// These are stored as bitmaps, which every reader of the format takes, and
/// the 256 pixel one after them as a PNG.
const ICO_BITMAPS: [u8; 5] = [16, 24, 32, 48, 64];

/// `image` as a Windows icon file.
pub fn ico(image: &Image) -> Result<Vec<u8>, Error> {
   let mut entries = ICO_BITMAPS
      .iter()
      .map(|&side| (side, bitmap(image, side)))
      .collect::<Vec<_>>();
   // A side of 0 stands for 256.
   entries.push((0, image.render(Shape::Square, 256)?));

   let count = u16::try_from(entries.len()).unwrap_or(u16::MAX);
   let mut out = Vec::new();
   out.extend([0u16, 1, count].into_iter().flat_map(u16::to_le_bytes));
   let mut at = 6 + 16 * entries.len();
   for (side, data) in &entries {
      out.extend([*side, *side, 0, 0]);
      out.extend([1u16, 32].into_iter().flat_map(u16::to_le_bytes));
      out.extend(le(data.len()));
      out.extend(le(at));
      at += data.len();
   }
   for (_, data) in entries {
      out.extend(data);
   }
   Ok(out)
}

fn le(value: usize) -> [u8; 4] {
   u32::try_from(value).unwrap_or(u32::MAX).to_le_bytes()
}

/// A 32-bit icon bitmap: the header, the rows bottom-up in BGRA, then the
/// one-bit mask older readers go by, set where a pixel is clear.
fn bitmap(image: &Image, side: u8) -> Vec<u8> {
   let pixels = image.rgba(Shape::Square, u16::from(side));
   let width = usize::from(side);
   let mask_row = width.div_ceil(32) * 4;
   let mut out = Vec::with_capacity(40 + width * width * 4 + width * mask_row);
   out.extend(40u32.to_le_bytes());
   out.extend(i32::from(side).to_le_bytes());
   // Counts the mask's rows too.
   out.extend((i32::from(side) * 2).to_le_bytes());
   out.extend([1u16, 32].into_iter().flat_map(u16::to_le_bytes));
   out.extend([0u8; 24]);
   for row in pixels.chunks(width).rev() {
      for &[red, green, blue, alpha] in row {
         out.extend([blue, green, red, alpha]);
      }
   }
   for row in pixels.chunks(width).rev() {
      let mut bits = vec![0u8; mask_row];
      for (x, pixel) in row.iter().enumerate() {
         if pixel[3] == 0 {
            bits[x / 8] |= 0x80 >> (x % 8);
         }
      }
      out.extend(bits);
   }
   out
}

/// The `.icns` types that hold a PNG, with each one's side in pixels. The
/// 16 and 32 point icons come from their 2x entries (`ic11`, `ic12`), since
/// the 1x types of those sizes take no PNG before macOS 14.
const ICNS: [(&[u8; 4], u16); 8] = [
   (b"ic11", 32),
   (b"ic12", 64),
   (b"ic07", 128),
   (b"ic13", 256),
   (b"ic08", 256),
   (b"ic14", 512),
   (b"ic09", 512),
   (b"ic10", 1024),
];

/// `image` as a macOS icon file, drawn as a [`Shape::Tile`].
pub fn icns(image: &Image) -> Result<Vec<u8>, Error> {
   let mut body = Vec::new();
   let mut drawn: Vec<(u16, Vec<u8>)> = Vec::new();
   for (kind, side) in ICNS {
      let png = if let Some((_, png)) = drawn.iter().find(|(drawn, _)| *drawn == side) {
         png.clone()
      } else {
         let png = image.render(Shape::Tile, side)?;
         drawn.push((side, png.clone()));
         png
      };
      body.extend(kind);
      body.extend(be(png.len() + 8));
      body.extend(png);
   }
   let mut out = Vec::with_capacity(body.len() + 8);
   out.extend(b"icns");
   out.extend(be(body.len() + 8));
   out.extend(body);
   Ok(out)
}

fn be(value: usize) -> [u8; 4] {
   u32::try_from(value).unwrap_or(u32::MAX).to_be_bytes()
}

#[cfg(test)]
mod tests {
   use super::*;
   use crate::tests::{
      decode,
      png,
   };

   fn u32_at(data: &[u8], at: usize, big: bool) -> usize {
      let bytes = data[at..at + 4].try_into().unwrap();
      (if big {
         u32::from_be_bytes(bytes)
      } else {
         u32::from_le_bytes(bytes)
      }) as usize
   }

   /// Red on the left half, clear on the right.
   fn half() -> Image {
      Image::from_png(
         png(
            64,
            64,
            |x, _| if x < 32 { [255, 0, 0, 255] } else { [0; 4] },
         ),
         1024,
      )
      .unwrap()
   }

   #[test]
   fn ico_lists_each_size_where_it_is() {
      let ico = ico(&half()).unwrap();
      assert_eq!(ico[..6], [0, 0, 1, 0, 6, 0]);
      let mut end = 6 + 16 * 6;
      for (index, side) in [16usize, 24, 32, 48, 64, 256].into_iter().enumerate() {
         let entry = &ico[6 + 16 * index..][..16];
         assert_eq!(usize::from(entry[0]), side % 256);
         assert_eq!(entry[4..8], [1, 0, 32, 0]);
         let (size, at) = (u32_at(entry, 8, false), u32_at(entry, 12, false));
         assert_eq!(at, end);
         end += size;
         let data = &ico[at..at + size];
         if side == 256 {
            assert_eq!(decode(data).0, 256);
            continue;
         }
         assert_eq!(
            (
               u32_at(data, 0, false),
               u32_at(data, 4, false),
               u32_at(data, 8, false)
            ),
            (40, side, side * 2)
         );
         assert_eq!(size, 40 + side * side * 4 + side * side.div_ceil(32) * 4);
         // The bottom row comes first: red in BGRA, then clear.
         assert_eq!(data[40..44], [0, 0, 255, 255]);
         assert_eq!(data[40 + (side - 1) * 4..][..4], [0; 4]);
         let mask = &data[40 + side * side * 4..];
         assert_eq!((mask[0], mask[side / 8 - 1]), (0, 0xFF));
      }
      assert_eq!(end, ico.len());
   }

   #[test]
   fn icns_holds_a_png_per_type() {
      let icns = icns(&half()).unwrap();
      assert_eq!(&icns[..4], b"icns");
      assert_eq!(u32_at(&icns, 4, true), icns.len());
      let (mut at, mut kinds) = (8, Vec::new());
      while at < icns.len() {
         let len = u32_at(&icns, at + 4, true);
         let side = decode(&icns[at + 8..at + len]).0;
         kinds.push((icns[at..at + 4].try_into().unwrap(), side));
         at += len;
      }
      assert_eq!(at, icns.len());
      let expected = ICNS
         .iter()
         .map(|&(kind, side)| (*kind, u32::from(side)))
         .collect::<Vec<([u8; 4], u32)>>();
      assert_eq!(kinds, expected);
   }
}
