//! The forward dialog's channel switch, which `phoenix.ui.stayAfterForward`
//! turns off.

use crate::{
   Found,
   index::{
      Func,
      Index,
      Isa,
      Op,
      Reg,
   },
   locate::CodePatch,
};

const TOAST: &[u8] = b"Message forwarded!";
/// The longest arm64 outlined stub between the dialog and the switch, which
/// moves three arguments and branches.
const STUB: usize = 6;
/// The switch is 54 bytes on Linux, 59 on Windows and 72 on macOS.
const MOST: usize = 0x80;

/// The function the forward dialog calls after sending to open the one
/// destination's channel, patched to return at its entry.
///
/// It reads the dialog's destinations as a `Vec`, and when there is exactly
/// one and it is a channel, passes its id to the workspace at a field of the
/// dialog. Returning at once leaves the current channel open, the way a
/// forward to several destinations does.
///
/// The dialog is the function loading the "Message forwarded!" toast, or on
/// macOS calling the outlined helper that loads it. It calls the switch three
/// times, through an outlined stub on macOS.
pub fn stay_after_forward(ix: &Index<'_>) -> Found<CodePatch> {
   let dialog = ix.isa.arg(0).ok_or("no first argument register")?;
   let loaders = ix.literal(TOAST);
   let mut dialogs = loaders.iter().copied().collect::<Vec<_>>();
   dialogs.extend(loaders.callers().iter().copied());
   let mut switches = dialogs
      .iter()
      .flat_map(Func::calls)
      .map(|target| {
         ix.outlined(target, STUB)
            .and_then(|stub| {
               match stub.last()?.op {
                  Op::Jump(to) => Some(to),
                  _ => None,
               }
            })
            .unwrap_or(target)
      })
      .filter(|&target| opens_channel(ix, target, dialog))
      .collect::<Vec<_>>();
   switches.sort_unstable();
   switches.dedup();
   let switch = crate::one("forward channel switch", &switches)?;
   match ix.isa {
      #[cfg(desktop_locators)]
      Isa::X86_64 { .. } => CodePatch::at(ix, switch, &[0xC3]),
      Isa::Aarch64 => CodePatch::at(ix, switch, &0xD65F_03C0_u32.to_le_bytes()),
      Isa::Thumb2 => Err("Desktop Phoenix has no Thumb-2 build".into()),
   }
}

/// Whether `start` tests `len == 1` on a `Vec` field of `dialog`, reads that
/// `Vec`'s pointer just below, and offsets `dialog` to another field.
fn opens_channel(ix: &Index<'_>, start: usize, dialog: Reg) -> bool {
   let Some(func) = ix.function(start) else {
      return false;
   };
   if func.start != start || func.end - start > MOST {
      return false;
   }
   let steps = func.steps();
   let len = steps.windows(2).find_map(|pair| {
      match (pair[0].op, pair[1].op) {
         (
            Op::CmpMem {
               base,
               offset,
               size: 8,
               value: 1,
            },
            _,
         ) if base == dialog => Some(offset),
         (
            Op::Load {
               reg,
               base,
               offset,
               size: 8,
            },
            Op::Cmp {
               reg: tested,
               value: 1,
            },
         ) if base == dialog && reg == tested => Some(offset),
         _ => None,
      }
   });
   let Some(len) = len else {
      return false;
   };
   let reads_ptr = steps.iter().any(|step| {
      matches!(step.op, Op::Load { base, offset, size: 8, .. } if base == dialog && offset == len - 8)
   });
   let offsets_dialog = steps.iter().any(|step| {
      matches!(step.op, Op::Offset { reg, base, offset } if reg == dialog && base == dialog && offset > 0)
   });
   reads_ptr && offsets_dialog
}
