//! Sunbird's own locators: server endpoints, voice, accounts, the settings
//! sidebar's spare page, upload limits, the network watcher and the channel
//! list's rows.
//!
//! They read the image directly with a shared call and `lea` index, as the
//! legacy desktop locators did.

use std::{
   collections::HashSet,
   sync::{
      Arc,
      Mutex,
      PoisonError,
   },
};
#[cfg(desktop_locators)] use std::collections::VecDeque;

use phoenix_hook::{image::Image, pattern::Pattern, x86::{Abi, call_target}};
#[cfg(desktop_locators)] use phoenix_hook::image::Format;

use crate::{Found, index::Index, one};
#[cfg(desktop_locators)] use crate::index::{Isa, Native, Op, Value, flow};

/// Win64 8 pushes and `sub rsp, imm32`.
const FRAME_PROLOGUE: Pattern =
   Pattern::new("55 41 57 41 56 41 55 41 54 56 57 53 48 81 EC ?? ?? ?? ??");

/// `SysV` 6 pushes and `sub rsp, imm32`.
const FRAME_PROLOGUE_SYSV: Pattern =
   Pattern::new("55 41 57 41 56 41 55 41 54 53 48 81 EC ?? ?? ?? ??");

/// A function entry [`Image::hook_entry`] can displace: whole instructions
/// with no RIP-relative operand, at least 14 bytes.
#[derive(Clone, Copy, Debug)]
pub struct Prologue {
   pub pattern: Pattern,
   pub len:     usize,
}

impl Prologue {
   #[must_use]
   pub fn at(self, image: &Image<'_>, func: usize) -> bool {
      image
         .read(func, self.len)
         .is_some_and(|head| self.pattern.find_in(head).first() == Some(&0))
   }
}

/// Code references as `target << 32 | site` RVAs sorted by target: every
/// [`call_target`] into code, or every RIP-relative `lea`. One pass replaces a
/// `.text` scan per lookup, about a second each on `Discord.exe`.
struct RefIndex {
   key:  (usize, usize),
   base: usize,
   refs: Vec<u64>,
}

static CALLS: Mutex<Option<Arc<RefIndex>>> = Mutex::new(None);
static LEAS: Mutex<Option<Arc<RefIndex>>> = Mutex::new(None);

/// The shared index in `cache` for `image`, built on first use from the
/// `(site, target)` pairs `refs` finds in each executable segment.
fn ref_index(
   image: &Image<'_>,
   cache: &Mutex<Option<Arc<RefIndex>>>,
   refs: impl Fn(usize, &[u8], &mut dyn FnMut(usize, usize)),
) -> Arc<RefIndex> {
   let base = image
      .segments
      .iter()
      .map(|segment| segment.addr)
      .min()
      .unwrap_or(0);
   let code_len = image
      .segments
      .iter()
      .filter(|segment| segment.executable)
      .map(|segment| segment.bytes.len())
      .sum();
   let key = (base, code_len);
   let mut cached = cache.lock().unwrap_or_else(PoisonError::into_inner);
   if let Some(index) = cached.as_ref().filter(|index| index.key == key) {
      return Arc::clone(index);
   }
   let rva = |addr: usize| {
      addr
         .checked_sub(base)
         .and_then(|rva| u32::try_from(rva).ok())
         .map(u64::from)
   };
   let mut all = Vec::new();
   for segment in image.segments.iter().filter(|segment| segment.executable) {
      refs(segment.addr, &segment.bytes, &mut |site, target| {
         if let (Some(target), Some(site)) = (rva(target), rva(site)) {
            all.push(target << 32 | site);
         }
      });
   }
   all.sort_unstable();
   let index = Arc::new(RefIndex {
      key,
      base,
      refs: all,
   });
   *cached = Some(Arc::clone(&index));
   index
}

/// Drops both indexes, 80 MB on a 2.0 build.
pub fn forget() {
   for cache in [&CALLS, &LEAS] {
      *cache.lock().unwrap_or_else(PoisonError::into_inner) = None;
   }
}

/// Every call into code.
fn call_index(image: &Image<'_>) -> Arc<RefIndex> {
   ref_index(image, &CALLS, |addr, bytes, push| {
      for offset in memchr::memchr2_iter(0xE8, 0xFF, bytes) {
         if let Some((_, callee)) = call_target(image, &bytes[offset..], addr + offset)
            && image.is_code(callee)
         {
            push(addr + offset, callee);
         }
      }
   })
}

/// Every `lea r, [rip + disp32]`, any REX.
fn lea_index(image: &Image<'_>) -> Arc<RefIndex> {
   ref_index(image, &LEAS, |addr, bytes, push| {
      for pos in memchr::memchr_iter(0x8D, bytes) {
         let (Some(&rex), Some(&modrm), Some(disp)) = (
            pos.checked_sub(1).and_then(|at| bytes.get(at)),
            bytes.get(pos + 1),
            bytes.get(pos + 2..pos + 6),
         ) else {
            continue;
         };
         if rex & 0xF0 != 0x40 || modrm & 0xC7 != 0x05 {
            continue;
         }
         let disp = i32::from_le_bytes([disp[0], disp[1], disp[2], disp[3]]);
         if let Some(target) = (addr + pos + 6).checked_add_signed(disp as isize) {
            push(addr + pos - 1, target);
         }
      }
   })
}

