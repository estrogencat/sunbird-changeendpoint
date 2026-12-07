//! The GIF picker and its search bar, where plugins add buttons.

use std::collections::BTreeSet;

use iced_x86::Mnemonic;

use crate::{
   Found,
   index::{
      Func,
      Index,
      LITERAL_REACH,
      Native,
      Op,
      Reg,
      flow::{
         self,
         Val,
      },
   },
   locate::regs_of,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GifPicker {
   /// `fn(out: &mut AnyElement, picker, window, cx) -> out`, the whole picker.
   pub render:     usize,
   /// `fn(out: &mut Div, div, ..) -> out`, returning the finished row around
   /// the search input.
   pub search_bar: usize,
   /// The render's `Div::child(out, header, row)` adding the row that holds
   /// the search input (and the back arrow in a category or search), where
   /// buttons go after the input. Found on builds that add the bar's children
   /// in the render.
   pub header_row: Option<usize>,
}

/// Calls the render makes to `Div::child`-like functions shared by at least
/// this many sites, where the bar's own steps have two.
const SHARED: usize = 1000;

/// The render's `Div::child` adding the row around the search input. Windows
/// 2.0.3 builds each picker mode's header in its own match arm ahead of the
/// bar, and the GIF tab's is the first `Div::child` handed the input or what
/// a call or a copy made from it (the bar's reused out slot leads to a row
/// that never draws). On older builds the input reaches no `Div::child`
/// before the bar, and the second one after the bar adds the row.
fn header_row(ix: &Index<'_>, render: &Func<'_>, bar: usize) -> Found<usize> {
   const RSI: Reg = 6;
   const RDI: Reg = 7;
   let calls = render.calls_at();
   let after = calls
      .iter()
      .rposition(|&(_, callee)| callee == bar)
      .ok_or("GIF search bar is not called from the render")?;
   let bar_site = calls[after].0;
   let steps = render.steps();
   let regs = regs_of(ix, &steps);
   let (Some(slot), Some(arg)) = (ix.isa.slot(), ix.isa.slot_arg(1)) else {
      return Err("no child argument register".to_owned());
   };
   let stack = |at: usize, reg: Reg| {
      match regs[at][usize::from(reg)] {
         Val::Stack(offset) => Some(offset),
         _ => None,
      }
   };
   let passes_child = |site: usize| {
      steps
         .iter()
         .position(|step| step.at == site)
         .is_some_and(|at| stack(at, arg).is_some())
   };
   let child = calls[after + 1..]
      .iter()
      .filter(|&&(site, _)| passes_child(site))
      .map(|&(_, callee)| callee)
      .find(|&callee| ix.call_sites(callee).len() >= SHARED)
      .ok_or("no Div::child after the GIF search bar")?;
   let input_row = || {
      let load = ix
         .text(b"gif-search")
         .into_iter()
         .flat_map(|hit| {
            let loads = ix.loads_of(hit.saturating_sub(LITERAL_REACH)..hit + 1);
            let closest = loads.iter().map(|&(_, target)| target).max();
            loads
               .into_iter()
               .filter(move |&(_, target)| Some(target) == closest)
         })
         .map(|(site, _)| site)
         .filter(|&site| {
            ix.function(site)
               .is_some_and(|func| func.start == render.start)
         })
         .min()?;
      let input = steps
         .iter()
         .position(|step| step.at > load && flow::calls(step))?;
      let mut made = BTreeSet::from([stack(input, slot)?]);
      for (at, step) in steps.iter().enumerate().skip(input + 1) {
         let copy = match step.op {
            _ if matches!(step.native, Native::X86(Mnemonic::Movsb)) => Some((RDI, RSI)),
            Op::Call(target) if ix.is_block_copy(target) => ix.isa.arg(0).zip(ix.isa.arg(1)),
            _ => None,
         };
         if let Some((to, from)) = copy {
            if let Some(dest) = stack(at, to) {
               if stack(at, from).is_some_and(|src| made.contains(&src)) {
                  made.insert(dest);
               } else {
                  made.remove(&dest);
               }
            }
            continue;
         }
         if !flow::calls(step) {
            continue;
         }
         if step.op == Op::Call(child) && stack(at, arg).is_some_and(|src| made.contains(&src)) {
            return Some(step.at);
         }
         let Some(out) = stack(at, slot) else {
            continue;
         };
         let handed = (0..3)
            .filter_map(|index| ix.isa.slot_arg(index))
            .any(|reg| stack(at, reg).is_some_and(|src| src != out && made.contains(&src)));
         if handed {
            made.insert(out);
         } else {
            made.remove(&out);
         }
      }
      None
   };
   if let Some(site) = input_row()
      && site < bar_site
   {
      return Ok(site);
   }
   calls[after + 1..]
      .iter()
      .filter(|&&(_, callee)| callee == child)
      .nth(1)
      .map(|&(site, _)| site)
      .ok_or_else(|| "no GIF header row after the search bar".to_owned())
}

/// The picker's render loads the search input's id, `gif-search`, and builds
/// the bar from functions favorites mode's header calls too: callees of the
/// render with exactly one other caller, itself called from a callee of the
/// render. Older builds return the finished bar from one builder. 2498 only
/// styles the bar there and adds the input and icon after it through two
/// `Div::child` copies (two calls each, where the builder makes more), so the
/// last of those in the render returns the finished bar. Only calls before
/// the first exit count, since arm64 copies tail-jump to `memcpy` and macOS
/// puts unwind cleanup after that jump.
fn search_bar(ix: &Index<'_>, render: &Func<'_>) -> Found<(usize, bool)> {
   let calls = render.calls();
   let found = calls
      .iter()
      .copied()
      .filter(|&callee| {
         let sites = ix.call_sites(callee);
         if sites.len() != 2 {
            return false;
         }
         let others = sites
            .iter()
            .filter_map(|&site| ix.function(site))
            .filter(|func| func.start != render.start)
            .collect::<Vec<_>>();
         let [other] = others.as_slice() else {
            return false;
         };
         other.callers().iter().any(|caller| {
            caller
               .callers()
               .iter()
               .any(|grand| grand.start == render.start)
               || calls.contains(&caller.start)
         })
      })
      .collect::<std::collections::BTreeSet<_>>();
   let (children, builders): (Vec<usize>, Vec<usize>) = found.into_iter().partition(|&callee| {
      ix.function(callee).is_some_and(|func| {
         let steps = func.flat_steps();
         let exit = steps
            .iter()
            .position(|step| {
               match step.op {
                  Op::Ret => true,
                  Op::Jump(to) => !(func.start..func.end).contains(&to),
                  _ => false,
               }
            })
            .unwrap_or(steps.len());
         steps[..exit]
            .iter()
            .filter(|step| matches!(step.op, Op::Call(_)))
            .count()
            <= 2
      })
   });
   let in_render = |callee: usize| {
      ix.call_sites(callee)
         .iter()
         .copied()
         .filter(|&site| ix.function(site).is_some_and(|func| func.start == render.start))
         .max()
   };
   // Later builds also share the empty results view with favorites mode, and
   // build it after the bar's steps.
   let first_child = children.iter().filter_map(|&child| in_render(child)).min();
   let before = builders
      .iter()
      .copied()
      .filter(|&builder| first_child.is_none_or(|child| in_render(builder) < Some(child)))
      .collect::<Vec<usize>>();
   let builder = crate::one(
      "GIF search bar",
      if before.is_empty() {
         &builders
      } else {
         &before
      },
   )?;
   let built = in_render(builder).ok_or("GIF search bar is not called from the render")?;
   Ok(children
      .into_iter()
      .filter_map(|child| Some((in_render(child)?, child)))
      .filter(|&(site, _)| site > built)
      .max()
      .map_or((builder, false), |(_, child)| (child, true)))
}

pub fn gif_picker(ix: &Index<'_>) -> Found<GifPicker> {
   // Later builds load `gif-search` in a second function and prefix the
   // literals of the back, play, hover and preview ids with it.
   let render = ix
      .literal(b"gif-search")
      .filter(|func| search_bar(ix, func).is_ok())
      .one("GIF picker render")
      .or_else(|_| ix.literal(b"gif-search").one("GIF picker render"))?;
   let (search_bar, steps) = search_bar(ix, &render)?;
   let header_row = if steps {
      Some(header_row(ix, &render, search_bar)?)
   } else {
      None
   };
   Ok(GifPicker {
      render: render.start,
      search_bar,
      header_row,
   })
}
