//! Each signed-in account's mention count and the account switcher's rows,
//! which `phoenix.ui.showAccountPings` builds on.
//!
//! Every signed-in account runs its own client. Phoenix keeps them in an app
//! global as 48-byte records holding the user id, the client and the account
//! number, and everything reads an account's store through a pointer to the
//! client. The app badge adds its mentions up from that store.
//!
//! Every list of accounts formats an account's `#discriminator` with one
//! helper, called once per row.
//!
//! Adding an account first asks one check whether fewer than five are signed
//! in, and saving them drops every account past the fifth.
//! `phoenix.ui.liftAccountLimit` turns both off.

use phoenix_hook::pattern::Pattern;

use crate::{
   Found,
   index::{
      Func,
      Index,
      Isa,
      Op,
      Reg,
      Step,
      Value,
      flow,
   },
   locate::counts,
};

fn x86_desktop(ix: &Index<'_>) -> bool {
   ix.isa == (Isa::X86_64 { win64: true })
      || (ix.isa == (Isa::X86_64 { win64: false })
         && ix.image.format == phoenix_hook::image::Format::Elf)
}

/// How many bytes an account record takes in the app global's `Vec`.
pub const RECORD_SIZE: usize = 0x30;
/// Where a record keeps the account's user id.
pub const RECORD_USER: usize = 0x18;
/// Where a record keeps the account's client, which the store reader takes a
/// pointer to.
pub const RECORD_CLIENT: usize = 0x20;
/// Where a record keeps the account number Phoenix logs.
pub const RECORD_INDEX: usize = 0x28;
/// Where a switcher row's account keeps its key, the account number or user id
/// its card is named after.
pub const ACCOUNT_KEY: usize = 0x60;

/// How many instructions the store reader has loaded the store by.
const READER_HEAD: usize = 16;
/// How many of the store reader's callers are asked how they release it.
const READERS: usize = 64;
/// Only callers this small are asked.
const READER_SIZE: usize = 0x400;
/// How many instructions the discriminator helper has tested the text by.
const TAG_HEAD: usize = 20;
const TAG_SIZE: usize = 0x100;
/// The stack slots `rbp` addresses in Win64 frames.
const RBP: Reg = 5;
const RAX: Reg = 0;
/// Calls between the app state log and the global holding the records.
const GLOBAL_DEPTH: usize = 3;
/// Functions this small or smaller are walked on the way to the global.
const SMALL: usize = 0x200;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct AccountPings {
   /// `fn(out: &mut Guard, client: &Client, location: &Location)`, which
   /// read-locks the client's store. Its guard's first word points `0x10`
   /// bytes before the store.
   pub read_store:  usize,
   /// Where the client keeps the store's lock.
   pub store_field: usize,
   /// `fn(&mut Guard)`.
   pub release:     usize,
   /// A `&Location` one of its callers hands `read_store`.
   pub location:    usize,
   /// `u32 fn(&Store, now: u64)`, with the time in unix milliseconds that
   /// mutes end by.
   pub mentions:    usize,
   /// `Option<&Global> fn(&App)` for the global holding the records.
   pub global:      usize,
   /// Where in the global its `Vec` of records sits.
   pub records:     usize,
   /// `fn(out: &mut Option<String>, account: &Account, hide: bool)`, which
   /// formats `#discriminator`.
   pub tag:         usize,
   /// Where an account keeps its discriminator: an optional `String`'s
   /// capacity, `usize::MAX` when there is none, then its pointer and length.
   pub discrim:     usize,
   /// The calls to `tag`, each with whether its list draws the tag right
   /// after the name rather than under it.
   pub sites:       Vec<(usize, bool)>,
}