/// Frees the shared indexes once every locator has run.
pub fn release_call_index() {
   *CALLS.lock().unwrap_or_else(PoisonError::into_inner) = None;
   *LEAS.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

impl RefIndex {
   /// The sites referencing a target in `targets`, as `(site, target)` in
   /// target then site order.
   fn range(&self, targets: std::ops::RangeInclusive<usize>) -> Vec<(usize, usize)> {
      let rva = |addr: usize| {
         u64::try_from(addr.saturating_sub(self.base))
            .unwrap_or(u64::MAX)
            .min(u64::from(u32::MAX))
      };
      let (low, high) = (rva(*targets.start()), rva(*targets.end()));
      if *targets.end() < self.base {
         return Vec::new();
      }
      let start = self.refs.partition_point(|&r| r >> 32 < low);
      let end = self.refs.partition_point(|&r| r >> 32 <= high);
      self.refs[start..end]
         .iter()
         .map(|&r| {
            (
               self.base + (r & 0xFFFF_FFFF) as usize,
               self.base + (r >> 32) as usize,
            )
         })
         .collect()
   }

   /// The sites referencing `target`, in address order.
   fn sites(&self, target: usize) -> impl Iterator<Item = usize> {
      self
         .range(target..=target)
         .into_iter()
         .map(|(site, _)| site)
   }

}

fn imm32(image: &Image<'_>, at: usize) -> Option<usize> {
   image.read_u32(at).map(|value| value as usize)
}

fn rel32_target(image: &Image<'_>, field: usize) -> Option<usize> {
   let rel = image.read_u32(field)?.cast_signed();
   (field + 4).checked_add_signed(rel as isize)
}


/// Starts of the `lea reg, [rip + target]` instructions, in address order.
fn lea_refs(image: &Image<'_>, target: usize) -> Vec<usize> {
   lea_index(image).sites(target).collect()
}

/// The functions that call `callee`.
fn callers(image: &Image<'_>, callee: usize) -> HashSet<usize> {
   call_index(image)
      .sites(callee)
      .filter_map(|site| Some(image.function_bounds(site)?.0))
      .collect()
}

/// Calls in `[start, start + len)` to what looks like a function entry, in
/// order.
fn calls_in(image: &Image<'_>, start: usize, len: usize) -> Vec<(usize, usize)> {
   let Some(bytes) = image.read(start, len) else {
      return Vec::new();
   };
   // A `call rel32` decoded at the wrong offset lands anywhere in `.text`, so
   // its target must also open like a function, and not sit inside one the
   // unwind table bounds. Linux build 2233's TesterUpdates page holds such a
   // false call into the middle of a function right before `ActionRow`.
   let entry = |target: usize| {
      if image
         .function_bounds(target)
         .is_some_and(|(start, _)| start != target)
      {
         return false;
      }
      image.is_function(target)
         || image.read(target, 1).is_some_and(|first| {
            matches!(
               first[0],
               0xE9
                  | 0x48
                  | 0x4C
                  | 0x40
                  | 0x41
                  | 0x55
                  | 0x53
                  | 0x56
                  | 0x57
                  | 0x89
                  | 0x8B
                  | 0xB8
                  | 0x31
                  | 0x33
            )
         })
   };
   let mut out = Vec::new();
   let mut idx = 0;
   while idx < bytes.len() {
      if let Some((size, target)) = call_target(image, &bytes[idx..], start + idx)
         && image.is_code(target)
         && (bytes[idx] == 0xFF || entry(target))
      {
         out.push((start + idx, target));
         idx += size;
         continue;
      }
      idx += 1;
   }
   out
}

/// Win64 `Endpoints::for_stack` prologue: 3 pushes, `sub rsp, imm32` and
/// `lea rbp, [rsp + imm32]`.
pub const ENDPOINTS_PROLOGUE: Prologue = Prologue {
   pattern: Pattern::new("55 56 57 48 81 EC ?? ?? ?? ?? 48 8D AC 24 ?? ?? ?? ??"),
   len:     18,
};

/// `SysV` `Endpoints::for_stack` prologue: 2 pushes and `sub rsp, imm32`, ahead
/// of `mov rbx, rdi`.
pub const ENDPOINTS_PROLOGUE_SYSV: Prologue = Prologue {
   pattern: Pattern::new("41 56 53 48 81 EC ?? ?? ?? ?? 48 89 FB"),
   len:     13,
};

/// Win64 `Endpoints::for_stack` prologue on 2.0.101652: 7 pushes and
/// `sub rsp, imm32`.
pub const ENDPOINTS_PROLOGUE_WIDE: Prologue = Prologue {
   pattern: Pattern::new("55 41 57 41 56 41 54 56 57 53 48 81 EC ?? ?? ?? ??"),
   len:     17,
};

/// `SysV` `Endpoints::for_stack` prologue on 2.0.101652: 6 pushes and
/// `sub rsp, imm32`.
pub const ENDPOINTS_PROLOGUE_SYSV_WIDE: Prologue = Prologue {
   pattern: FRAME_PROLOGUE_SYSV,
   len:     17,
};

/// Whether `func` opens with a prologue `Endpoints::for_stack` has had on this
/// image's ABI.
#[must_use]
pub fn endpoints_hookable(image: &Image<'_>, func: usize) -> bool {
   let known: &[Prologue] = if Abi::of(image) == Abi::Win64 {
      &[ENDPOINTS_PROLOGUE, ENDPOINTS_PROLOGUE_WIDE]
   } else {
      &[ENDPOINTS_PROLOGUE_SYSV, ENDPOINTS_PROLOGUE_SYSV_WIDE]
   };
   known.iter().any(|prologue| prologue.at(image, func))
}

/// `libdiscord`'s endpoint table builder, `fn(out, stack: u8) -> out`.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct Endpoints {
   pub func:        usize,
   /// Discord's `String::from(out, ptr, len)`, which allocates through its own
   /// global allocator, or with `alloc` its `RawVec` allocation,
   /// `fn(out: &mut (tag, cap, ptr), cap, zeroed: bool, align, size)`.
   pub string_from: usize,
   pub alloc:       bool,
}

const REMOTE_AUTH_URL: &[u8] = b"wss://remote-auth-gateway.discord.gg/?v=2";

/// The one function that loads the remote auth gateway URL.
///
/// It copies the API origin for the stack, `{origin}/api/v9`, and the gateway,
/// remote auth and RTC latency URLs into its output. Older builds copy each
/// literal through `String::from`, whose call follows the load. 2.0.101652
/// allocates each string first, the URL's length in the size argument, and
/// copies the literal in with `movups`. Rust packs these literals without a
/// NUL.
pub fn endpoints(image: &Image<'_>) -> Found<Endpoints> {
   let literals = image.find_bytes(REMOTE_AUTH_URL);
   let leas = lea_index(image);
   let sites: Vec<usize> = literals
      .iter()
      .flat_map(|&target| leas.sites(target).collect::<Vec<_>>())
      .collect();
   if !sites.is_empty() {
      let site = one("remote auth URL load", &sites)?;
      let func = image
         .function_containing(site)
         .ok_or("remote auth URL load has no unwind entry")?;
      let (_, string_from) = calls_in(image, site, 0x20)
         .into_iter()
         .next()
         .ok_or("remote auth URL is never copied")?;
      return Ok(Endpoints { func, string_from, alloc: false });
   }
   let sites: Vec<usize> = literals
      .iter()
      .flat_map(|&target| movups_loads(image, target))
      .collect();
   let site = one("remote auth URL load", &sites)?;
   let func = image
      .function_containing(site)
      .ok_or("remote auth URL load has no unwind entry")?;
   let (_, alloc) = calls_in(image, func, site - func)
      .into_iter()
      .rev()
      .find(|&(call, _)| sized_before(image, call, REMOTE_AUTH_URL.len()))
      .ok_or("remote auth URL's string is never allocated")?;
   Ok(Endpoints { func, string_from: alloc, alloc: true })
}

