//! Reads and writes property lists, so an `Info.plist` can be edited whether
//! the IPA carries it as XML or as a binary `bplist00`.

use std::{
   collections::HashMap,
   fmt::Write as _,
};

use base64::{
   Engine as _,
   engine::general_purpose::STANDARD,
};

/// Deeper than any `Info.plist` nests, and shallow enough to recurse over.
const MAX_DEPTH: usize = 64;
/// Bounds what a binary plist grows to when its objects are shared many
/// times over, in values plus their bytes.
const MAX_SIZE: usize = 4 << 20;
/// The bytes of base64 on each line of an XML `<data>`, as Apple writes it.
const DATA_LINE: usize = 68;

const BINARY_MAGIC: &[u8] = b"bplist00";
const TRAILER: usize = 32;
const XML_HEADER: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \
                          \"-//Apple//DTD PLIST 1.0//EN\" \
                          \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist \
                          version=\"1.0\">\n";

#[derive(Debug, PartialEq, Eq, flub::Error)]
pub enum Error {
   #[error("neither an XML nor a bplist00 property list")]
   Format,
   #[error("truncated")]
   Truncated,
   #[error("{0}")]
   Invalid(&'static str),
   #[error("{0} is not supported")]
   Unsupported(&'static str),
   #[error("{0} is not a dictionary")]
   NotDict(String),
}

/// The encoding a property list was read from, which it is written back in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
   Xml,
   Binary,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
   /// In file order.
   Dict(Vec<(String, Self)>),
   Array(Vec<Self>),
   String(String),
   Integer(i64),
   Real(f64),
   Bool(bool),
   Date(Date),
   Data(Vec<u8>),
   /// Only in binary plists (keyed archives).
   Uid(u64),
}

/// A date as its format holds it. A document goes back out in the format it
/// came in, so neither is ever converted to the other.
#[derive(Clone, Debug, PartialEq)]
pub enum Date {
   /// Seconds since 2001, in a binary plist.
   Seconds(f64),
   /// ISO 8601, in XML.
   Text(String),
}

impl Value {
   /// The dictionary under `key`, added empty when this dictionary has none.
   pub fn dict(&mut self, key: &str) -> Result<&mut Self, Error> {
      let entries = self.entries(key)?;
      let at = entries
         .iter()
         .position(|(name, _)| name == key)
         .unwrap_or_else(|| {
            entries.push((key.to_owned(), Self::Dict(Vec::new())));
            entries.len() - 1
         });
      match &mut entries[at].1 {
         value @ Self::Dict(_) => Ok(value),
         _ => Err(Error::NotDict(key.to_owned())),
      }
   }

   /// Sets `key`, in place when this dictionary already has it.
   pub fn set(&mut self, key: &str, value: Self) -> Result<(), Error> {
      let entries = self.entries(key)?;
      match entries.iter_mut().find(|(name, _)| name == key) {
         Some(entry) => entry.1 = value,
         None => entries.push((key.to_owned(), value)),
      }
      Ok(())
   }

   pub fn remove(&mut self, key: &str) -> Result<(), Error> {
      self.entries(key)?.retain(|(name, _)| name != key);
      Ok(())
   }

   #[cfg(test)]
   pub fn get(&self, key: &str) -> Option<&Self> {
      match self {
         Self::Dict(entries) => {
            entries
               .iter()
               .find(|(name, _)| name == key)
               .map(|entry| &entry.1)
         },
         _ => None,
      }
   }

   fn entries(&mut self, key: &str) -> Result<&mut Vec<(String, Self)>, Error> {
      match self {
         Self::Dict(entries) => Ok(entries),
         _ => Err(Error::NotDict(format!("the parent of {key}"))),
      }
   }
}

pub fn parse(data: &[u8]) -> Result<(Value, Format), Error> {
   if data.starts_with(BINARY_MAGIC) {
      return Ok((Binary::parse(data)?, Format::Binary));
   }
   if data.starts_with(b"bplist") {
      return Err(Error::Unsupported("this binary plist version"));
   }
   let text = std::str::from_utf8(data).map_err(|_| Error::Format)?;
   let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
   if !text.trim_start().starts_with('<') {
      return Err(Error::Format);
   }
   Ok((Xml { rest: text }.document()?, Format::Xml))
}

pub fn write(value: &Value, format: Format) -> Result<Vec<u8>, Error> {
   match format {
      Format::Binary => Flat::default().write(value),
      Format::Xml => {
         let mut out = String::from(XML_HEADER);
         write_xml(&mut out, value, 0)?;
         out.push_str("</plist>\n");
         Ok(out.into_bytes())
      },
   }
}

fn big_endian(bytes: &[u8]) -> Result<usize, Error> {
   let mut value = 0_u64;
   for &byte in bytes {
      if value >> 56 != 0 {
         return Err(Error::Invalid("a size or offset is too large"));
      }
      value = value << 8 | u64::from(byte);
   }
   usize::try_from(value).map_err(|_| Error::Invalid("a size or offset is too large"))
}

struct Binary<'a> {
   data:        &'a [u8],
   /// Where the offset table starts.
   table:       usize,
   offset_size: usize,
   ref_size:    usize,
   count:       usize,
   /// What is left of [`MAX_SIZE`].
   budget:      usize,
}

