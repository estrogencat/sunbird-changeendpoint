//! The expiry of a Phoenix test build, which `phoenix.ui.ignoreBuildExpiry`
//! answers instead.
//!
//! A build expires two weeks after it was built. One function turns the build
//! time and the time now into the state the banner and the expired screen
//! read: nothing, expiring in some days, or expired.

use crate::{
   Found,
   index::{
      Index,
      Isa,
      Op,
      Step,
   },
};

/// How many instructions the expiry state spans up to its one week check.
const STATE_HEAD: usize = 64;
/// How long a build lasts, in milliseconds.
const LIFETIME_MS: isize = 14 * 24 * 60 * 60 * 1000;
/// How long before expiry the banner shows, in milliseconds.
const WARNING_MS: u64 = 7 * 24 * 60 * 60 * 1000;

/// The expiry state, `State fn(out: &mut State, build: &BuildTime, now_ms:
/// u64) -> out`, where `State` opens with a `u32` tag that is 0 while the
/// build is fine.
///
/// ```text
/// movzx eax, byte [rdx + 0x11]; cmp rax, 3; ja computed  ; debug overrides
/// ...
/// computed: mov eax, 1000; mul qword [rdx + 8]
/// add rax, 14 days; sub rax, r8
/// cmp rax, 7 days; jbe expiring
/// mov dword [rcx], 0
/// ```
pub fn build_expiry(ix: &Index<'_>) -> Found<usize> {
   if ix.isa != (Isa::X86_64 { win64: true }) {
      return Err("the build expiry is only decoded on Windows".to_owned());
   }
   let found = ix.heads(STATE_HEAD, expiry_state);
   let states = found.iter().map(|func| func.start).collect::<Vec<_>>();
   match states.as_slice() {
      &[state] => Ok(state),
      [] => Err("no build expiry state".to_owned()),
      _ => Err(format!("build expiry states {states:x?}")),
   }
}

fn expiry_state(head: &[Step]) -> bool {
   let lifetimes = head
      .iter()
      .filter(|step| matches!(step.op, Op::Offset { reg, base, offset } if reg == base && offset == LIFETIME_MS))
      .count();
   let warns = head
      .iter()
      .any(|step| matches!(step.op, Op::Cmp { value: WARNING_MS, .. }));
   let overrides = matches!(head.get(1).map(|step| step.op), Some(Op::Cmp { value: 3, .. }));
   lifetimes == 2 && warns && overrides
}
