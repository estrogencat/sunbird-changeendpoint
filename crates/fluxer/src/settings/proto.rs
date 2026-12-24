//! Just enough protobuf for Discord's settings, and the base64 around it.
//!
//! A message is its fields in order, so whatever isn't read here is written
//! back as it came.

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Field {
   Varint(u64),
   Fixed64(u64),
   /// A string, a sub message or a packed list.
   Bytes(Vec<u8>),
   Fixed32(u32),
}

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct Message(pub Vec<(u32, Field)>);

impl Message {
   /// `None` when `bytes` are no message.
   #[must_use]
   pub fn read(mut bytes: &[u8]) -> Option<Self> {
      let mut fields = Vec::new();
      while !bytes.is_empty() {
         let tag = varint(&mut bytes)?;
         let number = u32::try_from(tag >> 3).ok().filter(|&number| number > 0)?;
         let field = match tag & 7 {
            0 => Field::Varint(varint(&mut bytes)?),
            1 => Field::Fixed64(u64::from_le_bytes(take(&mut bytes, 8)?.try_into().ok()?)),
            2 => {
               let length = usize::try_from(varint(&mut bytes)?).ok()?;
               Field::Bytes(take(&mut bytes, length)?.to_vec())
            },
            5 => Field::Fixed32(u32::from_le_bytes(take(&mut bytes, 4)?.try_into().ok()?)),
            _ => return None,
         };
         fields.push((number, field));
      }
      Some(Self(fields))
   }

   #[must_use]
   pub fn write(&self) -> Vec<u8> {
      let mut out = Vec::new();
      for (number, field) in &self.0 {
         let tag = u64::from(*number) << 3;
         match field {
            Field::Varint(value) => {
               push_varint(&mut out, tag);
               push_varint(&mut out, *value);
            },
            Field::Fixed64(value) => {
               push_varint(&mut out, tag | 1);
               out.extend(value.to_le_bytes());
            },
            Field::Bytes(value) => {
               push_varint(&mut out, tag | 2);
               push_varint(&mut out, value.len() as u64);
               out.extend(value);
            },
            Field::Fixed32(value) => {
               push_varint(&mut out, tag | 5);
               out.extend(value.to_le_bytes());
            },
         }
      }
      out
   }

   /// Every occurrence of field `number`.
   pub fn all(&self, number: u32) -> impl Iterator<Item = &Field> {
      self.0.iter().filter(move |(found, _)| *found == number).map(|(_, field)| field)
   }

   #[must_use]
   pub fn has(&self, number: u32) -> bool {
      self.all(number).next().is_some()
   }

   /// The last one counts, for anything but lists and sub messages.
   #[must_use]
   pub fn last(&self, number: u32) -> Option<&Field> {
      self.0.iter().rev().find(|(found, _)| *found == number).map(|(_, field)| field)
   }

   #[must_use]
   pub fn number(&self, number: u32) -> Option<u64> {
      match self.last(number)? {
         Field::Varint(value) | Field::Fixed64(value) => Some(*value),
         Field::Fixed32(value) => Some(u64::from(*value)),
         Field::Bytes(_) => None,
      }
   }

   #[must_use]
   pub fn text(&self, number: u32) -> Option<&str> {
      match self.last(number)? {
         Field::Bytes(bytes) => std::str::from_utf8(bytes).ok(),
         _ => None,
      }
   }

   /// The sub message at `number`. One that comes in parts is one message.
   #[must_use]
   pub fn message(&self, number: u32) -> Option<Self> {
      let mut found = false;
      let mut bytes = Vec::new();
      for field in self.all(number) {
         if let Field::Bytes(part) = field {
            found = true;
            bytes.extend_from_slice(part);
         }
      }
      found.then(|| Self::read(&bytes))?
   }

   /// A list of `fixed64`, packed or not.
   #[must_use]
   pub fn fixed64s(&self, number: u32) -> Vec<u64> {
      let mut out = Vec::new();
      for field in self.all(number) {
         match field {
            Field::Fixed64(value) => out.push(*value),
            Field::Bytes(packed) => {
               out.extend(packed.as_chunks::<8>().0.iter().map(|value| u64::from_le_bytes(*value)));
            },
            _ => {},
         }
      }
      out
   }

   pub fn remove(&mut self, number: u32) {
      self.0.retain(|(found, _)| *found != number);
   }

   /// Makes `field` the only field `number`.
   pub fn set(&mut self, number: u32, field: Field) {
      self.remove(number);
      self.0.push((number, field));
   }

   pub fn push(&mut self, number: u32, field: Field) {
      self.0.push((number, field));
   }

   /// Changes the sub message at `number`, or a new one.
   pub fn edit(&mut self, number: u32, change: impl FnOnce(&mut Self)) {
      let mut inner = self.message(number).unwrap_or_default();
      change(&mut inner);
      self.set(number, Field::Bytes(inner.write()));
   }