impl<'a> Binary<'a> {
   fn parse(data: &'a [u8]) -> Result<Value, Error> {
      let trailer = data
         .len()
         .checked_sub(TRAILER)
         .filter(|&at| at >= BINARY_MAGIC.len())
         .and_then(|at| data.get(at..))
         .ok_or(Error::Truncated)?;
      let (offset_size, ref_size) = (usize::from(trailer[6]), usize::from(trailer[7]));
      if !(1..=8).contains(&offset_size) || !(1..=8).contains(&ref_size) {
         return Err(Error::Invalid("the trailer's sizes are out of range"));
      }
      let count = big_endian(&trailer[8..16])?;
      let top = big_endian(&trailer[16..24])?;
      let table = big_endian(&trailer[24..32])?;
      count
         .checked_mul(offset_size)
         .and_then(|size| size.checked_add(table))
         .filter(|&end| end <= data.len() - TRAILER)
         .ok_or(Error::Invalid("the offset table runs past the file"))?;
      Self {
         data,
         table,
         offset_size,
         ref_size,
         count,
         budget: MAX_SIZE,
      }
      .object(top, 0)
   }

   fn bytes(&self, at: usize, len: usize) -> Result<&'a [u8], Error> {
      at.checked_add(len)
         .and_then(|end| self.data.get(at..end))
         .ok_or(Error::Truncated)
   }

   fn spend(&mut self, size: usize) -> Result<(), Error> {
      self.budget = self
         .budget
         .checked_sub(size.saturating_add(1))
         .ok_or(Error::Invalid("the objects repeat into too much data"))?;
      Ok(())
   }

   /// An object's count and where its contents start. A count of 15 or more
   /// follows the marker as an integer object.
   fn counted(&self, at: usize, low: u8) -> Result<(usize, usize), Error> {
      if low != 0xF {
         return Ok((usize::from(low), at + 1));
      }
      let marker = self.bytes(at + 1, 1)?[0];
      if marker >> 4 != 0x1 || marker & 0xF > 3 {
         return Err(Error::Invalid("a count is not an integer"));
      }
      let size = 1 << (marker & 0xF);
      Ok((big_endian(self.bytes(at + 2, size)?)?, at + 2 + size))
   }

   /// `count` object numbers starting at `at`.
   fn refs(&self, at: usize, count: usize) -> Result<Vec<usize>, Error> {
      let size = count.checked_mul(self.ref_size).ok_or(Error::Truncated)?;
      self
         .bytes(at, size)?
         .chunks_exact(self.ref_size)
         .map(big_endian)
         .collect()
   }

   fn object(&mut self, number: usize, depth: usize) -> Result<Value, Error> {
      if depth > MAX_DEPTH {
         return Err(Error::Invalid("nested too deeply"));
      }
      if number >= self.count {
         return Err(Error::Invalid("an object number is out of range"));
      }
      let at = big_endian(self.bytes(self.table + number * self.offset_size, self.offset_size)?)?;
      let marker = self.bytes(at, 1)?[0];
      let low = marker & 0xF;
      match marker >> 4 {
         0x0 if low == 0x8 || low == 0x9 => {
            self.spend(0)?;
            Ok(Value::Bool(low == 0x9))
         },
         0x1 if low <= 3 => {
            self.spend(0)?;
            let bytes = self.bytes(at + 1, 1 << low)?;
            // Only the 8-byte form is signed.
            let value = <[u8; 8]>::try_from(bytes).map_or_else(
               |_| {
                  bytes
                     .iter()
                     .fold(0, |value, &byte| value << 8 | i64::from(byte))
               },
               i64::from_be_bytes,
            );
            Ok(Value::Integer(value))
         },
         0x2 if low == 2 || low == 3 => {
            self.spend(0)?;
            Ok(Value::Real(self.real(at + 1, low)?))
         },
         0x3 if low == 3 => {
            self.spend(0)?;
            Ok(Value::Date(Date::Seconds(self.real(at + 1, low)?)))
         },
         0x4 => {
            let (count, start) = self.counted(at, low)?;
            self.spend(count)?;
            Ok(Value::Data(self.bytes(start, count)?.to_vec()))
         },
         0x5 | 0x6 => self.string(at, marker).map(Value::String),
         0x8 => {
            self.spend(0)?;
            let bytes = self.bytes(at + 1, usize::from(low) + 1)?;
            if bytes.len() > 8 {
               return Err(Error::Unsupported("a UID wider than 8 bytes"));
            }
            Ok(Value::Uid(
               bytes
                  .iter()
                  .fold(0, |value, &byte| value << 8 | u64::from(byte)),
            ))
         },
         0xA => {
            let (count, start) = self.counted(at, low)?;
            self.spend(count)?;
            self
               .refs(start, count)?
               .into_iter()
               .map(|number| self.object(number, depth + 1))
               .collect::<Result<_, _>>()
               .map(Value::Array)
         },
         0xD => {
            let (count, start) = self.counted(at, low)?;
            self.spend(count)?;
            // Bounded by the file through the keys read just before.
            let keys = self.refs(start, count)?;
            let values = self.refs(start + count * self.ref_size, count)?;
            keys
               .into_iter()
               .zip(values)
               .map(|(key, value)| Ok((self.key(key)?, self.object(value, depth + 1)?)))
               .collect::<Result<_, _>>()
               .map(Value::Dict)
         },
         0x0 => Err(Error::Unsupported("a null")),
         0x1 => Err(Error::Unsupported("an integer wider than 8 bytes")),
         0x7 => Err(Error::Unsupported("a UTF-8 string")),
         0xB | 0xC => Err(Error::Unsupported("a set")),
         _ => Err(Error::Invalid("an unknown object type")),
      }
   }

   fn real(&self, at: usize, low: u8) -> Result<f64, Error> {
      let bytes = self.bytes(at, 1 << low)?;
      Ok(match <[u8; 8]>::try_from(bytes) {
         Ok(bytes) => f64::from_be_bytes(bytes),
         Err(_) => {
            f64::from(f32::from_be_bytes(
               <[u8; 4]>::try_from(bytes).map_err(|_| Error::Truncated)?,
            ))
         },
      })
   }

   fn key(&mut self, number: usize) -> Result<String, Error> {
      if number >= self.count {
         return Err(Error::Invalid("an object number is out of range"));
      }
      let at = big_endian(self.bytes(self.table + number * self.offset_size, self.offset_size)?)?;
      let marker = self.bytes(at, 1)?[0];
      match marker >> 4 {
         0x5 | 0x6 => self.string(at, marker),
         _ => Err(Error::Unsupported("a dictionary key that is not a string")),
      }
   }

   /// An ASCII (`0x5`) or UTF-16 (`0x6`) string.
   fn string(&mut self, at: usize, marker: u8) -> Result<String, Error> {
      let (count, start) = self.counted(at, marker & 0xF)?;
      self.spend(count)?;
      if marker >> 4 == 0x5 {
         let bytes = self.bytes(start, count)?;
         if !bytes.is_ascii() {
            return Err(Error::Invalid("an ASCII string holds other bytes"));
         }
         return Ok(bytes.iter().copied().map(char::from).collect());
      }
      let size = count.checked_mul(2).ok_or(Error::Truncated)?;
      let units = self
         .bytes(start, size)?
         .as_chunks::<2>()
         .0
         .iter()
         .map(|&pair| u16::from_be_bytes(pair))
         .collect::<Vec<_>>();
      String::from_utf16(&units).map_err(|_| Error::Invalid("a string is not UTF-16"))
   }
}