pub fn account_pings(ix: &Index<'_>) -> Found<AccountPings> {
   if !x86_desktop(ix) {
      return Err("account pings are only decoded on Windows and Linux x86-64".to_owned());
   }
   let (read_store, store_field) = read_store(ix)?;
   let (release, location) = release_of(ix, read_store)?;
   let mentions = total_mentions(ix)?;
   let (global, records) = accounts_global(ix)?;
   let (tag, discrim) = tag_helper(ix)?;
   // builds without the manage accounts list draw every row the same way.
   let list = ix
      .literal(b"account-card:")
      .and(&ix.literal(b"account-avatar-"))
      .one("manage accounts list")
      .ok();
   let sites = ix
      .call_sites(tag)
      .into_iter()
      .map(|site| {
         (
            site,
            list.is_none_or(|list| (list.start..list.end).contains(&site)),
         )
      })
      .collect::<Vec<_>>();
   if sites.len() < 2 || !sites.iter().any(|&(_, inline)| inline) {
      return Err(format!("the discriminator helper {tag:#x} has calls {sites:x?}"));
   }
   Ok(AccountPings {
      read_store,
      store_field,
      release,
      location,
      mentions,
      global,
      records,
      tag,
      discrim,
      sites,
   })
}

/// The client's store reader, the most called of the functions shaped like it,
/// and the client field it reads.
fn read_store(ix: &Index<'_>) -> Found<(usize, usize)> {
   let heads = if ix.isa == (Isa::X86_64 { win64: true }) {
      ix.image.scan(WIN64_READER)
   } else {
      let client = ix.isa.arg(1).ok_or("no argument registers")?;
      ix.heads(READER_HEAD, |head| store_load(head, client).is_some())
         .iter()
         .map(|func| func.start)
         .collect()
   };
   heads
      .into_iter()
      .filter_map(|at| Some((ix.call_sites(at).len(), at, store_reader(ix, at)?)))
      .max()
      .map(|(_, at, field)| (at, field))
      .ok_or_else(|| "no client store reader".to_owned())
}

/// What most of the store reader's callers release its guard with, and the
/// `&Location` one of them reads it with.
fn release_of(ix: &Index<'_>, read_store: usize) -> Found<(usize, usize)> {
   let (Some(out), Some(location_reg)) = (ix.isa.arg(0), ix.isa.arg(2)) else {
      return Err("no argument registers".to_owned());
   };
   let mut location = None;
   let mut votes = std::collections::BTreeMap::<usize, usize>::new();
   let callers = ix
      .call_sites(read_store)
      .into_iter()
      .filter_map(|site| Some((site, ix.function(site)?)))
      .filter(|(_, func)| func.size() <= READER_SIZE)
      .take(READERS);
   for (site, func) in callers {
      let steps = func.steps();
      let Some(guard) = frame_arg(ix, &steps, site, out) else {
         continue;
      };
      let released = func
         .calls_at()
         .into_iter()
         .filter(|&(after, _)| after > site)
         .find(|&(after, _)| frame_arg(ix, &steps, after, out) == Some(guard));
      if let Some((_, release)) = released {
         *votes.entry(release).or_default() += 1;
      }
      location = location.or_else(|| {
         before(&steps, site).rev().take(8).find_map(|step| {
            match step.op {
               Op::Addr { reg, target } if reg == location_reg => Some(target),
               _ => None,
            }
         })
      });
   }
   let release = votes
      .into_iter()
      .max_by_key(|&(_, votes)| votes)
      .map(|(release, _)| release)
      .ok_or("no caller releases the store")?;
   Ok((release, location.ok_or("no caller hands read_store a location")?))
}

/// The mentions the Home badge adds to the requests it counts, the first
/// count it makes of the whole store besides those.
fn total_mentions(ix: &Index<'_>) -> Found<usize> {
   let pending = counts::pending_counts(ix)?;
   let badge = ix.func(counts::home_badge(ix, &pending)?.func)?;
   counts::store_calls(ix, &badge)?
      .into_iter()
      .find(|callee| ![pending.friend_requests, pending.message_requests].contains(callee))
      .ok_or_else(|| "the Home badge counts no mentions".to_owned())
}

