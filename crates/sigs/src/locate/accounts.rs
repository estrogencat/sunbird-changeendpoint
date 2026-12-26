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
      Funcs,
      Index,
      Isa,
      Op,
      Reg,
      Step,
      Value,
      flow,
   },
   locate::{
      counts,
      rail,
   },
};

fn x86_desktop(ix: &Index<'_>) -> bool {
   ix.isa == (Isa::X86_64 { win64: true })
      || (ix.isa == (Isa::X86_64 { win64: false })
         && ix.image.format == phoenix_hook::image::Format::Elf)
}

/// How many bytes an account record took before builds that copy the
/// records with their size in an `imul`.
pub const RECORD_SIZE: usize = 0x30;
/// Where a record keeps the account's user id.
pub const RECORD_USER: usize = 0x18;
/// Where a record keeps the account's client, which the store reader takes a
/// pointer to.
pub const RECORD_CLIENT: usize = 0x20;
/// Where a record keeps the account number Phoenix logs, its last word.
#[must_use]
pub const fn record_index(size: usize) -> usize {
   size - 8
}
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
   /// How many bytes each record takes.
   #[serde(default = "record_size")]
   pub record_size: usize,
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
   let (global, records, record_size) = accounts_global(ix)?;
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
      record_size,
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
fn accounts_global(ix: &Index<'_>) -> Found<(usize, usize, usize)> {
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
fn global_lookup(ix: &Index<'_>, func: &Func<'_>) -> Option<(usize, usize, usize)> {
   if func.size() > 0x80 {
      return None;
   }
   let steps = func.steps();
   let calls = steps
      .iter()
      .enumerate()
      .filter_map(|(at, step)| matches!(step.op, Op::Call(_)).then_some(at))
      .collect::<Vec<_>>();
   let &[first, second] = calls.as_slice() else {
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
   // 2.0.101652 looks it up by type in the app's globals, a larger function.
   let looks_up = lookup.size() < 0x200
      && lookup.steps().iter().any(|step| {
         matches!(step.op, Op::Offset { reg, base, offset } if reg == arg && base == arg && offset >= 0x100)
      });
   let Op::Call(clone) = steps[second].op else {
      return None;
   };
   looks_up.then(|| (global, records, clone_size(ix, clone).unwrap_or(RECORD_SIZE)))
}

const fn record_size() -> usize {
   RECORD_SIZE
}

/// The element size the `Vec` clone at `clone` multiplies its length by:
/// `imul r64, r/m64, imm8` near its start.
fn clone_size(ix: &Index<'_>, clone: usize) -> Option<usize> {
   let code = ix.image.read(clone, 0x80)?;
   (0..code.len().saturating_sub(3)).find_map(|at| {
      let [rex, 0x6B, modrm, ..] = code[at..] else {
         return None;
      };
      if rex & 0xF8 != 0x48 {
         return None;
      }
      let (mode, rm) = (modrm >> 6, modrm & 7);
      let sib = usize::from(mode != 3 && rm == 4);
      let disp = match mode {
         1 => 1,
         2 => 4,
         0 if rm == 5 => 4,
         _ => 0,
      };
      let size = usize::from(*code.get(at + 3 + sib + disp)?);
      (size.is_multiple_of(8) && (RECORD_SIZE..=0x80).contains(&size)).then_some(size)
   })
}

/// How many instructions the account limit check spans.
const LIMIT_HEAD: usize = 24;
/// The most accounts Discord lets you sign in to at once, where saving them
/// doesn't say.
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
   let most = overflow(ix).map_or(MOST_SIGNED_IN, |(_, most)| most);
   let found = ix.heads(LIMIT_HEAD, |head| limit_check(head, notice, accounts, most));
   let checks = found.iter().map(|func| func.start).collect::<Vec<_>>();
   match checks.as_slice() {
      &[check] => Ok(check),
      [] => Err("no account limit check".to_owned()),
      _ => Err(format!("account limit checks {checks:x?}")),
   }
}

fn limit_check(head: &[Step], notice: Reg, accounts: Reg, most: u64) -> bool {
   let Some(at) = head.iter().position(|step| {
      matches!(step.op, Op::Cmp { reg, value } if reg == accounts && value == most)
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
      .any(|step| matches!(step.op, Op::Cmp { value, .. } if value == most));
   matches!(rest.first().map(|step| step.op), Some(Op::Branch(_)))
      && flags
      && replaces
      && sets
      && answers
}

/// How many instructions the overflow split spans before its truncate.
const OVERFLOW_HEAD: usize = 24;
/// What Discord logs as it saves an account it signed in to, but can't read
/// the ones it saved before.
const REMEMBER_LOG: &[u8] = b"saved accounts unreadable, not remembering";

/// The overflow split, `Vec<Saved> fn(out: &mut Vec<Saved>, saved: &mut
/// Vec<Saved>)`.
///
/// Saving the signed-in accounts splits off everything past the fifth, and the
/// caller deletes those accounts' saved sign-ins:
///
/// ```text
/// mov rbx, [rdx + 0x10]; cmp rbx, 5; jbe empty
/// sub rbx, 5
/// (allocate rbx accounts)
/// mov qword [rdx + 0x10], 5
/// (copy the tail into out)
/// ```
///
/// It is the one split the function that saves them calls, whatever the most
/// accounts are and however large each is.
pub fn account_overflow(ix: &Index<'_>) -> Found<usize> {
   overflow(ix).map(|(split, _)| split)
}

/// [`account_overflow`] and the most accounts it leaves.
fn overflow(ix: &Index<'_>) -> Found<(usize, u64)> {
   if !x86_desktop(ix) {
      return Err("the account overflow is only decoded on Windows and Linux x86-64".to_owned());
   }
   let saved = ix.isa.arg(1).ok_or("no argument registers")?;
   let save = ix.literal(REMEMBER_LOG).one("what saves the signed-in accounts")?;
   let mut callees = ix.func(save.start)?.calls();
   callees.sort_unstable();
   callees.dedup();
   let found = callees
      .into_iter()
      .filter_map(|callee| {
         let steps = ix.func(callee).ok()?.steps();
         Some((callee, split_at(&steps[..steps.len().min(OVERFLOW_HEAD)], saved)?))
      })
      .collect::<Vec<_>>();
   match found.as_slice() {
      &[split] => Ok(split),
      [] => Err("no account overflow split".to_owned()),
      _ => Err(format!("account overflow splits {found:x?}")),
   }
}

/// How many of a `Vec`'s entries a split leaves in it: the number its length is
/// compared with, and set to.
fn split_at(head: &[Step], vec: Reg) -> Option<u64> {
   let (at, most) = head.windows(3).enumerate().find_map(|(at, steps)| {
      match (steps[0].op, steps[1].op, steps[2].op) {
         (
            Op::Load { reg, base, offset: 16, size: 8 },
            Op::Cmp { reg: compared, value },
            Op::Branch(_),
         ) if base == vec && compared == reg => Some((at, value)),
         _ => None,
      }
   })?;
   head[at + 3..]
      .iter()
      .any(|step| {
         matches!(step.op, Op::Store { value: Value::Imm(left), offset: 16, size: 8, .. }
            if left == most && most > 0)
      })
      .then_some(most)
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

/// The app's type name, which updating it names.
const APP_TYPE: &[u8] = b"discord_desktop::app::DiscordApp";
const APP_SOURCE: &str = "discord-desktop/src/app.rs";
const NAV_SOURCE: &str = "nav/workspace_nav.rs";
/// 2.0.101989 dropped the `-pre`.
const VIEW_SOURCES: [&str; 2] = ["gpui-pre/src/view.rs", "vendor/gpui/src/view.rs"];
/// How far into the switch it reads its event.
const SWITCH_HEAD: usize = 24;
/// How far into a select it reads the app out of its context.
const SELECT_HEAD: usize = 16;
/// How many steps before its call opening a server sets its kind.
const KIND_REACH: usize = 4;
/// The kind of place that is a server.
const GUILD_KIND: u64 = 1;

/// The app's render and the switch the account switcher's event reaches, and
/// the workspace's selects and the place they open.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct AppSwitch {
   /// `fn(out, &mut DiscordApp, &mut Window, &mut Context<DiscordApp>) -> out`.
   pub render:         usize,
   /// `fn(&mut DiscordApp, &Event, &mut Window, &mut Context<DiscordApp>)`,
   /// switching on `{1u8, source: u8, _, user: u64}`.
   pub switch:         usize,
   /// `fn(&mut Workspace, guild: u64, &mut Context<Workspace>)`.
   pub select_guild:   usize,
   /// `fn(&mut Workspace, channel: u64, &mut Context<Workspace>)`.
   pub select_channel: usize,
   /// `fn(&mut Workspace, kind: u64, id: u64, bool, &mut Context<Workspace>)`,
   /// which every select and a switch's restore open a place through.
   pub open:           usize,
   /// Whether the switch is the listener closure itself, `fn(&mut self,
   /// &mut DiscordApp, emitter, &Event, &mut Window, &mut Context)`, as on
   /// Linux, where neither the closure nor the emitter is read.
   #[serde(default)]
   pub closure:        bool,
}

/// [`AppSwitch`].
///
/// GPUI renders a view through a closure naming the view's
/// type and a `view.rs` panic, whose `call_once` (the fourth word of its
/// vtable) calls the view's render. The switch reads its event's tag, source
/// byte and user id first thing. Both selects read the app out of their
/// context first, and the server's hands its kind to what it opens.
pub fn app_switch(ix: &Index<'_>) -> Found<AppSwitch> {
   if !x86_desktop(ix) {
      return Err("the app's switch is only decoded on Windows and Linux x86-64".to_owned());
   }
   let kind = ix.isa.arg(1).ok_or("no register for the kind")?;
   let context = ix.isa.arg(2).ok_or("no register for the context")?;
   let app = ix.source(APP_SOURCE);
   let render = view_render(ix, APP_TYPE, &app)?;
   let reads = |head: &[Step], base: Reg, offset: isize, size: u8| {
      head.iter().any(|step| {
         matches!(step.op, Op::Load { base: from, offset: at, size: bytes, .. }
            if from == base && at == offset && bytes == size)
      })
   };
   let event = ix.isa.arg(1).ok_or("no register for the event")?;
   let plain = app
      .iter()
      .filter(|func| {
         let head = func.head(SWITCH_HEAD);
         reads(&head, event, 0, 1) && reads(&head, event, 1, 1) && reads(&head, event, 8, 8)
      })
      .map(|func| func.start)
      .collect::<Vec<usize>>();
   let (switch, closure) = if plain.is_empty() {
      // the closure form puts itself and the emitter around the app, reads
      // the event's tag first and its user only further in, on the way to
      // the account switch.
      let event = ix.isa.arg(3).ok_or("no register for the event")?;
      let accounts = crate::locate::sunbird::account_switch(ix.image)?;
      let closures = app
         .iter()
         .filter(|func| reads(&func.head(SWITCH_HEAD), event, 0, 1))
         .filter(|func| func.calls().contains(&accounts))
         .map(|func| func.start)
         .collect::<Vec<usize>>();
      (crate::one("the app's switch", &closures)?, true)
   } else {
      (crate::one("the app's switch", &plain)?, false)
   };
   let nav = ix.source(NAV_SOURCE);
   let selects = nav
      .iter()
      .filter(|func| reads(&func.head(SELECT_HEAD), context, 0, 8))
      .collect::<Vec<&Func<'_>>>();
   let opens = |func: &Func<'_>| {
      let steps = func.steps();
      steps.iter().enumerate().find_map(|(at, step)| {
         if !matches!(step.op, Op::Imm { reg, value: GUILD_KIND } if reg == kind) {
            return None;
         }
         steps[at + 1..].iter().take(KIND_REACH).find_map(|step| {
            match step.op {
               Op::Call(target) => Some(target),
               _ => None,
            }
         })
      })
   };
   let guilds = selects
      .iter()
      .filter_map(|func| Some((func.start, opens(func)?)))
      .collect::<Vec<(usize, usize)>>();
   let (select_guild, open) = crate::one("the workspace's server select", &guilds)?;
   let channels = selects
      .iter()
      .map(|func| func.start)
      .filter(|&start| start != select_guild)
      .collect::<Vec<usize>>();
   let select_channel = crate::one("the workspace's channel select", &channels)?;
   Ok(AppSwitch { render, switch, select_guild, select_channel, open, closure })
}

/// The render of the view named `type_name`, among `source`'s functions.
fn view_render(ix: &Index<'_>, type_name: &[u8], source: &Funcs<'_>) -> Found<usize> {
   let width = ix.image.pointer_width;
   let views = VIEW_SOURCES.map(|file| ix.source(file));
   let mut renders = ix
      .literal(type_name)
      .iter()
      .filter(|func| views.iter().flat_map(Funcs::iter).any(|view| view.start == func.start))
      .flat_map(Func::loads)
      .filter_map(|table| ix.image.read_usize(table + 3 * width))
      .filter_map(|call| ix.func(rail::through_thunk(ix, jump_target(ix, call))).ok())
      .flat_map(|call| call.calls())
      .filter(|&callee| source.iter().any(|func| func.start == callee))
      .collect::<Vec<usize>>();
   renders.sort_unstable();
   renders.dedup();
   crate::one("the app's render", &renders)
}

/// Where the `jmp rel32` at `at` leads, or `at` itself. Vtables point at
/// such thunks outside any function.
fn jump_target(ix: &Index<'_>, at: usize) -> usize {
   match ix.image.read(at, 5) {
      Some(&[0xE9, a, b, c, d]) => {
         let rel = i32::from_le_bytes([a, b, c, d]) as isize;
         (at + 5).wrapping_add_signed(rel)
      },
      _ => at,
   }
}