/// A binary plist's objects, numbered in the order they were added.
#[derive(Default)]
struct Flat<'v> {
   objects: Vec<Object>,
   /// Strings are written once, as Apple's writer does: an `Info.plist`
   /// repeats its keys.
   strings: HashMap<&'v str, usize>,
}

enum Object {
   /// A marker and its contents, ready to write.
   Scalar(Vec<u8>),
   Array(Vec<usize>),
   Dict {
      keys:   Vec<usize>,
      values: Vec<usize>,
   },
}

/// The bytes a number up to `largest` takes, of the widths Apple writes.
const fn width(largest: u64) -> u8 {
   match largest {
      0..=0xFF => 1,
      0x100..=0xFFFF => 2,
      0x1_0000..=0xFFFF_FFFF => 4,
      _ => 8,
   }
}

fn put(out: &mut Vec<u8>, value: u64, width: u8) {
   out.extend_from_slice(&value.to_be_bytes()[8 - usize::from(width)..]);
}

/// An integer object. Negative numbers take the 8-byte form, the signed one.
fn put_integer(out: &mut Vec<u8>, value: i64) {
   let (low, width) = match value {
      0..=0xFF => (0, 1),
      0x100..=0xFFFF => (1, 2),
      0x1_0000..=0xFFFF_FFFF => (2, 4),
      _ => (3, 8),
   };
   out.push(0x10 | low);
   out.extend_from_slice(&value.to_be_bytes()[8 - width..]);
}

/// A marker of `kind` with `count`, which follows as an integer from 15 up.
fn put_marker(out: &mut Vec<u8>, kind: u8, count: usize) -> Result<(), Error> {
   if let Some(low) = u8::try_from(count).ok().filter(|&low| low < 0xF) {
      out.push(kind << 4 | low);
   } else {
      out.push(kind << 4 | 0xF);
      put_integer(
         out,
         i64::try_from(count).map_err(|_| Error::Invalid("too many items"))?,
      );
   }
   Ok(())
}