/// The `movups xmm, [rip + disp32]` instructions that load from `target`.
fn movups_loads(image: &Image<'_>, target: usize) -> Vec<usize> {
   let mut found = Vec::new();
   for segment in image.segments.iter().filter(|segment| segment.executable) {
      let bytes = &segment.bytes;
      for pos in memchr::memmem::find_iter(bytes, &[0x0F, 0x10]) {
         let (Some(&modrm), Some(disp)) = (bytes.get(pos + 2), bytes.get(pos + 3..pos + 7)) else {
            continue;
         };
         if modrm & 0xC7 != 0x05 {
            continue;
         }
         let disp = i32::from_le_bytes([disp[0], disp[1], disp[2], disp[3]]);
         if (segment.addr + pos + 7).checked_add_signed(disp as isize) == Some(target) {
            found.push(segment.addr + pos);
         }
      }
   }
   found
}

/// Whether `mov edx, len` or `mov esi, len`, the size argument on Win64 or
/// `SysV`, comes in the 0x20 bytes before `call`.
fn sized_before(image: &Image<'_>, call: usize, len: usize) -> bool {
   let (Some(start), Ok(len)) = (call.checked_sub(0x20), u32::try_from(len)) else {
      return false;
   };
   let Some(head) = image.read(start, 0x20) else {
      return false;
   };
   let imm = len.to_le_bytes();
   [0xBA, 0xBE].iter().any(|&op| {
      let want = [op, imm[0], imm[1], imm[2], imm[3]];
      head.windows(want.len()).any(|window| window == want)
   })
}

/// The `je` that leaves `preferred_regions` out of the voice state update
/// (op 4) when it is `None`: `cmp r64, -1; je past_the_field` just before the
/// field name's load.
///
/// The register may be `r8..r15` (REX.B), as on Linux. 2.0.101989 loads the
/// name in a function of its own, which is called in the load's place.
pub fn preferred_regions_skip(image: &Image<'_>) -> Found<usize> {
   const NAME: &[u8; 0x11] = b"preferred_regions";
   const LEN: [u8; 4] = [0x11, 0, 0, 0];
   /// Further than any setup between the load and the length's.
   const REACH: usize = 0x18;
   let leas = lea_index(image);
   let sites: Vec<usize> = image
      .find_bytes(NAME)
      .into_iter()
      .flat_map(|target| leas.sites(target).collect::<Vec<_>>())
      // `preferred_region` can sit right before a name that starts with an s.
      .filter(|&site| {
         image
            .read(site + 7, REACH)
            .is_some_and(|after| after.windows(4).any(|len| len == LEN))
      })
      .collect();
   let load = one("preferred_regions load", &sites)?;
   let site = call_index(image)
      .range(load.saturating_sub(0x10)..=load)
      .first()
      .map_or(load, |&(call, _)| call);
   let start = site - 0x20;
   let head = image
      .read(start, 0x20)
      .ok_or("preferred_regions load is unmapped")?;
   let found = Pattern::new("?? 83 ?? FF 74 ??").find_in(head);
   let &cmp = found
      .iter()
      .rev()
      .find(|&&at| (0x48..=0x4F).contains(&head[at]) && head[at + 2] & 0xF8 == 0xF8)
      .ok_or("preferred_regions has no skip branch")?;
   let je = start + cmp + 4;
   let target = (je + 2).wrapping_add_signed(isize::from(head[cmp + 5].cast_signed()));
   if target <= site {
      return Err(format!("preferred_regions skip at {je:#x} jumps back"));
   }
   Ok(je)
}

/// The capture high-pass filter's biquad coefficients, `a1, a2, b0, b1, b2`
/// for 16, 32 and 48 kHz in order, as WebRTC's audio processing ships them.
pub const HIGH_PASS_COEFFICIENTS: [f32; 15] = [
   -1.94448, 0.94598, 0.97261, -1.94523, 0.97261, -1.97223, 0.97261, 0.98621, -1.97242, 0.98621,
   -1.98149, 0.98166, 0.99079, -1.98157, 0.99079,
];

/// The capture high-pass filter's coefficient table in `.rdata`.
pub fn high_pass_coefficients(image: &Image<'_>) -> Found<usize> {
   let bytes: Vec<u8> = HIGH_PASS_COEFFICIENTS
      .iter()
      .flat_map(|value| value.to_le_bytes())
      .collect();
   one("high-pass coefficients", &image.find_bytes(&bytes))
}

/// What Discord divides by the frame rate for the least time between two
/// pictures of a captured window or screen, in units of 100 ns. It is a second
/// less 1%.
pub const CAPTURE_SECOND: u32 = 9_900_000;

/// How the Windows media core tells Windows about a stream's frame rate.
pub struct CaptureLimit {
   /// The two-byte jump past it, taken unless captures pace themselves.
   pub skip:   usize,
   /// Where `mov eax, CAPTURE_SECOND` keeps its number.
   pub second: usize,
}

/// `cmp byte [capture + n], 1; jne skip`, then `mov eax, CAPTURE_SECOND; xor
/// edx, edx; div fps` and the call that sets the least time.
pub fn capture_limit(image: &Image<'_>) -> Found<CaptureLimit> {
   const BEFORE: usize = 64;
   let mut load = vec![0xB8];
   load.extend(CAPTURE_SECOND.to_le_bytes());
   let sites: Vec<usize> = image
      .find_bytes(&load)
      .into_iter()
      .filter(|&at| {
         // `xor edx, edx; div r32`, with or without a prefix
         image.read(at + load.len(), 5).is_some_and(|next| {
            next.starts_with(&[0x31, 0xD2]) && next[2..].windows(2).any(|op| op[0] == 0xF7 && op[1] & 0xF8 == 0xF0)
         })
      })
      .collect();
   let load = one("capture second", &sites)?;
   let start = load - BEFORE;
   let code = image.read(start, BEFORE).ok_or("no code in front of the capture second")?;
   let skips: Vec<usize> = code
      .windows(9)
      .enumerate()
      .filter(|(at, op)| {
         let lands = start + at + 9 + usize::from(op[8]);
         op[..2] == [0x80, 0xB9] && op[4..8] == [0, 0, 1, 0x75] && op[8] < 0x80 && lands < load
      })
      .map(|(at, _)| start + at + 7)
      .collect();
   Ok(CaptureLimit {
      skip:   one("capture limit skip", &skips)?,
      second: load + 1,
   })
}

/// Where the Linux media core keeps the lowest frame rate that it offers the
/// system as a stream's highest.
///
/// `cmp eax, 61; mov ecx, 60; cmovae ecx, eax`, the bigger of 60 and what the
/// stream wants, in the function that logs what it offers.
pub fn offered_frame_rate(image: &Image<'_>) -> Found<usize> {
   let code = [0x83, 0xF8, 0x3D, 0xB9, 0x3C, 0, 0, 0, 0x0F, 0x43, 0xC8];
   let leas = lea_index(image);
   // the text's length comes first
   let offers: Vec<usize> = image
      .find_bytes(b"Offering max_framerate ")
      .into_iter()
      .flat_map(|text| leas.sites(text - 1).collect::<Vec<_>>())
      .filter_map(|site| image.function_containing(site))
      .collect();
   let sites: Vec<usize> = image
      .find_bytes(&code)
      .into_iter()
      .filter(|&at| image.function_containing(at).is_some_and(|func| offers.contains(&func)))
      .collect();
   one("offered frame rate", &sites).map(|at| at + 4)
}

