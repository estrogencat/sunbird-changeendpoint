//! The jump prompt checks blocked and ignored authors before the spam check.
//! Both negative branches must lead forward without jumping over that check.

use phoenix_hook::pattern::Pattern;

use crate::{
   Found,
   index::{
      Index,
      Op,
      Step,
      Value,
   },
   locate::CodePatch,
};

/// The spam test, with either length of the first `je`.
const SPAM: [Pattern; 2] = [
   Pattern::new("81 ?? 00 00 10 00 0F 84 ?? ?? ?? ?? 80 ?? ?? ?? 00 00 18"),
   Pattern::new("81 ?? 00 00 10 00 74 ?? 80 ?? ?? ?? 00 00 18"),
];
/// Maximum distance from the first branch target to the second check.
const ASKS: usize = 8;

/// Only the two author checks, leaving the subsequent spam check intact.
pub fn prompts(ix: &Index<'_>) -> Found<Vec<CodePatch>> {
   let spam = SPAM
      .into_iter()
      .flat_map(|pattern| ix.image.scan(pattern))
      .collect();
   let spam = crate::only(spam, "jump prompt spam test")?;
   let func = ix
      .function(spam)
      .ok_or_else(|| format!("{spam:#x} is in no function"))?;
   let steps = func.steps();
   let blocked = steps
      .windows(3)
      .position(asks)
      .map(|at| at + 2)
      .ok_or("jump prompt: missing block check")?;
   let next = destination(&steps[blocked])
      .and_then(|to| steps.iter().position(|step| step.at == to))
      .ok_or("jump prompt: missing ignore check")?;
   let ignored = steps[next..]
      .windows(3)
      .take(ASKS)
      .position(asks)
      .map(|at| next + at + 2)
      .ok_or("jump prompt: missing ignore branch")?;
   if next <= blocked
      || destination(&steps[ignored]).is_none_or(|to| to <= steps[ignored].at || to > spam)
   {
      return Err("jump prompt: unexpected path to the spam check".to_owned());
   }
   [blocked, ignored]
      .into_iter()
      .map(|at| always(ix, steps[at].at))
      .collect()
}

/// Whether these three steps are a call, a test of its answer and a branch.
const fn asks(steps: &[Step]) -> bool {
   matches!(steps, [call, test, branch]
      if matches!(call.op, Op::Call(_))
         && matches!(test.op, Op::Test { lhs: 0, rhs: Value::Reg(0), size: 1 })
         && matches!(branch.op, Op::Branch(_)))
}

const fn destination(step: &Step) -> Option<usize> {
   match step.op {
      Op::Branch(target) => Some(target),
      _ => None,
   }
}

/// The patch making the `je` at `site` always jump. Its two bytes must share an
/// aligned word, since Discord may run it as it's written.
fn always(ix: &Index<'_>, site: usize) -> Found<CodePatch> {
   match ix.image.read(site, 2) {
      // `je rel32` becomes `nop` and `jmp rel32`.
      Some([0x0F, 0x84]) if site % 8 != 7 => CodePatch::at(ix, site, &[0x90, 0xE9]),
      _ => {
         Err(format!(
            "jump prompt: the branch at {site:#x} is no patchable je"
         ))
      },
   }
}