impl<'v> Flat<'v> {
   fn write(mut self, root: &'v Value) -> Result<Vec<u8>, Error> {
      self.add(root, 0)?;
      let ref_size = width(self.objects.len() as u64);
      let mut out = BINARY_MAGIC.to_vec();
      let mut offsets = Vec::with_capacity(self.objects.len());
      for object in &self.objects {
         offsets.push(out.len() as u64);
         match object {
            Object::Scalar(bytes) => out.extend_from_slice(bytes),
            Object::Array(items) => {
               put_marker(&mut out, 0xA, items.len())?;
               for &item in items {
                  put(&mut out, item as u64, ref_size);
               }
            },
            Object::Dict { keys, values } => {
               put_marker(&mut out, 0xD, keys.len())?;
               for &number in keys.iter().chain(values) {
                  put(&mut out, number as u64, ref_size);
               }
            },
         }
      }
      let table = out.len() as u64;
      let offset_size = width(table);
      for offset in offsets {
         put(&mut out, offset, offset_size);
      }
      out.extend_from_slice(&[0; 6]);
      out.extend_from_slice(&[offset_size, ref_size]);
      // The object count, the root's number and where the offsets start.
      for field in [self.objects.len() as u64, 0, table] {
         put(&mut out, field, 8);
      }
      Ok(out)
   }

   /// Adds `value` and everything in it, returning its object number.
   fn add(&mut self, value: &'v Value, depth: usize) -> Result<usize, Error> {
      if depth > MAX_DEPTH {
         return Err(Error::Invalid("nested too deeply"));
      }
      let number = self.objects.len();
      let mut bytes = Vec::new();
      match value {
         Value::String(text) => return self.string(text),
         Value::Array(items) => {
            self.objects.push(Object::Array(Vec::new()));
            let items = items
               .iter()
               .map(|item| self.add(item, depth + 1))
               .collect::<Result<_, _>>()?;
            self.objects[number] = Object::Array(items);
            return Ok(number);
         },
         Value::Dict(entries) => {
            self.objects.push(Object::Array(Vec::new()));
            let keys = entries
               .iter()
               .map(|(key, _)| self.string(key))
               .collect::<Result<_, _>>()?;
            let values = entries
               .iter()
               .map(|(_, value)| self.add(value, depth + 1))
               .collect::<Result<_, _>>()?;
            self.objects[number] = Object::Dict { keys, values };
            return Ok(number);
         },
         Value::Integer(value) => put_integer(&mut bytes, *value),
         Value::Real(value) => {
            bytes.push(0x23);
            bytes.extend_from_slice(&value.to_be_bytes());
         },
         Value::Bool(value) => bytes.push(if *value { 0x09 } else { 0x08 }),
         Value::Date(Date::Seconds(seconds)) => {
            bytes.push(0x33);
            bytes.extend_from_slice(&seconds.to_be_bytes());
         },
         Value::Date(Date::Text(_)) => {
            return Err(Error::Unsupported("an XML date in a binary plist"));
         },
         Value::Data(data) => {
            put_marker(&mut bytes, 0x4, data.len())?;
            bytes.extend_from_slice(data);
         },
         Value::Uid(value) => {
            let width = width(*value);
            bytes.push(0x80 | (width - 1));
            put(&mut bytes, *value, width);
         },
      }
      self.objects.push(Object::Scalar(bytes));
      Ok(number)
   }

   fn string(&mut self, text: &'v str) -> Result<usize, Error> {
      if let Some(&number) = self.strings.get(text) {
         return Ok(number);
      }
      let mut bytes = Vec::new();
      if text.is_ascii() {
         put_marker(&mut bytes, 0x5, text.len())?;
         bytes.extend_from_slice(text.as_bytes());
      } else {
         put_marker(&mut bytes, 0x6, text.encode_utf16().count())?;
         bytes.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
      }
      let number = self.objects.len();
      self.objects.push(Object::Scalar(bytes));
      self.strings.insert(text, number);
      Ok(number)
   }
}

/// What is left to read of an XML plist.
struct Xml<'a> {
   rest: &'a str,
}

impl<'a> Xml<'a> {
   fn document(mut self) -> Result<Value, Error> {
      self.skip_misc()?;
      let wrapped = self.rest.starts_with("<plist");
      if wrapped {
         let (_, empty) = self.open()?;
         if empty {
            return Err(Error::Invalid("the plist is empty"));
         }
      }
      let value = self.value(0)?;
      if wrapped {
         self.close("plist")?;
      }
      self.skip_misc()?;
      if !self.rest.is_empty() {
         return Err(Error::Invalid("text follows the plist"));
      }
      Ok(value)
   }

   /// Skips white space, comments, processing instructions and the doctype.
   fn skip_misc(&mut self) -> Result<(), Error> {
      loop {
         self.rest = self.rest.trim_start();
         let end = if self.rest.starts_with("<!--") {
            "-->"
         } else if self.rest.starts_with("<?") {
            "?>"
         } else if self.rest.starts_with("<!") {
            ">"
         } else {
            return Ok(());
         };
         let at = self.rest.find(end).ok_or(Error::Truncated)?;
         self.rest = &self.rest[at + end.len()..];
      }
   }