/// The switch to another account, `fn(_, account: &Account, u8, _, _, _, _)`.
///
/// The single caller of the function that logs "switched accounts in place".
/// `Account` is 48 bytes and holds the account's token.
pub fn account_switch(image: &Image<'_>) -> Found<usize> {
   let leas = lea_index(image);
   let site = one(
      "switched accounts log",
      &image
         .find_bytes(b"switched accounts in place")
         .into_iter()
         .flat_map(|target| leas.sites(target).collect::<Vec<_>>())
         .collect::<Vec<_>>(),
   )?;
   let logger = image
      .function_containing(site)
      .ok_or("switched accounts log has no unwind entry")?;
   one(
      "account switch",
      &callers(image, logger).into_iter().collect::<Vec<_>>(),
   )
}

/// The login form's body, in the login page and the Add Account modal.
///
/// `fn(sret: *mut AnyElement, _, step: &u64, u8, _, _)`. Its entry jumps on
/// the step, which is 0 while it asks for the email and password.
pub fn login_form(image: &Image<'_>) -> Found<usize> {
   // `mov rax, [step]; lea table_reg, [table]; movsxd rax, [table_reg +
   // rax*4]; add rax, table_reg; jmp rax`, the jump on the step, which sits in
   // `r8` on Win64 and `rdx` on SysV. Builds differ in what the frame setup
   // before it saves, and in the register that holds the table.
   let (frame, dispatch) = match Abi::of(image) {
      Abi::Win64 => (
         FRAME_PROLOGUE,
         Pattern::new("49 8B 00 48 8D 0D ?? ?? ?? ?? 48 63 04 81 48 01 C8 FF E0"),
      ),
      Abi::SysV => (
         FRAME_PROLOGUE_SYSV,
         Pattern::new("48 8B 02 48 8D ?? ?? ?? ?? ?? 48 63 04 ?? 48 01 ?? FF E0"),
      ),
   };
   let leas = lea_index(image);
   let mut funcs: Vec<usize> = image
      .find_bytes(b"Forgot your password?")
      .into_iter()
      .flat_map(|target| leas.sites(target).collect::<Vec<_>>())
      .filter_map(|site| image.function_containing(site))
      .filter(|&func| {
         image.read(func, 0x60).is_some_and(|head| {
            frame.find_in(head).first() == Some(&0) && !dispatch.find_in(head).is_empty()
         })
      })
      .collect();
   funcs.sort_unstable();
   funcs.dedup();
   one("login form", &funcs)
}

/// The login page's QR code column, `fn(sret: *mut AnyElement, view, window,
/// cx)`: what calls the QR code's card, in the pages with the login form.
pub fn login_qr(image: &Image<'_>, ix: &Index<'_>) -> Found<usize> {
   let pages = callers(image, login_form(image)?);
   let leas = lea_index(image);
   let mut columns: Vec<usize> = image
      .find_bytes(b"Log in with QR Code")
      .into_iter()
      .flat_map(|target| leas.sites(target).collect::<Vec<_>>())
      .filter_map(|site| image.function_containing(site))
      .flat_map(|card| callers(image, card))
      .filter(|&column| !callers(image, column).is_disjoint(&pages))
      .collect();
   columns.sort_unstable();
   columns.dedup();
   let column = one("login QR code column", &columns)?;
   // all of its arguments are in registers
   super::stack_arity(ix, &ix.func(column)?).map_or(Ok(column), |args| {
      Err(format!("login QR code column takes {args} arguments"))
   })
}

/// The login page and the Add Account window, which 2.0.101989 draws in one
/// piece each, so nothing goes between their rows.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct LoginPage {
   /// `fn(out: *mut AnyElement, view, window, cx, ..)` with six arguments.
   pub render: usize,
   /// Builds the email field, which both have while they ask to log in.
   pub email:  usize,
   /// Builds the page's form around that field, but not the window's.
   pub page:   usize,
}

#[cfg(desktop_locators)]
pub fn login_page(ix: &Index<'_>) -> Found<LoginPage> {
   const VIEW: &[u8] = b"discord_desktop_auth_view::login::DomLogin";
   let named = |func: &crate::index::Func<'_>| {
      func
         .loads()
         .into_iter()
         .filter(|&at| ix.image.read(at, VIEW.len()) == Some(VIEW))
         .count()
   };
   // GPUI calls a render from a closure in its `app.rs`. It names its type for
   // every listener it hands out, and nothing else does as often.
   let closures = ["gpui-pre/src/app.rs", "vendor/gpui/src/app.rs"].map(|file| ix.source(file));
   let counts: Vec<(usize, usize)> = ix
      .literal(VIEW)
      .iter()
      .filter(|func| {
         let callers = func.callers();
         closures
            .iter()
            .flat_map(crate::index::Funcs::iter)
            .any(|from| callers.iter().any(|to| to.start == from.start))
      })
      .map(|func| (named(func), func.start))
      .collect();
   let most = counts.iter().map(|&(count, _)| count).max().unwrap_or(0);
   let renders: Vec<usize> =
      counts.iter().filter(|&&(count, _)| count == most).map(|&(_, start)| start).collect();
   let render = one("login page render", &renders)?;
   let old = login_form(ix.image).ok();
   let emails: Vec<usize> = ix
      .literal(b"FORM_LABEL_EMAIL_OR_PHONE_NUMBER")
      .iter()
      .map(|func| func.start)
      .filter(|&start| Some(start) != old)
      .collect();
   let email = one("login page email field", &emails)?;
   let titled = ix.literal(b"LOGIN_TITLE");
   let pages: Vec<usize> = ix
      .func(email)?
      .callers()
      .iter()
      .map(|func| func.start)
      .filter(|&start| titled.iter().any(|func| func.start == start))
      .collect();
   Ok(LoginPage {
      render,
      email,
      page: one("login page form", &pages)?,
   })
}

/// What opens a video by its address, `fn(url: &str) -> (_, _)`, and starts the
/// thread that asks for its parts. Only it says when that thread can't start.
#[cfg(desktop_locators)]
pub fn video_open(ix: &Index<'_>) -> Found<usize> {
   let complaint = ix.text(b"video: no range loader thread").into_iter().flat_map(|at| ix.loads_of(at..at + 1));
   ix.funcs(complaint.map(|(site, _)| site)).one("video opener").map(|func| func.start)
}

