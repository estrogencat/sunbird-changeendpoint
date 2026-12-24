//! A detour that the patcher writes into the app, as signed iOS code can't
//! change while it runs.
//!
//! The function starts with a jump to a piece of code in the unused end of
//! `__TEXT`. That goes on where a word in the unused end of `__DATA` says, and
//! with the function itself while the word is 0. In front of the code is what
//! the runtime has to know about the function, so it needs no locator.

/// The one for the color theme perk, whose facts are the perk's field and the
/// two ends of where the store has its user.
pub const THEME_PERK: Mark = *b"sunbird perks 1\0";

/// What a detour is for.
pub type Mark = [u8; 16];
pub type Facts = [u32; 4];

/// How many bytes one takes: the mark, the facts and 6 instructions.
pub const LEN: usize = CODE + 24;
const CODE: usize = size_of::<Mark>() + size_of::<Facts>();
/// The function as it was, for the runtime to call.
const ORIGINAL: usize = CODE + 16;

const HEADER: usize = 32;
const MAGIC: u32 = 0xFEED_FACF;
const SEGMENT: u32 = 0x19;
const WRITE: u32 = 2;
const EXECUTE: u32 = 4;

/// The unused ends of a 64-bit Mach-O's segments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Room {
   /// The address of [`LEN`] bytes behind the code, and where the file has
   /// them.
   pub code: usize,
   pub file: usize,
   /// The address of a word that can be written and is 0 at first.
   pub word: usize,
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
   bytes.get(at..)?.first_chunk().copied().map(u32::from_le_bytes)
}

fn word_at(bytes: &[u8], at: usize) -> Option<usize> {
   usize::try_from(u64::from_le_bytes(*bytes.get(at..)?.first_chunk()?)).ok()
}

/// How long the header and the load commands of the Mach-O that starts with
/// `header` are.
#[must_use]
pub fn header_len(header: &[u8; HEADER]) -> Option<usize> {
   (u32_at(header, 0)? == MAGIC).then_some(HEADER + u32_at(header, 20)? as usize)
}

impl Room {
   /// Reads it from the load commands in `header`, the start of the image or
   /// its file.
   #[must_use]
   pub fn of(header: &[u8]) -> Option<Self> {
      header_len(header.first_chunk()?)?;
      let (mut code, mut word) = (None, None);
      let mut at = HEADER;
      for _ in 0..u32_at(header, 16)? {
         let (kind, len) = (u32_at(header, at)?, u32_at(header, at + 4)? as usize);
         if kind == SEGMENT {
            let segment = header.get(at..at + len)?;
            let field = |at| word_at(segment, at);
            let (addr, size, file, on_disk) = (field(24)?, field(32)?, field(40)?, field(48)?);
            let mut used = addr;
            for section in 0..u32_at(segment, 64)? as usize {
               let section = 72 + section * 80;
               used = used.max(field(section + 32)? + field(section + 40)?);
            }
            let can = u32_at(segment, 60)?;
            let free = used.next_multiple_of(16);
            if can & EXECUTE != 0 && free + LEN <= addr + size.min(on_disk) {
               code = Some((free, file + (free - addr)));
            }
            if can & WRITE != 0 && segment[8..].starts_with(b"__DATA\0") && free + 16 <= addr + size {
               word = Some((addr + size - 8) & !7);
            }
         }
         at += len.max(8);
      }
      let (code, file) = code?;
      Some(Self { code, file, word: word? })
   }

   /// Its bytes for [`code`](Self::code), and the instruction that `target`
   /// starts with from now on instead of `first`.
   #[must_use]
   pub fn detour(&self, mark: &Mark, facts: Facts, target: usize, first: u32) -> Option<([u8; LEN], [u8; 4])> {
      // `sub sp, sp, #n` or `stp .., .., [sp, #-n]!`, which work anywhere
      if first & 0xFF00_03FF != 0xD100_03FF && first & 0xFFC0_03E0 != 0xA980_03E0 {
         return None;
      }
      let code = self.code + CODE;
      let words = [
         page_of_x16(code, self.word)?,
         // ldr x16, [x16, #the word in its page]
         0xF940_0210 | u32::try_from((self.word & 0xFFF) / 8).ok()? << 10,
         // cbz x16, the function
         0xB400_0050,
         // br x16
         0xD61F_0200,
         first,
         jump(self.code + ORIGINAL + 4, target + 4)?,
      ];
      let mut out = [0; LEN];
      out[..mark.len()].copy_from_slice(mark);
      let rest = facts.into_iter().chain(words).flat_map(u32::to_le_bytes);
      for (byte, value) in out[mark.len()..].iter_mut().zip(rest) {
         *byte = value;
      }
      Some((out, jump(target, code)?.to_le_bytes()))
   }
}

