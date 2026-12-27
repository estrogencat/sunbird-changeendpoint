//! The script Phoenix adds to every embed's web view, which plugins extend.
//!
//! Phoenix plays `YouTube`, `TikTok` and other embeds in a `WebView2` on
//! Windows and in CEF on Linux, and hands its builder a script that runs before each page's own, in every
//! frame (`chat` embeds' `play()` diagnostics, which only acts on
//! `tiktok.com`, `youtube.com` and `youtube-nocookie.com`). The builder's
//! `with_initialization_script(&'static str)` pushes the borrowed text onto
//! its list, so a hook there can hand it a longer `'static` script instead.

use crate::{
   Found,
   index::{
      Index,
      Op,
   },
   one,
};

/// How the script starts, the only text in the image that does.
const START: &[u8] = b"(function () {\n  if (!/(^|\\.)tiktok\\.com$/.test(location.hostname) &&";
/// How it ends.
const END: &[u8] = b"})();";
/// The script is about a kilobyte long.
const MAX_LEN: usize = 0x1000;
/// How many steps after its address the call adding it comes.
const CALL_WITHIN: usize = 6;

/// The embed web view's script, and the builder method it goes through.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EmbedScript {
   /// The call adding the script, the only call that passes it.
   pub site:   usize,
   /// The script's text.
   pub script: usize,
   pub len:    usize,
}

/// Locates [`EmbedScript`]: the one load of the script's text, whose
/// function puts its length in the fourth argument and calls the builder
/// method within a few steps.
pub fn embed_script(ix: &Index<'_>) -> Found<EmbedScript> {
   let texts = ix.text(START);
   let script = one("embed script", &texts)?;
   let tail = ix
      .image
      .read(script, MAX_LEN)
      .ok_or("embed script runs off its section")?;
   let len = tail
      .windows(END.len())
      .position(|window| window == END)
      .ok_or("embed script has no end")?
      + END.len();
   let pointer = ix.isa.arg(2).ok_or("no third argument register")?;
   let length = ix.isa.arg(3).ok_or("no fourth argument register")?;
   let loads = ix
      .loads_of(script..script + 1)
      .into_iter()
      .map(|(site, _)| site)
      .collect::<Vec<_>>();
   let site = one("embed script load", &loads)?;
   let func = ix
      .function(site)
      .ok_or("embed script load has no function bounds")?;
   let steps = func.steps();
   let at = steps
      .iter()
      .position(|step| step.at == site)
      .ok_or("embed script load not decoded")?;
   if !matches!(steps[at].op, Op::Addr { reg, .. } if reg == pointer) {
      return Err("embed script is not loaded into the third argument".into());
   }
   let after = &steps[at + 1..steps.len().min(at + 1 + CALL_WITHIN)];
   let call = after
      .iter()
      .position(|step| matches!(step.op, Op::Call(_)))
      .ok_or("embed script load reaches no call")?;
   let sized = after[..call].iter().any(|step| {
      step.op
         == Op::Imm {
            reg:   length,
            value: len as u64,
         }
   });
   if !sized {
      return Err(format!(
         "embed script's {len}-byte length is not the fourth argument"
      ));
   }
   Ok(EmbedScript {
      site: after[call].at,
      script,
      len,
   })
}
