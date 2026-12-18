//! The server icon Discord builds from a server's id: its picture, or its
//! acronym in a rounded square when it has none.

use crate::{
   Found,
   index::{
      Index,
      Reg,
      flow,
   },
   locate::{
      copies,
      regs_of,
      rep_movsb,
   },
   only,
};

/// `type_name::<GuildIcon>()`, which the icon's `into_any_element` names its
/// element with.
pub const TYPE_NAME: &[u8] = b"discord_desktop_base::features_ui::guild_icon::GuildIcon";
/// The file of the function turning a server's name into its acronym.
const ACRONYM_SOURCE: &str = "view-rules/src/guild_acronym.rs";

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct GuildIcon {
   /// `fn(out: &mut GuildIcon, guild_id: u64, size: u8, client: &T, _) ->
   /// out`, where `T` is what [`super::folder_toggle::FolderToggle::client`]
   /// returns and `size` indexes 16, 20, 24, 30, 40, 50, 64 and 100 points. It
   /// reads the server's name and icon from `client`'s server store, and an
   /// unknown id gives an empty icon.
   pub build:    usize,
   /// `fn(out: &mut AnyElement, icon: &mut GuildIcon, caller: &Location) ->
   /// out`, moving `icon`.
   pub into_any: usize,
   /// The bytes of a `GuildIcon`, which [`Self::into_any`] copies.
   pub size:     usize,
}

/// [`GuildIcon`]: `into_any` is the one loader of [`TYPE_NAME`] with more than
/// one caller, and `build` the call right before it that also turns a name
/// into an acronym.
pub fn guild_icon(ix: &Index<'_>) -> Found<GuildIcon> {
   const RSI: Reg = 6;
   let into_any = ix
      .literal(TYPE_NAME)
      .filter(|func| func.callers().len() > 1)
      .one("the GuildIcon into_any_element")?;
   // `guild_acronym(out, name, len)`, the most called function calling into
   // the file.
   let acronym = ix
      .source(ACRONYM_SOURCE)
      .callers()
      .iter()
      .max_by_key(|func| func.callers().len())
      .map(|func| func.start)
      .ok_or("nothing calls into guild_acronym.rs")?;
   let before = into_any
      .callers()
      .iter()
      .flat_map(|caller| {
         caller
            .calls_at()
            .windows(2)
            .filter(|pair| pair[1].1 == into_any.start)
            .map(|pair| pair[0].1)
            .collect::<Vec<_>>()
      })
      .filter(|&callee| {
         ix.func(callee)
            .is_ok_and(|func| func.calls().contains(&acronym))
      })
      .collect();
   let build = only(before, "the GuildIcon builder before into_any_element")?;
   if let Some(args) = crate::locate::stack_arity(ix, &ix.func(build)?) {
      return Err(format!(
         "the GuildIcon builder {build:#x} reads {args} arguments"
      ));
   }
   let (Some(icon), Some(src)) = (ix.isa.slot_arg(0), ix.isa.arg(1)) else {
      return Err("no registers for the icon".to_owned());
   };
   let steps = into_any.flat_steps();
   let mut from_icon = Vec::with_capacity(steps.len());
   flow::follow(ix.isa, &steps, icon, |step, holds| {
      from_icon.push(holds(if rep_movsb(ix, step) { RSI } else { src }));
   });
   let size = only(
      copies(ix, &steps, &regs_of(ix, &steps))
         .into_iter()
         .filter(|copy| from_icon.get(copy.step) == Some(&true))
         .map(|copy| copy.len)
         .collect(),
      &format!("the GuildIcon copy in {:#x}", into_any.start),
   )?;
   Ok(GuildIcon {
      build,
      into_any: into_any.start,
      size,
   })
}