/// `mov rax, [rdx]; mov rdx, [rax + field]; add rdx, 0x10; jmp read`.
const WIN64_READER: Pattern = Pattern::new("48 8B 02 48 8B 90 ?? ?? ?? ?? 48 83 C2 10 E9");

/// the client's store field loader, as the offset to the store's lock. Windows
/// leaves this reader without unwind data, so its opening is read directly.
fn store_reader(ix: &Index<'_>, at: usize) -> Option<usize> {
   if ix.isa == (Isa::X86_64 { win64: true }) {
      let code = ix.image.read(at, 18)?;
      return match *code {
         [0x48, 0x8B, 0x02, 0x48, 0x8B, 0x90, d0, d1, d2, d3, 0x48, 0x83, 0xC2, 0x10, 0xE9, ..] => {
            usize::try_from(u32::from_le_bytes([d0, d1, d2, d3])).ok()
         },
         _ => None,
      };
   }
   store_load(&ix.func(at).ok()?.steps(), ix.isa.arg(1)?)
}

fn store_load(steps: &[Step], client: Reg) -> Option<usize> {
   steps.windows(3).find_map(|window| {
      let (
         Op::Load {
            reg: object,
            base,
            offset: 0,
            size: 8,
         },
         Op::Load {
            reg: store,
            base: loaded,
            offset: field,
            size: 8,
         },
         Op::Offset {
            base: moved,
            offset: 0x10,
            ..
         },
      ) = (window[0].op, window[1].op, window[2].op)
      else {
         return None;
      };
      (base == client && loaded == object && moved == store)
         .then(|| usize::try_from(field).ok())
         .flatten()
   })
}

fn before(steps: &[Step], site: usize) -> impl DoubleEndedIterator<Item = &Step> {
   steps[..steps.partition_point(|step| step.at < site)].iter()
}

/// the stack slot whose address the call at `site` gets in `reg`.
fn frame_arg(ix: &Index<'_>, steps: &[Step], site: usize, reg: Reg) -> Option<isize> {
   if ix.isa == (Isa::X86_64 { win64: true }) {
      return before(steps, site).rev().take(8).find_map(|step| {
         match step.op {
            Op::Offset {
               reg: to,
               base: RBP,
               offset,
            } if to == reg => Some(offset),
            _ => None,
         }
      });
   }
   let at = steps.binary_search_by_key(&site, |step| step.at).ok()?;
   let mut slot = None;
   flow::walk(ix.isa, steps, |index, _, regs| {
      if index == at {
         slot = match regs[usize::from(reg)] {
            flow::Val::Stack(offset) => Some(offset),
            _ => None,
         };
      }
   });
   slot
}

/// The app global holding the account records, as the function looking it up
/// and the records' offset in it. The app state log walks the records it
/// collects through a function that looks the global up and offsets its
/// result before cloning them.
fn accounts_global(ix: &Index<'_>) -> Found<(usize, usize)> {
   let start = ix
      .literal(b"client app state queued")
      .one("client app state log")?;
   let mut level = vec![start.start];
   let mut seen = std::collections::HashSet::new();
   for depth in 0..GLOBAL_DEPTH {
      let mut next = Vec::new();
      for func in level {
         let Ok(func) = ix.func(func) else {
            continue;
         };
         if depth > 0 && func.size() > SMALL {
            continue;
         }
         for callee in func.calls() {
            if !seen.insert(callee) {
               continue;
            }
            if let Some(found) = ix.func(callee).ok().and_then(|callee| global_lookup(ix, &callee))
            {
               return Ok(found);
            }
            next.push(callee);
         }
      }
      level = next;
   }
   Err("the app state log reaches no account records".to_owned())
}

