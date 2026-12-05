//! The GIF picker and its search bar, where plugins add buttons.

use crate::{
   Found,
   index::{
      Func,
      Index,
   },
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

/// After the bar's last step, the render's first call to a widely shared
/// function is the `Div::child` wrapping it, and its next call to that same
/// function adds the row.
fn header_row(ix: &Index<'_>, render: &Func<'_>, bar: usize) -> Found<usize> {
   let calls = render.calls_at();
   let after = calls
      .iter()
      .rposition(|&(_, callee)| callee == bar)
      .ok_or("GIF search bar is not called from the render")?;
   let rest = &calls[after + 1..];
   let child = rest
      .iter()
      .map(|&(_, callee)| callee)
      .find(|&callee| ix.call_sites(callee).len() >= SHARED)
      .ok_or("no Div::child after the GIF search bar")?;
   rest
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
/// last of those in the render returns the finished bar.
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
   let (children, builders): (Vec<usize>, Vec<usize>) = found
      .into_iter()
      .partition(|&callee| ix.function(callee).is_some_and(|func| func.calls().len() <= 2));
   let builder = crate::one("GIF search bar", &builders)?;
   let in_render = |callee: usize| {
      ix.call_sites(callee)
         .iter()
         .copied()
         .filter(|&site| ix.function(site).is_some_and(|func| func.start == render.start))
         .max()
   };
   let built = in_render(builder).ok_or("GIF search bar is not called from the render")?;
   Ok(children
      .into_iter()
      .filter_map(|child| Some((in_render(child)?, child)))
      .filter(|&(site, _)| site > built)
      .max()
      .map_or((builder, false), |(_, child)| (child, true)))
}

pub fn gif_picker(ix: &Index<'_>) -> Found<GifPicker> {
   let render = ix.literal(b"gif-search").one("GIF picker render")?;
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