   /// Reads a start tag: its name, and whether it closed itself.
   fn open(&mut self) -> Result<(&'a str, bool), Error> {
      self.skip_misc()?;
      let tag = self
         .rest
         .strip_prefix('<')
         .filter(|tag| !tag.starts_with('/'))
         .ok_or(Error::Invalid("expected an element"))?;
      let end = tag.find('>').ok_or(Error::Truncated)?;
      self.rest = &tag[end + 1..];
      let tag = &tag[..end];
      let (tag, empty) = tag
         .strip_suffix('/')
         .map_or((tag, false), |tag| (tag, true));
      let name = tag.split_ascii_whitespace().next().unwrap_or_default();
      Ok((name, empty))
   }

   /// Whether `</name>` comes next, which it then reads.
   fn closes(&mut self, name: &str) -> Result<bool, Error> {
      self.skip_misc()?;
      let Some(tag) = self.rest.strip_prefix("</") else {
         return Ok(false);
      };
      let end = tag.find('>').ok_or(Error::Truncated)?;
      if tag[..end].trim_end() != name {
         return Err(Error::Invalid("an element is closed by another's tag"));
      }
      self.rest = &tag[end + 1..];
      Ok(true)
   }

   fn close(&mut self, name: &str) -> Result<(), Error> {
      if self.closes(name)? {
         Ok(())
      } else {
         Err(Error::Invalid("an element is not closed"))
      }
   }

   /// The text up to `</name>`, with entities and CDATA sections decoded.
   fn text(&mut self, name: &str) -> Result<String, Error> {
      let mut text = String::new();
      loop {
         let at = self.rest.find(['<', '&']).ok_or(Error::Truncated)?;
         text.push_str(&self.rest[..at]);
         self.rest = &self.rest[at..];
         if let Some(data) = self.rest.strip_prefix("<![CDATA[") {
            let end = data.find("]]>").ok_or(Error::Truncated)?;
            text.push_str(&data[..end]);
            self.rest = &data[end + 3..];
         } else if let Some(entity) = self.rest.strip_prefix('&') {
            let end = entity.find(';').ok_or(Error::Truncated)?;
            text.push(decode_entity(&entity[..end])?);
            self.rest = &entity[end + 1..];
         } else if let Some(comment) = self.rest.strip_prefix("<!--") {
            let end = comment.find("-->").ok_or(Error::Truncated)?;
            self.rest = &comment[end + 3..];
         } else {
            self.close(name)?;
            return Ok(text);
         }
      }
   }

   fn value(&mut self, depth: usize) -> Result<Value, Error> {
      if depth > MAX_DEPTH {
         return Err(Error::Invalid("nested too deeply"));
      }
      let (name, empty) = self.open()?;
      let text = |xml: &mut Self| {
         if empty {
            Ok(String::new())
         } else {
            xml.text(name)
         }
      };
      match name {
         "dict" => {
            let mut entries = Vec::new();
            while !empty && !self.closes("dict")? {
               let (key, no_key) = self.open()?;
               if key != "key" {
                  return Err(Error::Invalid("a dictionary entry has no key"));
               }
               let key = if no_key {
                  String::new()
               } else {
                  self.text("key")?
               };
               entries.push((key, self.value(depth + 1)?));
            }
            Ok(Value::Dict(entries))
         },
         "array" => {
            let mut items = Vec::new();
            while !empty && !self.closes("array")? {
               items.push(self.value(depth + 1)?);
            }
            Ok(Value::Array(items))
         },
         "string" => text(self).map(Value::String),
         "integer" => {
            text(self)?
               .trim()
               .parse()
               .map(Value::Integer)
               .map_err(|_| Error::Unsupported("an integer that is not 64 signed bits of decimal"))
         },
         "real" => {
            text(self)?
               .trim()
               .parse()
               .map(Value::Real)
               .map_err(|_| Error::Invalid("a real is not a number"))
         },
         "true" | "false" => {
            text(self)?;
            Ok(Value::Bool(name == "true"))
         },
         "date" => Ok(Value::Date(Date::Text(text(self)?.trim().to_owned()))),
         "data" => {
            let mut encoded = text(self)?.into_bytes();
            encoded.retain(|byte| !byte.is_ascii_whitespace());
            STANDARD
               .decode(encoded)
               .map(Value::Data)
               .map_err(|_| Error::Invalid("data is not base64"))
         },
         _ => Err(Error::Invalid("an unknown element")),
      }
   }
}

fn decode_entity(name: &str) -> Result<char, Error> {
   let code = match name {
      "lt" => return Ok('<'),
      "gt" => return Ok('>'),
      "amp" => return Ok('&'),
      "quot" => return Ok('"'),
      "apos" => return Ok('\''),
      _ => {
         name.strip_prefix("#x").map_or_else(
            || {
               name
                  .strip_prefix('#')
                  .and_then(|decimal| decimal.parse().ok())
            },
            |hex| u32::from_str_radix(hex, 16).ok(),
         )
      },
   };
   code
      .and_then(char::from_u32)
      .ok_or(Error::Unsupported("an entity XML does not define"))
}