/// `call global; add rax, records; ... call clone` in a function making just
/// those two calls, where `global` adds a large offset to the app it gets.
fn global_lookup(ix: &Index<'_>, func: &Func<'_>) -> Option<(usize, usize)> {
   if func.size() > 0x80 {
      return None;
   }
   let steps = func.steps();
   let calls = steps
      .iter()
      .enumerate()
      .filter_map(|(at, step)| matches!(step.op, Op::Call(_)).then_some(at))
      .collect::<Vec<_>>();
   let &[first, _] = calls.as_slice() else {
      return None;
   };
   let Op::Call(global) = steps[first].op else {
      return None;
   };
   let records = steps[first + 1..].iter().take(3).find_map(|step| {
      match step.op {
         Op::Offset {
            reg: RAX,
            base: RAX,
            offset,
         } if offset > 0 && offset < 0x400 => usize::try_from(offset).ok(),
         _ => None,
      }
   })?;
   let arg = ix.isa.arg(0)?;
   let lookup = ix.func(global).ok()?;
   let looks_up = lookup.size() < 0x100
      && lookup.steps().iter().any(|step| {
         matches!(step.op, Op::Offset { reg, base, offset } if reg == arg && base == arg && offset >= 0x100)
      });
   looks_up.then_some((global, records))
}

/// How many instructions the account limit check spans.
const LIMIT_HEAD: usize = 24;
/// The most accounts Discord lets you sign in to at once.
const MOST_SIGNED_IN: u64 = 5;

/// The account limit check, `bool fn(notice: &mut Notice, accounts: usize)`.
///
/// Both the Manage Accounts modal and the sign-in window ask it before adding
/// an account. It returns whether `accounts` is under the limit, and otherwise
/// flags the notice and sets it to the "Sorry, you can only..." message:
///
/// ```text
/// cmp rdx, 5; jb under
/// mov byte [rcx + flag], 1
/// cmp qword [rcx], -3; ja set   ; drop a logged out name first
/// ...
/// mov qword [notice], -1
/// under: cmp rsi, 5; setb al
/// ```
pub fn account_limit(ix: &Index<'_>) -> Found<usize> {
   if !x86_desktop(ix) {
      return Err("the account limit is only decoded on Windows and Linux x86-64".to_owned());
   }
   let (Some(notice), Some(accounts)) = (ix.isa.arg(0), ix.isa.arg(1)) else {
      return Err("no argument registers".to_owned());
   };
   let found = ix.heads(LIMIT_HEAD, |head| limit_check(head, notice, accounts));
   let checks = found.iter().map(|func| func.start).collect::<Vec<_>>();
   match checks.as_slice() {
      &[check] => Ok(check),
      [] => Err("no account limit check".to_owned()),
      _ => Err(format!("account limit checks {checks:x?}")),
   }
}

fn limit_check(head: &[Step], notice: Reg, accounts: Reg) -> bool {
   let Some(at) = head.iter().position(|step| {
      matches!(step.op, Op::Cmp { reg, value: MOST_SIGNED_IN } if reg == accounts)
   }) else {
      return false;
   };
   let rest = &head[at + 1..];
   let flags = rest.iter().any(|step| {
      matches!(step.op, Op::Store { value: Value::Imm(1), base, size: 1, .. } if base == notice)
   });
   let replaces = rest.iter().any(|step| {
      matches!(step.op, Op::CmpMem { base, offset: 0, size: 8, value } if base == notice && value == u64::MAX - 2)
   });
   let sets = rest.iter().any(|step| {
      matches!(step.op, Op::Store { value: Value::Imm(u64::MAX), offset: 0, size: 8, .. })
   });
   let answers = rest
      .iter()
      .any(|step| matches!(step.op, Op::Cmp { value: MOST_SIGNED_IN, .. }));
   matches!(rest.first().map(|step| step.op), Some(Op::Branch(_)))
      && flags
      && replaces
      && sets
      && answers
}

/// How many instructions the overflow split spans before its truncate.
const OVERFLOW_HEAD: usize = 24;
/// The size of a saved account in the list written to `accounts.json`.
const SAVED_ACCOUNT: u64 = 0x68;

