//! The taskbar badge apply, which `active-account-badge` narrows to the
//! account on screen.
//!
//! `discord-desktop-platform`'s badge apply builds the badge state from every
//! account's unread count, then folds in "Enable Unread Message Badge" as
//! `cmp badge, 1; cmovne state, badge`, which leaves out only the dot. The
//! apply is the function that logs `app badge` for the trace target, or a
//! helper it calls.

use iced_x86::{
   Decoder,
   DecoderOptions,
   OpKind,
};

use crate::{
   Found,
   index::{
      Func,
      Index,
      Op,
      Step,
      op::Cond,
   },
};

fn applies(ix: &Index<'_>) -> Vec<usize> {
   // Linux keeps `app badge` unterminated and beside a longer message that
   // starts the same, and from 101321 it folds the setting in a helper the
   // apply calls, so every user of the literal and their callees are searched.
   let users = ix.literal(b"app badge");
   let mut starts = users.iter().map(|apply| apply.start).collect::<Vec<_>>();
   starts.extend(users.iter().flat_map(Func::calls));
   starts.sort_unstable();
   starts.dedup();
   starts
}

/// The `cmovne` in the badge apply that keeps every badge but the dot.
fn count_select(ix: &Index<'_>) -> Found<usize> {
   let found = applies(ix)
      .into_iter()
      .filter_map(|start| ix.func(start).ok())
      .flat_map(|func| {
         func
            .steps()
            .windows(3)
            .filter_map(|window| override_cmov(ix, window))
            .collect::<Vec<_>>()
      })
      .collect::<Vec<_>>();
   crate::one("the badge apply's count select", &found)
}

/// Where `window` holds `cmovne A, B; cmp B, 1; cmovne A, B`, the condition
/// byte of the second `cmovne`, which overrides the state the setting chose.
fn override_cmov(ix: &Index<'_>, window: &[Step]) -> Option<usize> {
   let [first, compare, second] = window else {
      return None;
   };
   // Between registers the `cmovne` is `0F 45` and a ModRM byte, after a REX
   // prefix for the high registers, so the condition byte is the second last.
   let Op::Select {
      cond: Cond::Ne,
      if_true: reg,
      increment: false,
      size: 4,
      ..
   } = first.op else {
      return None;
   };

   if first.op != second.op || compare.op != (Op::Cmp { reg, value: 1 })
      || !(3..=4).contains(&second.len)
   {
      return None;
   }

   let code = ix.image.read(compare.at, usize::from(compare.len))?;
   let cmp = Decoder::new(64, code, DecoderOptions::NONE).decode();
   let at = second.at + usize::from(second.len) - 2;
   (cmp.op1_kind() == OpKind::Immediate8to32 && ix.image.read(at, 1)? == [0x45]).then_some(at)
}

/// Win64's per-account collector call and the enclosing badge apply function.
///
/// Check that apply takes the App in RCX, passes it in the iterator via RSI,
/// and is called from a GPUI update that passes the same App to finish.
pub fn collect_accounts(ix: &Index<'_>) -> Found<(usize, usize)> {
   let apply = count_select(ix)?;
   let func = ix.function(apply).ok_or("missing taskbar badge apply")?;
   let callers = ix.call_sites(func.start);
   let [call] = callers.as_slice() else {
      return Err("expected one taskbar badge apply caller".into());
   };
   let app = [0x48, 0x8b, 0x4d, 0xf8]; // mov rcx,[rbp-8]
   if ix.image.read(call - 4, 4) != Some(&app)
      || ix.image.read(call + 6, 4) != Some(&app)
      || ix.image.read(func.start + 0x26, 3) != Some(&[0x48, 0x89, 0xce])
   {
      return Err("unknown taskbar badge apply arguments".into());
   }
   let calls = func.calls_at();
   let mut hits = Vec::new();
   for pair in calls.windows(2) {
      let [(site, collect), (next, sum)] = [pair[0], pair[1]];
      if site >= apply || next - site != 10
         || ix.image.read(site - 15, 15) != Some(&[
            0x48, 0x89, 0x02, 0x48, 0x89, 0x4a, 8, 0x48, 0x89, 0x72, 16,
            0x48, 0x8d, 0x4d, 0xf0,
         ])
         || ix.image.read(sum + 0x16, 4) != Some(&[0x48, 0xc1, 0xe1, 3])
      {
         continue;
      }
      let Ok(fill) = ix.func(collect)?.call(1) else { continue };
      let Some((call, one)) = fill.calls_at().first().copied() else {
         continue;
      };
      // The per-account lookup builds its key from the account at +0x30
      // and its Client at +0x20 (mov rsi,[rcx+30h]; add rcx,20h).
      let Ok(key) = ix.func(one)?.call(2) else { continue };
      if ix.image.read(key.start + 5, 8) != Some(&[0x48, 0x8b, 0x71, 0x30, 0x48, 0x83, 0xc1, 0x20]) {
         continue;
      }
      // mov [r14+r8*8],eax; mov [r14+r8*8+4],edx; inc r8; add rsi,0x38
      if ix.image.read(call + 10, 16) != Some(&[
         0x43, 0x89, 0x04, 0xc6, 0x43, 0x89, 0x54, 0xc6, 4, 0x49, 0xff, 0xc0, 0x48, 0x83, 0xc6, 0x38,
      ]) {
         continue;
      }
      if func.steps().iter().any(|s| s.at == site && super::rows::hookable(ix, s)) {
         hits.push((site, func.start));
      }
   }
   crate::one("taskbar account badges", &hits)
}
