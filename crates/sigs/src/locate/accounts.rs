//! Each signed-in account's mention count and the account switcher's rows,
//! which `phoenix.ui.showAccountPings` builds on.
//!
//! Every signed-in account runs its own client. Phoenix keeps them in an app
//! global as 48-byte records holding the user id, the client and the account
//! number, and its debug commands read an account's store through a pointer to
//! the client: `total_mentions` hands the store to the count the app badge
//! uses.
//!
//! Every list of accounts in the switcher formats an account's
//! `#discriminator` with one helper, called once per row.

use crate::{
   Found,
   index::{
      Func,
      Index,
      Isa,
      Op,
      Reg,
      Step,
   },
};

/// How many bytes an account record takes in the app global's `Vec`.
pub const RECORD_SIZE: usize = 0x30;
/// Where a record keeps the account's user id.
pub const RECORD_USER: usize = 0x18;
/// Where a record keeps the account's client, which the debug commands take a
/// pointer to.
pub const RECORD_CLIENT: usize = 0x20;
/// Where a record keeps the account number Phoenix logs.
pub const RECORD_INDEX: usize = 0x28;
/// Where a switcher row's account keeps its key, the account number or user id
/// its card is named after.
pub const ACCOUNT_KEY: usize = 0x60;

const COMMAND: &[u8] = b"total_mentions";
/// The stack slots `rbp` addresses in Win64 frames.
const RBP: Reg = 5;
const RAX: Reg = 0;
/// Calls between the app state log and the global holding the records.
const GLOBAL_DEPTH: usize = 3;
/// Functions this small or smaller are walked on the way to the global.
const SMALL: usize = 0x200;

#[derive(Clone, Debug)]
pub struct AccountPings {
   /// `fn(out: &mut Guard, client: &Client, location: &Location)`, which
   /// read-locks the client's store. Its guard's first word points `0x10`
   /// bytes before the store.
   pub read_store:  usize,
   /// Where the client keeps the store's lock.
   pub store_field: usize,
   /// `fn(&mut Guard)`.
   pub release:     usize,
   /// The `&Location` the command hands `read_store`.
   pub location:    usize,
   /// `u32 fn(&Store, except: Option<ChannelId>)`, the option as a tag and an
   /// id.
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
   if ix.isa != (Isa::X86_64 { win64: true }) {
      return Err("account pings are only decoded on Windows".to_owned());
   }
   let poll = command_poll(ix)?;
   let steps = poll.steps();
   let calls = poll.calls_at();
   let (read_at, read_site, read_store, store_field) = calls
      .iter()
      .enumerate()
      .find_map(|(at, &(site, callee))| {
         store_reader(ix, callee).map(|field| (at, site, callee, field))
      })
      .ok_or("total_mentions never reads a store")?;
   let (Some(out), Some(location_reg)) = (ix.isa.arg(0), ix.isa.arg(2)) else {
      return Err("no argument registers".to_owned());
   };
   let location = before(&steps, read_site)
      .rev()
      .find_map(|step| {
         match step.op {
            Op::Addr { reg, target } if reg == location_reg => Some(target),
            _ => None,
         }
      })
      .ok_or("total_mentions hands read_store no location")?;
   let guard =
      frame_arg(&steps, read_site, out).ok_or("read_store's guard is not on the stack")?;
   let &(_, mentions) = calls.get(read_at + 1).ok_or("total_mentions counts nothing")?;
   let release = calls
      .get(read_at + 2..)
      .unwrap_or_default()
      .iter()
      .find(|&&(site, _)| frame_arg(&steps, site, out) == Some(guard))
      .map(|&(_, callee)| callee)
      .ok_or("total_mentions never releases its store")?;
   let (global, records) = accounts_global(ix)?;
   let list = ix
      .literal(b"account-card:")
      .and(&ix.literal(b"account-avatar-"))
      .one("manage accounts list")?;
   let (tag, discrim) = list
      .calls()
      .into_iter()
      .find_map(|callee| tag_helper(ix, callee).map(|field| (callee, field)))
      .ok_or("the manage accounts list formats no discriminator")?;
   let sites = ix
      .call_sites(tag)
      .into_iter()
      .map(|site| (site, (list.start..list.end).contains(&site)))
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

/// The `total_mentions` debug command's future: its table entry is the name's
/// pointer and length then a function boxing the future, whose vtable's fourth
/// word polls it. Phoenix builds two tables of the same commands.
fn command_poll<'ix>(ix: &'ix Index<'_>) -> Found<Func<'ix>> {
   let len = u64::try_from(COMMAND.len()).map_err(|err| err.to_string())?;
   let builders = ix
      .text(COMMAND)
      .into_iter()
      .flat_map(|name| {
         let mut entry = u64::try_from(name).unwrap_or(0).to_le_bytes().to_vec();
         entry.extend(len.to_le_bytes());
         ix.text(&entry)
      })
      .filter_map(|entry| ix.image.read_usize(entry + 16))
      .collect::<Vec<_>>();
   builders
      .iter()
      .filter_map(|&builder| ix.func(builder).ok())
      .find_map(|builder| future_poll(ix, &builder))
      .ok_or_else(|| format!("total_mentions boxes no future in {builders:x?}"))
}

/// The poll of the future `builder` boxes, from the vtable it loads last.
fn future_poll<'ix>(ix: &'ix Index<'_>, builder: &Func<'_>) -> Option<Func<'ix>> {
   builder
      .steps()
      .iter()
      .rev()
      .find_map(|step| {
         let Op::Addr { target, .. } = step.op else {
            return None;
         };
         let size = ix.image.read_usize(target + 8)?;
         let align = ix.image.read_usize(target + 16)?;
         let poll = ix.image.read_usize(target + 24)?;
         (size > 0 && size < 0x1000 && align.is_power_of_two() && align <= 16)
            .then(|| ix.func(poll).ok())
            .flatten()
      })
}

/// `mov rax, [rdx]; mov rdx, [rax + field]; add rdx, 0x10; jmp`, the client's
/// store read, as the field. It has no unwind entry, so its bytes are read.
fn store_reader(ix: &Index<'_>, at: usize) -> Option<usize> {
   let code = ix.image.read(at, 18)?;
   match *code {
      [0x48, 0x8B, 0x02, 0x48, 0x8B, 0x90, d0, d1, d2, d3, 0x48, 0x83, 0xC2, 0x10, 0xE9, ..] => {
         usize::try_from(u32::from_le_bytes([d0, d1, d2, d3])).ok()
      },
      _ => None,
   }
}

fn before(steps: &[Step], site: usize) -> impl DoubleEndedIterator<Item = &Step> {
   steps[..steps.partition_point(|step| step.at < site)].iter()
}

/// The `rbp` slot whose address the call at `site` gets in `reg`.
fn frame_arg(steps: &[Step], site: usize, reg: Reg) -> Option<isize> {
   before(steps, site).rev().take(8).find_map(|step| {
      match step.op {
         Op::Offset {
            reg: to,
            base: RBP,
            offset,
         } if to == reg => Some(offset),
         _ => None,
      }
   })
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

/// The discriminator helper: `cmp qword [account + field], -1`, then a test of
/// the text against `"0"`, as the field.
fn tag_helper(ix: &Index<'_>, callee: usize) -> Option<usize> {
   let func = ix.func(callee).ok()?;
   if func.size() > 0x100 {
      return None;
   }
   let account = ix.isa.arg(1)?;
   let steps = func.steps();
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