/// Whether a picture's host is one the menus offer Copy Image and Save Image
/// for: Discord's own, a few GIF sites' or this computer.
///
/// `fn(host: &str, type: Option<&str>, original_type: Option<&str>) -> bool`.
#[cfg(desktop_locators)]
pub fn picture_host(ix: &Index<'_>) -> Found<usize> {
   let naming = |host: &[u8]| ix.funcs(ix.text(host).into_iter().flat_map(|at| ix.loads_of(at..at + 1)).map(|(site, _)| site));
   naming(b"discordapp.net")
      .and(&naming(b"media.discordapp.net"))
      .filter(|func| {
         ix.image.read(func.start, func.end - func.start).is_some_and(|body| {
            [b"localhos", b"127.0.0."].iter().all(|host| body.windows(host.len()).any(|word| word == *host))
         })
      })
      .one("picture host check")
      .map(|func| func.start)
}

/// The check every login form runs before it sends anything.
///
/// `fn(login: &str, password: &str) -> u8`: 0 when the login is empty, 1 when
/// the password is, 2 when both are filled in.
pub fn login_filled(image: &Image<'_>) -> Found<usize> {
   // The whole function: `cmp password_len, 1; mov al, 2; sbb al, 0; xor ecx,
   // ecx; test login_len, login_len; movzx eax, al; cmove eax, ecx; ret`.
   let whole = match Abi::of(image) {
      Abi::Win64 => Pattern::new("49 83 F9 01 B0 02 1C 00 31 C9 48 85 D2 0F B6 C0 0F 44 C1 C3"),
      Abi::SysV => Pattern::new("48 83 F9 01 B0 02 1C 00 31 C9 48 85 F6 0F B6 C0 0F 44 C1 C3"),
   };
   one("login field check", &image.scan(whole))
}

/// `libdiscord`'s token to user ID parser, `fn(&&Token) -> Option<u64>`, and
/// where the token's string data and length sit in `Token`.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct TokenUserId {
   pub func: usize,
   pub data: usize,
   pub len:  usize,
}

/// It splits the token on `.` and base64-decodes the first part as the ID,
/// which only Discord's token format satisfies.
///
/// On `SysV` the compiler keeps the split in a loop, so the parser is found by
/// its entry: the token's string data and length loaded through `&&Token`.
pub fn token_user_id(image: &Image<'_>) -> Found<TokenUserId> {
   // 100825 loads the token the same way, after a smaller frame, and splits
   // it in an inline loop.
   const WIN64_100825: Pattern = Pattern::new(
      "55 56 57 53 48 83 EC ?? 48 8D 6C 24 ?? 48 C7 45 00 FE FF FF FF 48 8B 01 48 8B 70 ?? \
       48 8B 78 ?? 31 DB",
   );
   if Abi::of(image) == Abi::Win64
      && let [func] = image.scan(WIN64_100825)[..]
   {
      let head = image.read(func + 27, 8).ok_or("token user ID parser is unreadable")?;
      return Ok(TokenUserId {
         func,
         data: usize::from(head[0]),
         len: usize::from(head[4]),
      });
   }
   let (parser, loads) = match Abi::of(image) {
      Abi::Win64 => (
         Pattern::new(
         "55 56 57 48 81 EC ?? ?? ?? ?? 48 8D AC 24 ?? ?? ?? ?? 48 C7 45 ?? FE FF FF FF 48 8B 01 \
          48 8B 70 ?? 48 8B 40 ?? 48 C7 45 ?? 00 00 00 00 48 89 45 ?? 48 8D 55 ?? 48 89 75 ?? \
          48 89 45 ?? 48 C7 45 ?? 00 00 00 00 48 89 45 ?? 48 B8 2E 00 00 00 2E 00 00 00",
         ),
         32,
      ),
      Abi::SysV => (
         Pattern::new(
            "41 57 41 56 41 54 53 48 83 EC ?? 48 8B 07 48 8B ?? ?? 4C 8B ?? ??",
         ),
         17,
      ),
   };
   let func = one("token user ID parser", &image.scan(parser))?;
   let head = image
      .read(func + loads, 8)
      .ok_or("token user ID parser is unreadable")?;
   Ok(TokenUserId {
      func,
      data: usize::from(head[0]),
      len: usize::from(head[4]),
   })
}

/// The `jne` in the voice connection's DAVE version check.
///
/// It lets any version but 0 through. Spacebar's voice servers never speak
/// DAVE, so with it made a `jmp` version 0 is accepted at session start and
/// in transitions.
///
/// The version is the fourth argument, `r9w` on Win64 and `cx` on `SysV`.
pub fn dave_downgrade_allow(image: &Image<'_>) -> Found<usize> {
   let (check, jne) = match Abi::of(image) {
      Abi::Win64 => (
         Pattern::new("66 45 85 C9 75 ?? 44 89 C3 48 89 D7 45 84 C0 75 ?? 80 BF ?? ?? 00 00 00 74 ?? C6 06 FF"),
         4,
      ),
      Abi::SysV => (
         Pattern::new(
            "66 85 ?? 75 ?? 45 89 ?? 45 89 ?? 89 ?? 49 89 ?? 40 84 ?? 75 ?? 41 80 ?? ?? ?? ?? ?? 00 74 ?? C6 ?? FF",
         ),
         3,
      ),
   };
   Ok(one("DAVE version check", &image.scan(check))? + jne)
}

/// Page 23's sidebar name, `Developer Options`, and the immediate holding its
/// length. The page is staff only, so the runtime renames it for its Servers
/// page.
#[derive(Clone, Copy, Debug)]
pub struct SparePage {
   pub name: usize,
   pub len:  usize,
}

/// Page 23's label loader: `lea <arg2>, [name]`, then its length moved into
/// the third argument register.
pub fn settings_spare_page(image: &Image<'_>) -> Found<SparePage> {
   const NAME: &[u8] = b"Developer Options";
   let found: Vec<SparePage> = image
      .find_bytes(NAME)
      .into_iter()
      .flat_map(|name| lea_refs(image, name).into_iter().map(move |lea| (name, lea)))
      .filter_map(|(name, lea)| {
         let next = image.read(lea + 7, 6)?;
         let len = match next {
            [0x41, 0xB8, ..] => lea + 9,
            [0xBA, ..] => lea + 8,
            _ => return None,
         };
         (imm32(image, len)? == NAME.len()).then_some(SparePage { name, len })
      })
      .collect();
   one("spare settings page loader", &found)
}

/// A sidebar section's page list: the pointer and length fields of its static
/// entry, and the pages it lists.
#[derive(Clone, Debug)]
pub struct SidebarSection {
   pub pages_field: usize,
   pub len_field:   usize,
   pub pages:       Vec<u8>,
}

/// Every copy of the `Staff Only` section, which lists page 23, and of the
/// last one (`Other`), which lists page 24. Discord keeps the table twice.
#[derive(Clone, Debug)]
pub struct SidebarSections {
   pub staff: Vec<SidebarSection>,
   pub other: Vec<SidebarSection>,
}

