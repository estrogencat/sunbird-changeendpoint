//! The server rail and Phoenix's own "Mark As Read" for servers, which
//! `phoenix.ui.addReadAllButton` builds on.
//!
//! The rail's render keeps every entry of the rail in a list of `(kind, index)`
//! pairs, and kind 9 indexes a list of servers and folders: a lone server holds
//! `-1` and a pointer to the server, a folder its id and a slice of pointers to
//! its servers.
//! The render walks them to subscribe to the servers on screen.
//!
//! Marking a folder read clones the folder's ids from a closure that holds only
//! that `Vec<u64>`, then hands them to `mark_guilds_read`.

use crate::{
   Found,
   index::{
      Func,
      Index,
      Isa,
      Op,
      Reg,
      Step,
   },
};

/// The rail's entry kind for a server or folder.
const SERVER_ENTRY: u64 = 9;
/// The rail entries a server or folder entry may sit after the loop opens.
const LOOP_REACH: usize = 16;

/// The rail's render and where it keeps its servers.
#[derive(Clone, Copy, Debug)]
pub struct Rail {
   /// `fn(out: &mut Div, rail: &mut Rail, window, cx) -> out`.
   pub render:      usize,
   /// `rail + entries` holds the entries' pointer and `+ 8` their count, each
   /// entry a 16-byte `(kind: u32, index: u64)`.
   pub entries:     usize,
   /// `rail + items` holds the servers' and folders' pointer and `+ 8` their
   /// count.
   pub items:       usize,
   pub item_size:   usize,
   /// Where a lone server keeps its id.
   pub server_id:   usize,
   /// `Fn::call` of the folder "Mark As Read" closure, `fn(&Vec<u64>, event,
   /// window, cx)`.
   pub mark_folder: usize,
}

pub fn rail(ix: &Index<'_>) -> Found<Rail> {
   if !matches!(ix.isa, Isa::X86_64 { .. }) {
      return Err("the server rail is only decoded on x86-64".to_owned());
   }
   let render = ix
      .literal(b"rail-scrollbar")
      .and(&ix.literal(b"rail-jump-section"))
      .one("server rail render")?;
   let steps = render.steps();
   let this = self_reg(ix, &steps)?;
   let open = steps
      .iter()
      .position(|step| {
         matches!(step.op, Op::CmpMem { offset: 0, size: 4, value: SERVER_ENTRY, .. })
      })
      .ok_or("the rail's server entry check is gone")?;
   let fields = |range: &[Step], opcode: u8| {
      range
         .iter()
         .filter_map(|step| field_of(ix, step, this, opcode))
         .collect::<Vec<_>>()
   };
   let entries = *fields(&steps[open.saturating_sub(LOOP_REACH)..open], 0x8B)
      .last()
      .ok_or("the rail's entry list load is gone")?;
   let after = &steps[open..(open + LOOP_REACH).min(steps.len())];
   let count = *fields(after, 0x3B)
      .first()
      .ok_or("the rail's server count check is gone")?;
   let items = *fields(after, 0x03)
      .first()
      .ok_or("the rail's server list load is gone")?;
   let item_size = after
      .iter()
      .find_map(|step| imul_imm8(ix, step))
      .ok_or("the rail's server stride is gone")?;
   if count.1 != items.1 + 8 || !fields(&steps, 0x8B).iter().any(|&(_, at)| at == entries.1 + 8) {
      return Err(format!(
         "the rail's lists don't sit like Vecs: entries +{:#x}, items +{:#x} counted at +{:#x}",
         entries.1, items.1, count.1
      ));
   }
   let item = items.0;
   let server_id = steps
      .windows(2)
      .find_map(|pair| {
         let Op::Load {
            reg,
            base,
            offset: 8,
            size: 8,
         } = pair[0].op
         else {
            return None;
         };
         match pair[1].op {
            Op::Load {
               base: inner,
               offset,
               size: 8,
               ..
            } if base == item && inner == reg && offset > 0x10 => usize::try_from(offset).ok(),
            _ => None,
         }
      })
      .ok_or("a lone server's id load is gone")?;
   Ok(Rail {
      render: render.start,
      entries: entries.1,
      items: items.1,
      item_size,
      server_id,
      mark_folder: mark_folder(ix)?,
   })
}

/// The register the render keeps its `&mut Rail` in, moved there from its
/// second argument.
fn self_reg(ix: &Index<'_>, steps: &[Step]) -> Found<Reg> {
   let arg = ix.isa.arg(1).ok_or("no second argument register")?;
   steps
      .iter()
      .take(48)
      .find_map(|step| {
         match step.op {
            Op::Move { dst, src } if src == arg => Some(dst),
            _ => None,
         }
      })
      .ok_or_else(|| "the rail render never keeps its rail".to_owned())
}

/// `op reg, [base + disp32]` with the 64-bit `opcode`, as `(reg, disp)`.
fn field_of(ix: &Index<'_>, step: &Step, base: Reg, opcode: u8) -> Option<(Reg, usize)> {
   let code = ix.image.read(step.at, usize::from(step.len))?;
   let [rex, op, modrm, sib, d0, d1, d2, d3] = *code.get(..8)? else {
      return None;
   };
   let base_ext = u8::from(base >= 8);
   if rex & 0xF8 != 0x48 || rex & 1 != base_ext || op != opcode || modrm & 0xC7 != 0x84 {
      return None;
   }
   if (base & 7) != 4 || sib != 0x24 {
      return None;
   }
   let reg = ((rex >> 2) & 1) << 3 | (modrm >> 3) & 7;
   let disp = u32::from_le_bytes([d0, d1, d2, d3]);
   Some((reg, usize::try_from(disp).ok()?))
}

/// The immediate of `imul reg, reg, imm8`.
fn imul_imm8(ix: &Index<'_>, step: &Step) -> Option<usize> {
   let code = ix.image.read(step.at, usize::from(step.len))?;
   match *code {
      [rex, 0x6B, modrm, imm] if rex & 0xF8 == 0x48 && modrm >= 0xC0 && imm < 0x80 => {
         Some(usize::from(imm))
      },
      _ => None,
   }
}

/// The folder closure is the caller of `mark_guilds_read` that clones its ids
/// and makes one other call. `mark_guilds_read` is the second caller up from
/// the function naming its task.
fn mark_folder(ix: &Index<'_>) -> Found<usize> {
   let task = ix
      .literal(b"nav::menus::mark_guilds_read")
      .one("mark_guilds_read task")?;
   let mark = task
      .callers()
      .one("mark_guilds_read spawn")?
      .callers()
      .one("mark_guilds_read")?;
   mark
      .callers()
      .filter(|func| is_folder_closure(func, mark.start))
      .one("folder Mark As Read")
      .map(|func| func.start)
}

fn is_folder_closure(func: &Func<'_>, mark: usize) -> bool {
   func.size() < 0x100 && matches!(func.calls()[..], [_, _, last] if last == mark)
}