fn push_escaped(out: &mut String, text: &str) {
   for character in text.chars() {
      match character {
         '<' => out.push_str("&lt;"),
         '>' => out.push_str("&gt;"),
         '&' => out.push_str("&amp;"),
         other => out.push(other),
      }
   }
}

fn push_element(out: &mut String, name: &str, text: &str) {
   let _ = write!(out, "<{name}>");
   push_escaped(out, text);
   let _ = writeln!(out, "</{name}>");
}

/// Writes `value` the way Apple's tools lay XML out, a tab for each level.
fn write_xml(out: &mut String, value: &Value, depth: usize) -> Result<(), Error> {
   if depth > MAX_DEPTH {
      return Err(Error::Invalid("nested too deeply"));
   }
   let indent = "\t".repeat(depth);
   out.push_str(&indent);
   match value {
      Value::Dict(entries) if entries.is_empty() => out.push_str("<dict/>\n"),
      Value::Dict(entries) => {
         out.push_str("<dict>\n");
         for (key, value) in entries {
            out.push_str(&indent);
            out.push('\t');
            push_element(out, "key", key);
            write_xml(out, value, depth + 1)?;
         }
         let _ = writeln!(out, "{indent}</dict>");
      },
      Value::Array(items) if items.is_empty() => out.push_str("<array/>\n"),
      Value::Array(items) => {
         out.push_str("<array>\n");
         for item in items {
            write_xml(out, item, depth + 1)?;
         }
         let _ = writeln!(out, "{indent}</array>");
      },
      Value::String(text) => push_element(out, "string", text),
      Value::Integer(value) => push_element(out, "integer", &value.to_string()),
      Value::Real(value) => {
         // The spellings Apple's reader takes for what is not a number.
         let text = if value.is_nan() {
            "nan".to_owned()
         } else if value.is_infinite() {
            format!("{}infinity", if *value > 0.0 { '+' } else { '-' })
         } else {
            value.to_string()
         };
         push_element(out, "real", &text);
      },
      Value::Bool(value) => {
         let _ = writeln!(out, "<{value}/>");
      },
      Value::Date(Date::Text(text)) => push_element(out, "date", text),
      Value::Date(Date::Seconds(_)) => {
         return Err(Error::Unsupported("a binary date in an XML plist"));
      },
      Value::Data(data) => {
         out.push_str("<data>\n");
         for line in STANDARD.encode(data).as_bytes().chunks(DATA_LINE) {
            out.push_str(&indent);
            // Base64 is ASCII.
            out.extend(line.iter().copied().map(char::from));
            out.push('\n');
         }
         let _ = writeln!(out, "{indent}</data>");
      },
      Value::Uid(_) => return Err(Error::Unsupported("a UID in an XML plist")),
   }
   Ok(())
}

#[cfg(test)]
mod tests {
   use super::*;

   /// Laid out the way Apple's tools write XML, so writing it back gives the
   /// same bytes.
   const SAMPLE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>ascii</key>
	<string>AppIcon &lt;60x60&gt; &amp; more</string>
	<key>utf16</key>
	<string>Sünbird 🐦</string>
	<key>empty</key>
	<string></string>
	<key>small</key>
	<integer>7</integer>
	<key>medium</key>
	<integer>40000</integer>
	<key>large</key>
	<integer>3000000000</integer>
	<key>huge</key>
	<integer>5000000000000</integer>
	<key>negative</key>
	<integer>-2</integer>
	<key>real</key>
	<real>83.5</real>
	<key>yes</key>
	<true/>
	<key>no</key>
	<false/>
	<key>date</key>
	<date>2026-12-20T10:30:00Z</date>
	<key>data</key>
	<data>
	AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8gISIjJCUmJygpKissLS4vMDEy
	MzQ1Njc4OTo7PD0+Pw==
	</data>
	<key>none</key>
	<array/>
	<key>nothing</key>
	<dict/>
	<key>many</key>
	<array>
		<integer>0</integer>
		<integer>1</integer>
		<integer>2</integer>
		<integer>3</integer>
		<integer>4</integer>
		<integer>5</integer>
		<integer>6</integer>
		<integer>7</integer>
		<integer>8</integer>
		<integer>9</integer>
		<integer>10</integer>
		<integer>11</integer>
		<integer>12</integer>
		<integer>13</integer>
		<integer>14</integer>
		<integer>15</integer>
		<string>ascii</string>
	</array>
	<key>nested</key>
	<dict>
		<key>ascii</key>
		<array>
			<dict>
				<key>yes</key>
				<false/>
			</dict>
		</array>
	</dict>
</dict>
</plist>
"#;

