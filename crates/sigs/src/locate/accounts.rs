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
//!
//! Adding an account first asks one check whether fewer than five are signed
//! in, and saving them drops every account past the fifth.
//! `phoenix.ui.liftAccountLimit` turns both off.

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
   if !x86_desktop(ix) {
      return Err("account pings are only decoded on Windows and Linux x86-64".to_owned());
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
      .ok_or_else(|| {
         format!(
            "total_mentions store reader not found among {:x?}",
            calls.iter().map(|&(site, callee)| (site, callee)).collect::<Vec<_>>()
         )
      })?;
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
   let guard = frame_arg(ix, &steps, read_site, out)
      .ok_or("read_store's guard is not on the stack")?;
   let &(_, mentions) = calls.get(read_at + 1).ok_or("total_mentions counts nothing")?;
   let release = calls
      .get(read_at + 2..)
      .unwrap_or_default()
      .iter()
      .find(|&&(site, _)| frame_arg(ix, &steps, site, out) == Some(guard))
      .map(|&(_, callee)| callee)
      .ok_or("total_mentions never releases its store")?;
   let (global, records) = accounts_global(ix)?;
   let (list, shared) = match ix
      .literal(b"account-card:")
      .and(&ix.literal(b"account-avatar-"))
      .one("manage accounts list")
   {
      Ok(list) => (list, false),
      Err(err) => (switcher_rows(ix).ok_or(err)?, true),
   };
   let (tag, discrim) = list
      .calls()
      .into_iter()
      .find_map(|callee| tag_helper(ix, callee).map(|field| (callee, field)))
      .ok_or("the manage accounts list formats no discriminator")?;
   let sites = ix
      .call_sites(tag)
      .into_iter()
      .map(|site| (site, shared || (list.start..list.end).contains(&site)))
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
   let client = ix.isa.arg(1)?;
   let steps = ix.func(at).ok()?.steps();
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
   let found = ix.heads(OVERFLOW_HEAD, |head| overflow_split(head, saved));
   let splits = found.iter().map(|func| func.start).collect::<Vec<_>>();
   match splits.as_slice() {
      &[split] => Ok(split),
      [] => Err("no account overflow split".to_owned()),
      _ => Err(format!("account overflow splits {splits:x?}")),
   }
}

fn overflow_split(head: &[Step], saved: Reg) -> bool {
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
   let sized = rest
      .iter()
      .any(|step| matches!(step.op, Op::Store { value: Value::Imm(SAVED_ACCOUNT), .. }));
   let truncates = rest.iter().any(|step| {
      matches!(step.op, Op::Store { value: Value::Imm(MOST_SIGNED_IN), offset: 16, size: 8, .. })
   });
   sized && truncates
}

/// The discriminator helper: `cmp qword [account + field], -1`, then a test of
/// the text against `"0"`, as the field.
/// The switcher's row, where builds without the manage accounts list (2383)
/// format the tag: a few small wrappers below the menu naming Manage
/// Accounts. The account picker draws its rows through the same builder.
fn switcher_rows<'ix>(ix: &'ix Index<'_>) -> Option<Func<'ix>> {
   const DEPTH: usize = 4;
   const WRAPPER: usize = 0x800;
   let menu = ix
      .literal(b"SWITCH_ACCOUNTS_MANAGE_ACCOUNTS")
      .and(&ix.literal(b"manage-accounts"))
      .one("account switch menu")
      .ok()?;
   let mut level = vec![menu];
   for _ in 0..DEPTH {
      let mut next = Vec::new();
      for func in &level {
         let calls = func.calls();
         if calls.iter().any(|&callee| tag_helper(ix, callee).is_some()) {
            return Some(*func);
         }
         next.extend(
            calls
               .into_iter()
               .filter_map(|callee| ix.func(callee).ok())
               .filter(|callee| callee.size() <= WRAPPER),
         );
      }
      level = next;
   }
   None
}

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
