//! Struct layouts from the SPIR-V of GPUI's shaders.
//!
//! Linux builds from 2.0.102204 precompile the shaders instead of carrying
//! their WGSL source. The modules name their entry points but no struct or
//! field, so a struct is told by the entry point whose storage buffer holds
//! it, and its fields by their offsets and types.

use std::collections::HashMap;

use phoenix_hook::image::Image;

const MAGIC: u32 = 0x0723_0203;
/// Words before the first instruction: magic, version, generator, bound and
/// schema.
const HEADER: usize = 5;

const FUNCTION: u32 = 54;
const FUNCTION_END: u32 = 56;

/// `Quad` and `Shadow`: the entry point that reads each, its size and its
/// fields as `(offset, type)`. Of a `Quad`'s last two fields only the first,
/// `corner_radii`, has a type that a `Shadow` has too.
type Struct = (&'static [u8], u32, &'static [(u32, &'static str)]);
const STRUCTS: [Struct; 2] = [
   (b"vs_quad", 160, &[
      (0, "u32"),
      (4, "u32"),
      (8, "Bounds"),
      (24, "Bounds"),
      (40, "Background"),
      (112, "Hsla"),
      (128, "Corners"),
      (144, "Edges"),
   ]),
   (b"vs_shadow", 112, &[
      (0, "u32"),
      (4, "f32"),
      (8, "Bounds"),
      (24, "Corners"),
      (40, "Bounds"),
      (56, "Hsla"),
      (72, "Bounds"),
      (88, "Corners"),
      (104, "u32"),
      (108, "u32"),
   ]),
];

/// Whether a module of the image lays out both [`STRUCTS`].
pub fn confirms(image: &Image<'_>) -> bool {
   image
      .find_data(&MAGIC.to_le_bytes())
      .into_iter()
      .any(|at| Module::read(image, at).confirms())
}

/// What a module declares, by id.
#[derive(Default)]
struct Module {
   /// The function of each entry point.
   entries:   HashMap<Vec<u8>, u32>,
   variables: HashMap<u32, u32>,
   pointers:  HashMap<u32, u32>,
   structs:   HashMap<u32, Vec<u32>>,
   /// The element of each array sized at run time.
   arrays:    HashMap<u32, u32>,
   strides:   HashMap<u32, u32>,
   /// By struct and field.
   offsets:   HashMap<(u32, u32), u32>,
   /// What each function takes the address of a part of.
   addressed: HashMap<u32, Vec<u32>>,
}

impl Module {
   /// The module at `at`, which ends where no function follows one.
   fn read(image: &Image<'_>, at: usize) -> Self {
      let mut module = Self::default();
      let (mut at, mut last, mut function) = (at + 4 * HEADER, 0, 0);
      while let Some(first) = image.read_u32(at) {
         let (opcode, count) = (first & 0xFFFF, (first >> 16) as usize);
         let operands = (1..count)
            .map(|n| image.read_u32(at + 4 * n))
            .collect::<Option<Vec<_>>>();
         let Some(operands) =
            operands.filter(|_| count > 0 && (last != FUNCTION_END || opcode == FUNCTION))
         else {
            break;
         };
         match (opcode, operands.as_slice()) {
            // `OpEntryPoint`
            (15, [_, id, name @ ..]) => {
               let name = name.iter().flat_map(|word| word.to_le_bytes());
               module
                  .entries
                  .insert(name.take_while(|&byte| byte != 0).collect(), *id);
            },
            // `OpTypeRuntimeArray`
            (29, &[id, element]) => _ = module.arrays.insert(id, element),
            // `OpTypeStruct`
            (30, [id, fields @ ..]) => _ = module.structs.insert(*id, fields.to_vec()),
            // `OpTypePointer`
            (32, &[id, _, to]) => _ = module.pointers.insert(id, to),
            (FUNCTION, &[_, id, ..]) => function = id,
            // `OpVariable`
            (59, &[pointer, id, ..]) => _ = module.variables.insert(id, pointer),
            // `OpAccessChain`
            (65, &[_, _, base, ..]) => module.addressed.entry(function).or_default().push(base),
            // `OpDecorate ArrayStride`
            (71, &[id, 6, stride]) => _ = module.strides.insert(id, stride),
            // `OpMemberDecorate Offset`
            (72, &[id, field, 35, offset]) => _ = module.offsets.insert((id, field), offset),
            _ => {},
         }
         last = opcode;
         at += 4 * count;
      }
      module
   }

   fn confirms(&self) -> bool {
      let mut types = Vec::new();
      let laid_out = STRUCTS.iter().all(|&(entry, size, fields)| {
         let Some((id, stride)) = self.element(entry) else {
            return false;
         };
         let found = &self.structs[&id];
         types.extend(
            fields
               .iter()
               .map(|&(_, name)| name)
               .zip(found.iter().copied()),
         );
         stride == size
            && found.len() == fields.len()
            && (0..)
               .zip(fields)
               .all(|(field, (offset, _))| self.offsets.get(&(id, field)) == Some(offset))
      });
      // Each name stands for one type, and no two for the same.
      laid_out
         && types.iter().all(|&(name, id)| {
            types
               .iter()
               .all(|&(other, other_id)| (name == other) == (id == other_id))
         })
   }

   /// The struct in the one storage buffer `entry` reads, and its stride.
   fn element(&self, entry: &[u8]) -> Option<(u32, u32)> {
      let buffers = self
         .addressed
         .get(self.entries.get(entry)?)?
         .iter()
         .filter_map(|variable| {
            let block = self.pointers.get(self.variables.get(variable)?)?;
            let &[array] = self.structs.get(block)?.as_slice() else {
               return None;
            };
            let element = *self.arrays.get(&array)?;
            self.structs.get(&element)?;
            Some((element, *self.strides.get(&array)?))
         });
      crate::only(buffers.collect(), "storage buffer").ok()
   }
}

#[cfg(test)]
mod tests {
   use std::borrow::Cow;

   use phoenix_hook::image::Segment;

   use super::{
      FUNCTION,
      FUNCTION_END,
      HEADER,
      MAGIC,
      STRUCTS,
      confirms,
   };
   use crate::index::test_image::macho;

   type Declared = (&'static [u8], u32, Vec<(u32, &'static str)>);

   /// Whether a module confirms whose entry points each read a storage buffer
   /// of one of `structs`.
   fn confirmed(structs: &[Declared]) -> bool {
      const TYPES: [&str; 7] =
         ["u32", "f32", "Bounds", "Background", "Hsla", "Corners", "Edges"];
      let mut words = vec![0; HEADER];
      words[0] = MAGIC;
      let mut op = |opcode: u32, operands: Vec<u32>| {
         words.push(u32::try_from(operands.len() + 1).unwrap() << 16 | opcode);
         words.extend(operands);
      };
      let ids = || (10..).step_by(10);
      for (id, (entry, size, fields)) in ids().zip(structs) {
         let [array, block, pointer, variable, function] = [1, 2, 3, 4, 5].map(|at| id + at);
         let mut name = entry.to_vec();
         name.resize((name.len() + 1).next_multiple_of(4), 0);
         let name = name
            .chunks(4)
            .map(|word| u32::from_le_bytes(word.try_into().unwrap()));
         op(15, [0, function].into_iter().chain(name).collect());
         op(71, vec![array, 6, *size]);
         for (field, &(offset, _)) in (0..).zip(fields) {
            op(72, vec![id, field, 35, offset]);
         }
         let types = fields
            .iter()
            .filter_map(|(_, name)| Some((1..).zip(TYPES).find(|(_, known)| known == name)?.0));
         op(30, std::iter::once(id).chain(types).collect());
         op(29, vec![array, id]);
         op(30, vec![block, array]);
         op(32, vec![pointer, 12, block]);
         op(59, vec![pointer, variable, 12]);
      }
      for (id, _) in ids().zip(structs) {
         op(FUNCTION, vec![0, id + 5, 0, 0]);
         op(65, vec![0, id + 6, id + 4, 0]);
         op(FUNCTION_END, Vec::new());
      }
      let mut image = macho(vec![0xC3], &[1]);
      image.segments.push(Segment {
         addr:       0x4000,
         bytes:      Cow::Owned(words.into_iter().flat_map(u32::to_le_bytes).collect()),
         executable: false,
         writable:   false,
      });
      confirms(&image)
   }

   #[test]
   fn a_module_confirms_only_with_every_offset_and_type_in_place() {
      let structs = STRUCTS.map(|(entry, size, fields)| (entry, size, fields.to_vec()));
      assert!(confirmed(&structs));
      assert!(!confirmed(&structs[..1]));
      let mut moved = structs.clone();
      moved[0].2[6].0 += 4;
      assert!(!confirmed(&moved));
      // The corners and the border widths, alike but for their type.
      let mut swapped = structs;
      swapped[0].2[6].1 = "Edges";
      swapped[0].2[7].1 = "Corners";
      assert!(!confirmed(&swapped));
   }
}