/// `b to`, at `from`.
fn jump(from: usize, to: usize) -> Option<u32> {
   let steps = i32::try_from((to.cast_signed() - from.cast_signed()) / 4).ok()?;
   (-0x200_0000..0x200_0000).contains(&steps).then_some(0x1400_0000 | steps.cast_unsigned() & 0x03FF_FFFF)
}

/// `adrp x16, the page of to`, at `from`.
fn page_of_x16(from: usize, to: usize) -> Option<u32> {
   let pages = i32::try_from((to >> 12).cast_signed() - (from >> 12).cast_signed()).ok()?;
   let bits = pages.cast_unsigned();
   (-0x10_0000..0x10_0000).contains(&pages).then_some(0x9000_0010 | (bits & 3) << 29 | (bits >> 2 & 0x7_FFFF) << 5)
}

/// A detour the patcher wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Written {
   pub facts:    Facts,
   /// How far the function as it was is into the bytes.
   pub original: usize,
}

impl Written {
   /// Reads it from what is at [`Room::code`].
   #[must_use]
   pub fn read(bytes: &[u8; LEN], mark: &Mark) -> Option<Self> {
      let mut facts = [0; 4];
      for (at, fact) in facts.iter_mut().enumerate() {
         *fact = u32_at(bytes, mark.len() + at * 4)?;
      }
      bytes.starts_with(mark).then_some(Self { facts, original: ORIGINAL })
   }
}

#[cfg(test)]
mod tests {
   use super::{CODE, HEADER, LEN, MAGIC, ORIGINAL, Room, THEME_PERK, Written};

   /// A load command for a segment with one section.
   fn segment(name: &str, [addr, size, file, on_disk]: [u64; 4], can: u32, used: u64) -> Vec<u8> {
      let mut out = vec![0; 152];
      out[..4].copy_from_slice(&0x19_u32.to_le_bytes());
      out[4..8].copy_from_slice(&152_u32.to_le_bytes());
      out[8..8 + name.len()].copy_from_slice(name.as_bytes());
      for (at, value) in [(24, addr), (32, size), (40, file), (48, on_disk), (72 + 32, addr), (72 + 40, used)] {
         out[at..at + 8].copy_from_slice(&value.to_le_bytes());
      }
      out[60..64].copy_from_slice(&can.to_le_bytes());
      out[64..68].copy_from_slice(&1_u32.to_le_bytes());
      out
   }

   fn image(text: u64) -> Vec<u8> {
      let commands = [
         segment("__TEXT", [0, 0x8000, 0, 0x8000], 5, text),
         segment("__DATA_CONST", [0x8000, 0x4000, 0x8000, 0x4000], 3, 0x10),
         segment("__DATA", [0x40_0000, 0x4000, 0xC000, 0x1000], 3, 0x3001),
      ];
      let mut out = vec![0; HEADER];
      out[..4].copy_from_slice(&MAGIC.to_le_bytes());
      out[16..20].copy_from_slice(&3_u32.to_le_bytes());
      out[20..24].copy_from_slice(&(3 * 152_u32).to_le_bytes());
      out.extend(commands.concat());
      out
   }

   #[test]
   fn finds_room() {
      let room = Room { code: 0x7010, file: 0x7010, word: 0x40_3FF8 };
      assert_eq!(Room::of(&image(0x7001)), Some(room));
      assert_eq!(Room::of(&image(0x7FF0)), None);
      assert_eq!(Room::of(&image(0x7001)[..200]), None);
      assert_eq!(Room::of(&[0; 64]), None);
   }

   #[test]
   fn writes_and_reads_one() {
      let room = Room::of(&image(0x7001)).unwrap();
      let (bytes, first) = room.detour(&THEME_PERK, [0x4C, 1, 2, 0], 0x1000, 0xD103_83FF).unwrap();
      let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
      // b 0x7030
      assert_eq!(u32::from_le_bytes(first), 0x1400_0000 | (0x6030 / 4));
      // adrp x16, 0x403000; ldr x16, [x16, #0xff8]
      assert_eq!((word(CODE), word(CODE + 4)), (0x9000_1FF0, 0xF947_FE10));
      // sub sp, sp, #0xe0; b 0x1004
      assert_eq!((word(ORIGINAL), word(ORIGINAL + 4)), (0xD103_83FF, 0x17FF_E7F0));
      let written = Written { facts: [0x4C, 1, 2, 0], original: ORIGINAL };
      assert_eq!(Written::read(&bytes, &THEME_PERK), Some(written));
      assert_eq!(Written::read(&[0; LEN], &THEME_PERK), None);
      // an `adrp` would point somewhere else from there
      assert!(room.detour(&THEME_PERK, [0; 4], 0x1000, 0x9000_0010).is_none());
   }
}