   /// [`SAMPLE`] through `plutil -convert binary1`, in base64.
   const APPLE: &str = "YnBsaXN0MDDfEBEBAgMEBQYHCAkKCwwNDg8QERITFBUWJicoKSorLjAxMjM0VWVtcHR5VHJlYWxVYXNja\
                        WlVc21hbGxUbWFueVV1dGYxNlRub25lVm1lZGl1bVRkYXRlVGRhdGFWbmVzdGVkUm5vU3llc1VsYXJnZV\
                        RodWdlWG5lZ2F0aXZlV25vdGhpbmdQI0BU4AAAAAAAXxAWQXBwSWNvbiA8NjB4NjA+ICYgbW9yZRAHrxA\
                        RFxgZGhscHRUeHyAhIiMkJQMQABABEAIQAxAEEAUQBhAIEAkQChALEAwQDRAOEA9qAFMA/ABuAGIAaQBy\
                        AGQAINg93CagEZxAM0HIa/LUAAAATxBAAAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8gISIjJ\
                        CUmJygpKissLS4vMDEyMzQ1Njc4OTo7PD0+P9EDLKEt0Q0uCAgJErLQXgATAAAEjCc5UAAT//////////\
                        7QAAgALQAzADgAPgBEAEkATwBUAFsAYABlAGwAbwBzAHkAfgCHAI8AkACZALIAtADIAMoAzADOANAA0gD\
                        UANYA2ADaANwA3gDgAOIA5ADmAPsA/AD/AQgBSwFOAVABUwFUAVUBVgFbAWQBbQAAAAAAAAIBAAAAAAAA\
                        ADUAAAAAAAAAAAAAAAAAAAFu";

   fn apple() -> Vec<u8> {
      STANDARD.decode(APPLE).unwrap()
   }

   /// `value` with every dictionary's keys in order, which Apple's binary
   /// writer does not keep.
   fn sorted(value: Value) -> Value {
      match value {
         Value::Dict(mut entries) => {
            entries.sort_by(|left, right| left.0.cmp(&right.0));
            Value::Dict(
               entries
                  .into_iter()
                  .map(|(key, value)| (key, sorted(value)))
                  .collect(),
            )
         },
         Value::Array(items) => Value::Array(items.into_iter().map(sorted).collect()),
         other => other,
      }
   }

   #[test]
   fn reads_xml() {
      let (value, format) = parse(SAMPLE.as_bytes()).unwrap();
      assert_eq!(format, Format::Xml);
      let string = |text: &str| Value::String(text.to_owned());
      assert_eq!(value.get("ascii"), Some(&string("AppIcon <60x60> & more")));
      assert_eq!(value.get("utf16"), Some(&string("Sünbird 🐦")));
      assert_eq!(value.get("empty"), Some(&string("")));
      assert_eq!(value.get("huge"), Some(&Value::Integer(5_000_000_000_000)));
      assert_eq!(value.get("negative"), Some(&Value::Integer(-2)));
      assert_eq!(value.get("real"), Some(&Value::Real(83.5)));
      assert_eq!(value.get("yes"), Some(&Value::Bool(true)));
      assert_eq!(
         value.get("date"),
         Some(&Value::Date(Date::Text("2026-12-20T10:30:00Z".to_owned())))
      );
      assert_eq!(value.get("data"), Some(&Value::Data((0..64).collect())));
      assert_eq!(value.get("none"), Some(&Value::Array(Vec::new())));
      assert_eq!(
         value.get("nested").and_then(|nested| nested.get("ascii")),
         Some(&Value::Array(vec![Value::Dict(vec![(
            "yes".to_owned(),
            Value::Bool(false)
         )])]))
      );
   }

   #[test]
   fn reads_the_binary_plist_apple_writes() {
      let (mut binary, format) = parse(&apple()).unwrap();
      assert_eq!(format, Format::Binary);
      assert_eq!(
         binary.get("date"),
         Some(&Value::Date(Date::Seconds(819_455_400.0)))
      );
      // The one value the two formats hold differently.
      let (mut xml, _) = parse(SAMPLE.as_bytes()).unwrap();
      binary.remove("date").unwrap();
      xml.remove("date").unwrap();
      assert_eq!(sorted(binary), sorted(xml));
   }

   #[test]
   fn writes_back_what_it_read() {
      assert_eq!(
         String::from_utf8(write(&parse(SAMPLE.as_bytes()).unwrap().0, Format::Xml).unwrap())
            .unwrap(),
         SAMPLE
      );

      let (value, _) = parse(&apple()).unwrap();
      let written = write(&value, Format::Binary).unwrap();
      assert_eq!(parse(&written).unwrap(), (value, Format::Binary));
      // Apple's writer shares more than strings, so this one is larger.
      assert!(written.len() < apple().len() + 64);
   }

   #[test]
   fn writes_every_width_of_reference_and_count() {
      let items = (0..70_000)
         .map(|number| Value::String(number.to_string()))
         .chain([
            Value::Uid(7),
            Value::Uid(70_000),
            Value::Real(f64::INFINITY),
         ])
         .collect::<Vec<_>>();
      let value = Value::Dict(vec![
         ("items".to_owned(), Value::Array(items)),
         ("data".to_owned(), Value::Data(vec![9; 300])),
      ]);
      let written = write(&value, Format::Binary).unwrap();
      assert_eq!(parse(&written).unwrap().0, value);
   }