/// The overflow split, `Vec<Saved> fn(out: &mut Vec<Saved>, saved: &mut
/// Vec<Saved>)`.
///
/// Saving the signed-in accounts splits off everything past the fifth, and the
/// caller deletes those accounts' saved sign-ins:
///
/// ```text
/// mov rbx, [rdx + 0x10]; cmp rbx, 5; jbe empty
/// sub rbx, 5
/// (allocate rbx accounts of 0x68 bytes)
/// mov qword [rdx + 0x10], 5
/// (copy the tail into out)
/// ```
pub fn account_overflow(ix: &Index<'_>) -> Found<usize> {
   if !x86_desktop(ix) {
      return Err("the account overflow is only decoded on Windows and Linux x86-64".to_owned());
   }
   let Some(saved) = ix.isa.arg(1) else {
      return Err("no argument registers".to_owned());
   };
   let found = ix.heads(OVERFLOW_HEAD, |head| overflow_split(head, saved, ix.isa.arg(4)));
   let splits = found.iter().map(|func| func.start).collect::<Vec<_>>();
   match splits.as_slice() {
      &[split] => Ok(split),
      [] => Err("no account overflow split".to_owned()),
      _ => Err(format!("account overflow splits {splits:x?}")),
   }
}

fn overflow_split(head: &[Step], saved: Reg, size_arg: Option<Reg>) -> bool {
   let Some(at) = head.windows(3).position(|steps| {
      matches!(
         (steps[0].op, steps[1].op, steps[2].op),
         (Op::Load { reg, base, offset: 16, size: 8 }, Op::Cmp { reg: cmp, value: MOST_SIGNED_IN }, Op::Branch(_))
            if base == saved && cmp == reg
      )
   }) else {
      return false;
   };
   let rest = &head[at + 3..];
   // the allocator's fifth argument is on the stack on Windows and in r8 on Linux.
   let sized = rest.iter().any(|step| match (size_arg, step.op) {
      (None, Op::Store { value: Value::Imm(SAVED_ACCOUNT), .. }) => true,
      (Some(arg), Op::Imm { reg, value: SAVED_ACCOUNT }) => reg == arg,
      _ => false,
   });
   let truncates = rest.iter().any(|step| {
      matches!(step.op, Op::Store { value: Value::Imm(MOST_SIGNED_IN), offset: 16, size: 8, .. })
   });
   sized && truncates
}

/// The discriminator helper and the account's discriminator field: `cmp qword
/// [account + field], -1`, then a test of the text against `"0"`.
fn tag_helper(ix: &Index<'_>) -> Found<(usize, usize)> {
   let account = ix.isa.arg(1).ok_or("no argument registers")?;
   let helpers = ix
      .heads(TAG_HEAD, |head| tag_field(head, account).is_some())
      .iter()
      .filter(|func| func.size() <= TAG_SIZE)
      .filter_map(|func| Some((func.start, tag_field(&func.steps(), account)?)))
      .collect::<Vec<_>>();
   match helpers.as_slice() {
      &[helper] => Ok(helper),
      _ => Err(format!("discriminator helpers {helpers:x?}")),
   }
}

fn tag_field(steps: &[Step], account: Reg) -> Option<usize> {
   let field = steps.iter().find_map(|step| {
      match step.op {
         Op::CmpMem {
            base,
            offset,
            size: 8,
            value: u64::MAX,
         } if base == account => usize::try_from(offset).ok(),
         _ => None,
      }
   })?;
   let zero = steps
      .iter()
      .any(|step| matches!(step.op, Op::CmpMem { offset: 0, size: 1, value: 0x30, .. }));
   let loads = |offset: usize| {
      steps.iter().any(|step| {
         matches!(step.op, Op::Load { base, offset: at, size: 8, .. }
            if base == account && usize::try_from(at) == Ok(offset))
      })
   };
   (zero && loads(field + 8) && loads(field + 16)).then_some(field)
}