/// Each section entry holds a flag, then its id, name, translation key and
/// pages, so the page list sits `0x28` past the pointer to the id.
pub fn settings_sections(image: &Image<'_>) -> Found<SidebarSections> {
   fn sections(image: &Image<'_>, id: &[u8], page: u8) -> Found<Vec<SidebarSection>> {
      let read_u64 = |at: usize| {
         image
            .read(at, 8)
            .and_then(|bytes| <[u8; 8]>::try_from(bytes).ok())
            .map(|bytes| usize::try_from(u64::from_le_bytes(bytes)).unwrap_or(usize::MAX))
      };
      let found: Vec<(usize, usize, usize)> = image
         .find_bytes(id)
         .into_iter()
         .flat_map(|text| image.pointers_to(text))
         .filter(|&slot| read_u64(slot + 8) == Some(id.len()))
         .filter_map(|slot| {
            let pages = read_u64(slot + 0x28)?;
            let len = read_u64(slot + 0x30)?;
            (1..=16).contains(&len).then_some((slot, pages, len))
         })
         .filter(|&(_, pages, len)| image.read(pages, len).is_some_and(|list| list.contains(&page)))
         .collect();
      found
         .into_iter()
         .map(|(slot, pages, len)| {
            Ok(SidebarSection {
               pages_field: slot + 0x28,
               len_field:   slot + 0x30,
               pages:       image.read(pages, len).ok_or("section pages unmapped")?.to_vec(),
            })
         })
         .collect()
   }
   let staff = sections(image, b"USER_SETTINGS_STAFF_ONLY_SECTION", 23)?;
   let other = sections(image, b"USER_SETTINGS_UTILITY_SECTION", 24)?;
   if staff.is_empty() || staff.len() != other.len() {
      return Err(format!(
         "sidebar sections matched {} staff and {} other",
         staff.len(),
         other.len()
      ));
   }
   Ok(SidebarSections { staff, other })
}

/// The function building the account's perks, and where its answer keeps the
/// upload limit in bytes.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct UploadLimit {
   pub func:  usize,
   pub field: usize,
}

/// The account perks function and its upload limit field.
///
/// Two functions pick the limit by Nitro tier (`mov <reg>, 50 MiB; jmp; mov
/// <reg>, 10 MiB`): the perks builder, and the one caller that copies its
/// answer out unchanged. The caller is hooked, the builder names the field.
pub fn upload_limit(image: &Image<'_>, ix: &Index<'_>) -> Found<UploadLimit> {
   const TIERS: Pattern = Pattern::new("?? 00 00 20 03 EB ?? ?? 00 00 A0 00");
   let sites: Vec<(usize, usize)> = image
      .scan(TIERS)
      .into_iter()
      .filter_map(|site| Some((image.function_bounds(site)?.0, site)))
      .collect();
   #[cfg(desktop_locators)]
   if ix.isa == (Isa::X86_64 { win64: false }) && image.format == Format::Elf {
      return upload_limit_inlined(ix, &sites);
   }
   #[cfg(not(desktop_locators))]
   let _ = ix;
   // 101321 has the tiers in an unrelated function too.
   let pairs: Vec<(usize, (usize, usize))> = sites
      .iter()
      .flat_map(|&(inner, site)| {
         let callers = callers(image, inner);
         sites
            .iter()
            .filter(move |&&(outer, _)| outer != inner && callers.contains(&outer))
            .map(move |&(outer, _)| (outer, (inner, site)))
      })
      .collect();
   // 101989 builds the perks in the caller itself, as Linux does.
   #[cfg(desktop_locators)]
   if pairs.is_empty() {
      return upload_limit_inlined(ix, &sites);
   }
   let [(outer, (inner, site))] = pairs[..] else {
      return Err(format!(
         "upload limit tiers matched {} times, {} calling each other",
         sites.len(),
         pairs.len()
      ));
   };
   let reg = image
      .read(site, 1)
      .and_then(|op| op[0].checked_sub(0xB8))
      .filter(|reg| *reg < 8)
      .ok_or("upload limit register not found")?;
   let head = image.read(inner, 0x40).ok_or("perks builder is unmapped")?;
   let base = head
      .windows(3)
      .find(|w| w[0] == 0x48 && w[1] == 0x89 && w[2] & 0xF8 == 0xC8)
      .map(|w| w[2] & 7)
      .ok_or("perks builder answer register not found")?;
   let (_, end) = image.function_bounds(inner).ok_or("perks builder has no unwind entry")?;
   let body = image.read(inner, end - inner).ok_or("perks builder is unmapped")?;
   let store = |reg: u8| [0x48, 0x89, 0x40 | (reg << 3) | base];
   let direct = body
      .windows(4)
      .find(|w| w[..3] == store(reg))
      .map(|w| usize::from(w[3]));
   // 2383 parks the limit in a stack slot (`mov [rbp + d], reg`) and copies
   // it out later through another register.
   let through_slot = || {
      let after = image.read(site, 0x40)?;
      let parked = [0x48, 0x89, 0x45 | (reg << 3)];
      let slot = after.windows(4).find(|w| w[..3] == parked)?[3];
      let tail = &body[site - inner..];
      tail.windows(8).find_map(|w| {
         let loaded = (w[0] == 0x48 && w[1] == 0x8B && w[2] & 0xC7 == 0x45 && w[3] == slot)
            .then_some(w[2] >> 3 & 7)?;
         (w[4..7] == store(loaded)).then_some(usize::from(w[7]))
      })
   };
   let field = direct
      .or_else(through_slot)
      .ok_or("perks builder upload limit store not found")?;
   Ok(UploadLimit { func: outer, field })
}

/// How much one message holds in all its files together, `fn(client) -> u64`.
///
/// 500 MiB, or 1 GiB with an experiment on. What picks the limit for a single
/// file has the same two, but beside the 10 MiB everyone gets. Builds from
/// 101989 have it twice, the same code. Linux builds have it inline
/// ([`upload_totals`]).
#[cfg(desktop_locators)]
pub fn upload_total(ix: &Index<'_>) -> Found<Vec<usize>> {
   let holds = |func: &crate::index::Func<'_>, bytes: u32| {
      ix.image
         .read(func.start, func.end - func.start)
         .is_some_and(|body| body.windows(4).any(|word| word == bytes.to_le_bytes()))
   };
   let found: Vec<usize> = ix
      .source("client/src/ops/premium.rs")
      .filter(|func| holds(func, 500 << 20) && holds(func, 1 << 30) && !holds(func, 10 << 20))
      .iter()
      .map(|func| func.start)
      .collect();
   if found.is_empty() {
      return Err("upload total not found".to_owned());
   }
   Ok(found)
}