   #[test]
   fn keeps_what_only_one_format_holds_out_of_the_other() {
      let date = Value::Date(Date::Seconds(1.0));
      assert_eq!(
         write(&date, Format::Xml),
         Err(Error::Unsupported("a binary date in an XML plist"))
      );
      assert!(write(&Value::Uid(1), Format::Xml).is_err());
      assert!(write(&Value::Date(Date::Text(String::new())), Format::Binary).is_err());
   }

   #[test]
   fn edits_dictionaries() {
      let mut value = Value::Dict(vec![("name".to_owned(), Value::Bool(true))]);
      value
         .dict("icons")
         .unwrap()
         .set("file", Value::Integer(1))
         .unwrap();
      value
         .dict("icons")
         .unwrap()
         .set("file", Value::Integer(2))
         .unwrap();
      value.remove("name").unwrap();
      assert_eq!(
         value,
         Value::Dict(vec![(
            "icons".to_owned(),
            Value::Dict(vec![("file".to_owned(), Value::Integer(2))])
         )])
      );
      assert_eq!(
         value.dict("icons").unwrap().dict("file"),
         Err(Error::NotDict("file".to_owned()))
      );
      assert!(Value::Bool(true).set("key", Value::Bool(true)).is_err());
   }

   #[test]
   fn refuses_what_is_not_a_plist() {
      assert_eq!(parse(b"{ CFBundleName = Discord; }"), Err(Error::Format));
      assert_eq!(parse(&[0xFF, 0xFE, 0x3C, 0x00]), Err(Error::Format));
      assert_eq!(
         parse(b"bplist15rest"),
         Err(Error::Unsupported("this binary plist version"))
      );
      assert_eq!(parse(b"bplist00"), Err(Error::Truncated));
      assert!(parse(b"<plist><dict><key>a</key></dict></plist>").is_err());
      assert!(parse(b"<plist><string>a</array></plist>").is_err());
      assert!(parse(b"<plist><string>&bogus;</string></plist>").is_err());
      assert!(parse(b"<plist><true/></plist><true/>").is_err());
   }

   /// A binary plist of `objects`, whose root is the first.
   fn binary(objects: &[&[u8]]) -> Vec<u8> {
      let mut out = BINARY_MAGIC.to_vec();
      let offsets = objects
         .iter()
         .map(|object| {
            out.extend_from_slice(object);
            u8::try_from(out.len() - object.len()).unwrap()
         })
         .collect::<Vec<_>>();
      let table = out.len() as u64;
      out.extend_from_slice(&offsets);
      out.extend_from_slice(&[0, 0, 0, 0, 0, 0, 1, 1]);
      for field in [objects.len() as u64, 0, table] {
         out.extend_from_slice(&field.to_be_bytes());
      }
      out
   }

   #[test]
   fn refuses_binary_plists_that_loop_or_balloon() {
      assert_eq!(
         parse(&binary(&[&[0xA1, 0x01], &[0x09]])).unwrap().0,
         Value::Array(vec![Value::Bool(true)])
      );
      assert_eq!(
         parse(&binary(&[&[0xA1, 0x00]])),
         Err(Error::Invalid("nested too deeply"))
      );
      // Each array holds the next one 14 times over, and the last a string.
      let arrays = (1..=8)
         .map(|next| [&[0xAE][..], &[next; 14]].concat())
         .collect::<Vec<_>>();
      let mut objects = arrays.iter().map(Vec::as_slice).collect::<Vec<_>>();
      objects.push(b"\x58balloons");
      assert_eq!(
         parse(&binary(&objects)),
         Err(Error::Invalid("the objects repeat into too much data"))
      );
      assert_eq!(
         parse(&binary(&[&[0xA1, 0x05]])),
         Err(Error::Invalid("an object number is out of range"))
      );
      assert_eq!(
         parse(&binary(&[&[0xD1, 0x01, 0x01], &[0x09]])),
         Err(Error::Unsupported("a dictionary key that is not a string"))
      );
   }

   /// No cut or flipped byte may panic, whatever it parses as.
   #[test]
   fn survives_damaged_input() {
      let apple = apple();
      for document in [&apple[..], SAMPLE.as_bytes()] {
         for end in 0..document.len() {
            let _ = parse(&document[..end]);
         }
         for at in 0..document.len() {
            for flip in [0x01, 0x10, 0x80, 0xFF] {
               let mut damaged = document.to_vec();
               damaged[at] ^= flip;
               let _ = parse(&damaged);
            }
         }
      }
   }

   /// `PHOENIX_PLIST=<file> cargo test -p patcher -- --ignored plist` writes
   /// the file back as `<file>.out` in the format it has, to compare the two
   /// through `plutil -convert xml1`.
   #[test]
   #[ignore = "needs a property list"]
   fn rewrites_a_plist_file() {
      let path = std::env::var("PHOENIX_PLIST").unwrap();
      let (value, format) = parse(&std::fs::read(&path).unwrap()).unwrap();
      let written = write(&value, format).unwrap();
      assert_eq!(parse(&written).unwrap(), (value, format));
      std::fs::write(format!("{path}.out"), written).unwrap();
   }
}