   /// A wrapper such as `StringValue`: a message whose field 1 is the value.
   /// A value of zero is left out.
   #[must_use]
   pub fn wrapped(value: Field) -> Field {
      let empty = match &value {
         Field::Varint(number) => *number == 0,
         Field::Bytes(bytes) => bytes.is_empty(),
         _ => false,
      };
      Field::Bytes(if empty { Vec::new() } else { Self(vec![(1, value)]).write() })
   }
}

fn take<'a>(bytes: &mut &'a [u8], length: usize) -> Option<&'a [u8]> {
   let (taken, rest) = bytes.split_at_checked(length)?;
   *bytes = rest;
   Some(taken)
}

fn varint(bytes: &mut &[u8]) -> Option<u64> {
   let mut value = 0;
   for shift in (0..64).step_by(7) {
      let byte = take(bytes, 1)?[0];
      value |= u64::from(byte & 0x7F) << shift;
      if byte < 0x80 {
         return Some(value);
      }
   }
   None
}

fn push_varint(out: &mut Vec<u8>, mut value: u64) {
   while value >= 0x80 {
      out.push(value.to_le_bytes()[0] | 0x80);
      value >>= 7;
   }
   out.push(value.to_le_bytes()[0]);
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

#[must_use]
pub fn to_base64(bytes: &[u8]) -> String {
   let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
   for chunk in bytes.chunks(3) {
      let mut word = [0; 4];
      word[1..=chunk.len()].copy_from_slice(chunk);
      let word = u32::from_be_bytes(word);
      for at in 0..4 {
         out.push(if at <= chunk.len() {
            char::from(ALPHABET[(word >> (18 - 6 * at) & 63) as usize])
         } else {
            '='
         });
      }
   }
   out
}

#[must_use]
pub fn from_base64(text: &str) -> Option<Vec<u8>> {
   let text = text.trim_end_matches('=');
   if text.len() % 4 == 1 {
      return None;
   }
   let mut out = Vec::with_capacity(text.len() * 3 / 4);
   let (mut word, mut bits) = (0_u32, 0);
   for found in text.bytes() {
      let value = ALPHABET.iter().position(|&letter| letter == found)?;
      word = (word << 6 | u32::try_from(value).ok()?) & 0x00FF_FFFF;
      bits += 6;
      if bits >= 8 {
         bits -= 8;
         out.push((word >> bits).to_le_bytes()[0]);
      }
   }
   Some(out)
}

#[cfg(test)]
mod tests {
   use super::{Field, Message, from_base64, to_base64};

   #[test]
   fn goes_there_and_back() {
      let message = Message(vec![
         (1, Field::Varint(u64::MAX)),
         (2, Field::Fixed64(200_000_000_000_000_001)),
         (300, Field::Bytes(b"text".to_vec())),
         (4, Field::Fixed32(7)),
         (5, Field::Varint(300)),
      ]);
      assert_eq!(Message::read(&message.write()), Some(message.clone()));
      assert_eq!(message.text(300), Some("text"));
      assert_eq!(message.number(5), Some(300));
      assert_eq!(Message(vec![(1, Field::Varint(150))]).write(), [0x08, 0x96, 0x01]);
   }

   #[test]
   fn refuses_broken_messages() {
      for bytes in [&[0x08][..], &[0x12, 0x05, 1], &[0x0B], &[0x00, 0x00], &[0x09, 1, 2], &[0xFF; 11]] {
         assert_eq!(Message::read(bytes), None, "{bytes:?}");
      }
      assert_eq!(Message::read(&[]), Some(Message::default()));
   }

   #[test]
   fn reads_lists_and_parts() {
      let packed: Vec<u8> = [5_u64, 6].iter().flat_map(|id| id.to_le_bytes()).collect();
      let message = Message(vec![(1, Field::Bytes(packed)), (1, Field::Fixed64(7))]);
      assert_eq!(message.fixed64s(1), [5, 6, 7]);
      let part = |number| Field::Bytes(Message(vec![(number, Field::Varint(1))]).write());
      let split = Message(vec![(9, part(1)), (9, part(2))]);
      assert!(split.message(9).is_some_and(|both| both.has(1) && both.has(2)));
      assert_eq!(split.message(8), None);
   }

   #[test]
   fn does_base64() {
      for (plain, coded) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foobar", "Zm9vYmFy")] {
         assert_eq!(to_base64(plain.as_bytes()), coded);
         assert_eq!(from_base64(coded).as_deref(), Some(plain.as_bytes()));
      }
      let all: Vec<u8> = (0..=255).collect();
      assert_eq!(from_base64(&to_base64(&all)), Some(all));
      assert_eq!(from_base64("Zg"), Some(b"f".to_vec()));
      assert_eq!(from_base64("a"), None);
      assert_eq!(from_base64("a b="), None);
   }
}