/// A place that picks [`upload_total`]'s answer by the experiment in `al`,
/// and the register it goes to.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct UploadTotal {
   pub at:  usize,
   pub len: usize,
   pub reg: u8,
}

/// Every one of those in a Linux build: `test al, al; mov eax, 1 GiB; mov
/// <reg>, 500 MiB; cmovne <reg>, rax`.
pub fn upload_totals(image: &Image<'_>) -> Found<Vec<UploadTotal>> {
   const LOW: Pattern = Pattern::new("84 C0 B8 00 00 00 40 ?? 00 00 40 1F 48 0F 45 ??");
   const HIGH: Pattern = Pattern::new("84 C0 B8 00 00 00 40 41 ?? 00 00 40 1F 4C 0F 45 ??");
   let mut found = Vec::new();
   for (pattern, len, first) in [(LOW, 16, 0), (HIGH, 17, 8)] {
      for at in image.scan(pattern) {
         let code = image.read(at, len).ok_or("upload total is unmapped")?;
         let (mov, moved) = (code[len - 9], code[len - 1]);
         if mov & 0xF8 == 0xB8 && moved == 0xC0 | (mov & 7) << 3 {
            found.push(UploadTotal { at, len, reg: first + (mov & 7) });
         }
      }
   }
   if found.is_empty() {
      return Err("upload total not found".to_owned());
   }
   Ok(found)
}

#[cfg(desktop_locators)]
fn upload_limit_inlined(ix: &Index<'_>, sites: &[(usize, usize)]) -> Found<UploadLimit> {
   let mut funcs = sites.iter().map(|&(func, _)| func).collect::<Vec<_>>();
   funcs.sort_unstable();
   // the builder picks a tier twice, and 101321 has the tiers once elsewhere.
   let twice = funcs
      .chunk_by(|a, b| a == b)
      .filter(|same| same.len() == 2)
      .map(|same| same[0])
      .collect::<Vec<_>>();
   let [func] = twice.as_slice() else {
      return Err(format!("upload limit tiers are in {} functions", twice.len()));
   };
   let sites = sites
      .iter()
      .copied()
      .filter(|&(site, _)| site == *func)
      .collect::<Vec<_>>();
   let function = ix.func(*func)?;
   let steps = function.steps();
   let returns = steps
      .iter()
      .enumerate()
      .filter_map(|(at, step)| (step.op == Op::Ret).then_some(at))
      .collect::<Vec<_>>();
   let [ret] = returns.as_slice() else {
      return Err(format!("upload limit builder returns {} times", returns.len()));
   };
   let result = steps[..*ret]
      .iter()
      .rev()
      .find_map(|step| {
         if flow::calls(step) || step.writes & 1 != 0 {
            match step.op {
               Op::Move { dst: 0, src } => Some(src),
               _ => Some(u8::MAX),
            }
         } else {
            None
         }
      })
      .filter(|&reg| reg != u8::MAX)
      .ok_or("upload limit builder return pointer not found")?;
   let mut stack = vec![Vec::new(); steps.len()];
   flow::walk(ix.isa, &steps, |at, _, regs| {
      stack[at] = (0u8..)
         .zip(regs)
         .filter_map(|(reg, val)| match val {
            flow::Val::Stack(offset) => Some((reg, *offset)),
            _ => None,
         })
         .collect();
   });
   let mut fields = sites
      .iter()
      .map(|&(_, site)| upload_limit_field(ix, &steps, &stack, site, result))
      .collect::<Result<Vec<_>, _>>()?;
   fields.sort_unstable();
   fields.dedup();
   let field = one("upload limit output field", &fields)?;
   Ok(UploadLimit {
      func:  function.start,
      field,
   })
}

#[cfg(desktop_locators)]
#[derive(Clone, Default, PartialEq, Eq)]
struct UploadAliases {
   regs:  [bool; 32],
   stack: HashSet<isize>,
}

#[cfg(desktop_locators)]
impl UploadAliases {
   fn merge(&mut self, other: &Self) -> bool {
      let before = self.clone();
      for (mine, theirs) in self.regs.iter_mut().zip(other.regs) {
         *mine |= theirs;
      }
      self.stack.extend(other.stack.iter().copied());
      *self != before
   }
}

#[cfg(desktop_locators)]
#[expect(
   clippy::too_many_lines,
   reason = "one CFG walk carries the tier value through stack slots"
)]
fn upload_limit_field(
   ix: &Index<'_>,
   steps: &[crate::index::Step],
   // what each step's registers point at on the stack
   stack: &[Vec<(u8, isize)>],
   site: usize,
   result: u8,
) -> Found<usize> {
   let at = steps
      .binary_search_by_key(&site, |step| step.at)
      .map_err(|_| "upload limit tier instruction was not decoded")?;
   let Op::Imm {
      reg: source,
      value: 0x0320_0000,
   } = steps[at].op
   else {
      return Err("upload limit tier value was not decoded".to_owned());
   };
   let start = at
      .checked_add(1)
      .filter(|&start| start < steps.len())
      .ok_or("upload limit tier has no following instructions")?;
   let mut initial = UploadAliases::default();
   initial.regs[usize::from(source)] = true;
   let mut states = vec![None; steps.len()];
   states[start] = Some(initial);
   let mut pending = VecDeque::from([start]);
   let mut fields = HashSet::new();
   let place = |at: usize, base: u8, offset: isize| {
      let &(_, start) = stack[at].iter().find(|&&(reg, _)| reg == base)?;
      start.checked_add(offset)
   };
   let caller_saved = ix.isa.caller_saved();
   while let Some(at) = pending.pop_front() {
      let mut state = states[at].clone().unwrap_or_default();
      let before = state.regs;
      let step = steps[at];
      match step.op {
         Op::Store {
            value: Value::Reg(reg),
            base,
            offset,
            size: 8,
         } if before[usize::from(reg)] => {
            if base == result {
               if let Ok(field) = usize::try_from(offset) {
                  fields.insert(field);
               }
            } else if let Some(slot) = place(at, base, offset) {
               state.stack.insert(slot);
            }
         },
         Op::Store {
            base,
            offset,
            size: 8,
            ..
         } => {
            if let Some(slot) = place(at, base, offset) {
               state.stack.remove(&slot);
            }
         },
         Op::StorePair {
            values,
            base,
            offset,
            size,
         } => {
            for (index, reg) in values.into_iter().enumerate() {
               let field = offset + isize::from(size) * index.cast_signed();
               if base == result && before[usize::from(reg)] {
                  if let Ok(field) = usize::try_from(field) {
                     fields.insert(field);
                  }
               } else if let Some(slot) = place(at, base, field) {
                  if before[usize::from(reg)] {
                     state.stack.insert(slot);
                  } else {
                     state.stack.remove(&slot);
                  }
               }
            }
         },
         _ => {},
      }
      for (reg, alias) in state.regs.iter_mut().enumerate() {
         if step.writes & (1 << reg) != 0 {
            *alias = false;
         }
      }
      match step.op {
         Op::Move { dst, src } => state.regs[usize::from(dst)] = before[usize::from(src)],
         Op::Load {
            reg,
            base,
            offset,
            size: 8,
         } => {
            state.regs[usize::from(reg)] =
               place(at, base, offset).is_some_and(|slot| state.stack.contains(&slot));
         },
         Op::LoadPair {
            regs,
            base,
            offset,
            size,
         } => {
            for (index, reg) in regs.into_iter().enumerate() {
               let field = offset + isize::from(size) * index.cast_signed();
               state.regs[usize::from(reg)] =
                  place(at, base, field).is_some_and(|slot| state.stack.contains(&slot));
            }
         },
         _ => {},
      }
      if flow::calls(&step) {
         for (reg, alias) in state.regs.iter_mut().enumerate() {
            if caller_saved & (1 << reg) != 0 {
               *alias = false;
            }
         }
      }
      let mut enqueue = |next: usize, next_state: &UploadAliases| {
         if next < states.len() {
            let changed = if states[next].is_none() {
               states[next] = Some(next_state.clone());
               true
            } else {
               states[next]
                  .as_mut()
                  .is_some_and(|existing| existing.merge(next_state))
            };
            if changed {
               pending.push_back(next);
            }
         }
      };
      match step.op {
         Op::Ret => {},
         Op::Jump(target) => {
            if let Ok(next) = steps.binary_search_by_key(&target, |step| step.at) {
               enqueue(next, &state);
            }
         },
         Op::Branch(target) => {
            if let Ok(next) = steps.binary_search_by_key(&target, |step| step.at) {
               enqueue(next, &state);
            }
            if at + 1 < steps.len() {
               enqueue(at + 1, &state);
            }
         },
         Op::Other if matches!(step.native, Native::X86(iced_x86::Mnemonic::Jmp)) => {},
         _ if at + 1 < steps.len() => enqueue(at + 1, &state),
         _ => {},
      }
   }
   let mut fields = fields.into_iter().collect::<Vec<_>>();
   fields.sort_unstable();
   one("upload limit output field", &fields)
}

/// Phoenix's network watcher.
///
/// The import slots it registers and cancels through, the callback it
/// registers for interface changes, and the check that lists the adapters that
/// are up, answering 0 when none are.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct NetworkWatch {
   pub register:   usize,
   pub cancel:     usize,
   pub callback:   usize,
   pub connection: usize,
}

/// The watcher registering `NotifyIpInterfaceChange` and
/// `NotifyUnicastIpAddressChange` with one context, cancelling the first when
/// the second fails.
pub fn network_watch(image: &Image<'_>) -> Found<NetworkWatch> {
   /// `lea rdx, [callback]; xor ecx, ecx; mov r8, context; xor r9d, r9d;
   /// call [import]`. The context sits in rdi on 2498 and r15 on 100825.
   const REGISTER: Pattern = Pattern::new("48 8D 15 ?? ?? ?? ?? 31 C9 ?? 89 ?? 45 31 C9 FF 15");
   const ADAPTERS: Pattern = Pattern::new("6A 2E 5B 4C 8B 3D");
   /// 2.0.101652 calls it through a register: `mov edx, 0x2E; xor r8d, r8d;
   /// call r64; mov r8b, 1; cmp eax, ERROR_BUFFER_OVERFLOW`.
   const ADAPTERS_CALL: Pattern = Pattern::new("BA 2E 00 00 00 45 31 C0 41 FF ?? ?? ?? ?? 83 F8 6F");
   let sites = image.scan(REGISTER);
   let mut pairs = sites.iter().filter_map(|&site| {
      let bounds = image.function_bounds(site)?;
      let inside: Vec<usize> = sites
         .iter()
         .copied()
         .filter(|&other| image.function_bounds(other) == Some(bounds))
         .collect();
      (inside.len() == 2 && inside[0] == site).then(|| (inside[0], inside[1], bounds))
   });
   let (Some((first, _, func)), None) = (pairs.next(), pairs.next()) else {
      return Err(format!("network watch registration matched {} times", sites.len()));
   };
   let body = image.read(func.0, func.1 - func.0).ok_or("network watch is unmapped")?;
   let slots: Vec<usize> = body
      .windows(2)
      .enumerate()
      .filter(|(_, op)| op == &[0xFF, 0x15])
      .filter_map(|(offset, _)| rel32_target(image, func.0 + offset + 2))
      .collect();
   let [register, _, cancel] = slots[..] else {
      return Err(format!("network watch makes {} import calls", slots.len()));
   };
   if register != rel32_target(image, first + 17).unwrap_or_default() {
      return Err("network watch registers through another slot".to_owned());
   }
   let mut adapters = image.scan(ADAPTERS);
   if adapters.is_empty() {
      adapters = image.scan(ADAPTERS_CALL);
   }
   let [adapters] = adapters[..] else {
      return Err(format!("network adapter check matched {} times", adapters.len()));
   };
   let connection = image
      .function_containing(adapters)
      .ok_or("network adapter check has no unwind entry")?;
   Ok(NetworkWatch {
      register,
      cancel,
      callback: rel32_target(image, first + 3).ok_or("network watch callback is unreadable")?,
      connection,
   })
}

/// What builds a row of the mana channel list, which nearly every channel's is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ChannelRowModel {
   /// `fn(&row, ..)`, called right before the row it describes is laid out.
   pub build:   usize,
   /// The channel's id in the row's description.
   pub channel: usize,
}

/// Finds [`ChannelRowModel`] from the id it gives the row.
///
/// The list's older rows, `channel::channel_row`, have the same id. They are
/// handed their return slot first, where this reads its description: the
/// channel, before it calls or tests anything, and nothing else as wide.
#[cfg(desktop_locators)]
pub fn channel_row_model(ix: &Index<'_>) -> Found<ChannelRowModel> {
   const ROW_ID: &[u8] = b"sidebar-channel";
   super::one_decoded("channel row model", ix.literal(ROW_ID), |func| {
      let row = ix.isa.arg(0).ok_or("no first argument register")?;
      let steps = func.steps();
      let head = steps
         .iter()
         .position(|step| flow::calls(step) || flow::jumps_away(step) || matches!(step.op, Op::Branch(_)))
         .unwrap_or(steps.len());
      let mut fields = Vec::new();
      flow::follow(ix.isa, &steps[..head], row, |step, holds| {
         if let Op::Load { base, offset, size: 8, .. } = step.op
            && holds(base)
         {
            fields.extend(usize::try_from(offset));
         }
      });
      Ok(ChannelRowModel {
         build:   func.start,
         channel: one("channel in the row's description", &fields)?,
      })
   })
}
