//! Other signed-in accounts' servers after the server list's last entry.
//!
//! Desktop keeps every signed-in account syncing into its own cache, so each
//! other account's servers, folders and unread state come from its cache, read
//! off the UI thread, and their icons from that account's server.

use std::{
   collections::{
      BTreeMap,
      BTreeSet,
   },
   ffi::c_void,
   path::Path,
   ptr,
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicU64,
         AtomicUsize,
         Ordering,
      },
   },
   time::{
      Duration,
      Instant,
   },
};

use phoenix_runtime::store::Cell;
use phoenix_sigs::locate::scroll::MouseMove;
use phoenix_themes::Color;

use crate::{
   gpui::{
      self,
      RawAnyElement,
      RawDiv,
      RcFnVtbl,
      gpui_px,
      h_row,
      push_any,
      push_div,
      raw_div,
      str_to_any,
      style_div,
      v_stack,
   },
   mana_theme::{
      color_to_hsla,
      sunbird_palette,
   },
   modal,
   servers,
};

const REREAD: Duration = Duration::from_secs(5);
const ICON_PX: f32 = 48.0;
/// Discord's server icons are squares with this much rounding.
const ICON_RADIUS: f32 = 16.0;
/// A closed folder's servers, two by two.
const MINI_PX: f32 = 18.0;
const MINI_GAP: f32 = 4.0;
const MINI_ROW_PX: f32 = MINI_PX.mul_add(2.0, MINI_GAP);
/// An open folder's servers, under its header.
const FOLDER_GAP: f32 = 8.0;
/// How far the icons sit from the rail's left edge before a move measures it.
const RAIL_INSET: f32 = 12.0;
/// The gap the server list's column puts between the tiles, and the divider
/// before each account's.
const SECTION_GAP: f32 = 8.0;
const DIVIDER_PX: f32 = 2.0;
const PILL_WIDTH: f32 = 4.0;
const PILL_PX: f32 = 8.0;
const BADGE_PX: f32 = 16.0;
const BADGE_RING: f32 = 3.0;
/// Discord's red for ping counts, darker than the theme's danger color.
const PING_RED: Color = Color::rgb(0xDA, 0x37, 0x3C);
const MENU_WIDTH: f32 = 188.0;
const MENU_ROW_PX: f32 = 32.0;
const TIP_GAP: f32 = 12.0;
const DISCORD_CDN: &str = "https://cdn.discordapp.com";
/// `AlignItems::Center`, and `JustifyContent::Center`.
const CENTER: u8 = 4;
const CURSOR_POINTING_HAND: u8 = 5;
const POSITION_ABSOLUTE: u8 = 1;
const FOLDER_SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\"><path \
                          fill=\"#ffffff\" d=\"M2 6.5A2.5 2.5 0 0 1 4.5 4h4.3a2 2 0 0 1 1.4.6L12 \
                          6.4h7.5A2.5 2.5 0 0 1 22 8.9v8.6a2.5 2.5 0 0 1-2.5 2.5h-15A2.5 2.5 0 0 \
                          1 2 17.5Z\"/></svg>";
/// Discord's server badge in a tooltip, and the widest a tooltip grows before
/// its name wraps.
const TIP_BADGE_PX: f32 = 18.0;
const TIP_MAX_PX: f32 = 196.0;
const TIP_FONT_PX: f32 = 16.0;
const TIP_LINE_PX: f32 = 20.0;

#[derive(PartialEq, Eq)]
struct Server {
   id:       u64,
   name:     String,
   icon:     Option<String>,
   unread:   bool,
   mentions: u32,
   muted:    bool,
   badge:    Option<Badge>,
}

/// The mark Discord's tooltip puts before a server's name: the kind its badge
/// drawer takes, verified 1, partnered 2, discoverable 3 and community 4.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Badge {
   kind:    u8,
   boosted: bool,
}

/// `fn(out, kind: u8, size: f32, boosted: bool, cx: &mut App) -> out`.
type BadgeFn = unsafe extern "C" fn(*mut RawAnyElement, usize, f32, usize, *mut c_void) -> *mut RawAnyElement;
static BADGE: OnceLock<BadgeFn> = OnceLock::new();

#[derive(PartialEq, Eq)]
enum Entry {
   Server(Server),
   Folder {
      key:     u64,
      name:    Option<String>,
      color:   Option<u32>,
      servers: Vec<Server>,
   },
}

#[derive(PartialEq, Eq)]
struct Account {
   user:    u64,
   name:    String,
   entries: Vec<Entry>,
}

struct Known {
   at:       Option<Instant>,
   reading:  bool,
   accounts: Vec<Account>,
   /// The servers of the account on screen, which open there without a switch.
   front:    BTreeSet<u64>,
   owners:   BTreeMap<u64, u64>,
}

static KNOWN: Mutex<Known> = Mutex::new(Known {
   at:       None,
   reading:  false,
   accounts: Vec::new(),
   front:    BTreeSet::new(),
   owners:   BTreeMap::new(),
});
/// The account last switched to, 0 before any switch.
static FRONT: AtomicU64 = AtomicU64::new(0);
/// The tile a press landed on, by the index its listeners carry, which opens
/// when the button comes up over it as Discord's own do, or 0.
static ARMED: AtomicUsize = AtomicUsize::new(0);
/// Whether the tiles hear the button come up, else they open on the press.
static RELEASES: AtomicBool = AtomicBool::new(false);
/// The folders opened in place, by key.
static OPEN: Mutex<BTreeSet<u64>> = Mutex::new(BTreeSet::new());
/// What each tile drawn last opens and its tooltip, by the index its press
/// carries.
static TILES: Mutex<Vec<(Target, Tip)>> = Mutex::new(Vec::new());
/// The tile under the pointer and its bounds, and the rail's edge, measured by
/// the tiles' mouse-move listeners.
static HOVER: Mutex<Hover> = Mutex::new(Hover {
   tile:  None,
   inset: None,
});
static MOVES: OnceLock<MouseMove> = OnceLock::new();

struct Hover {
   tile:  Option<(usize, [f32; 4])>,
   inset: Option<f32>,
}

#[derive(Clone)]
struct Tip {
   label: String,
   badge: Option<Badge>,
   muted: bool,
}
static MENU: Mutex<Option<Menu>> = Mutex::new(None);

#[derive(Clone, Copy)]
enum Target {
   Server { user: u64, guild: u64 },
   Folder(u64),
}

struct Menu {
   at:    (f32, f32),
   items: Vec<(String, Action)>,
}

#[derive(Clone, Copy)]
enum Action {
   /// Opens the server with `user`, or where it is without a switch.
   Open { user: Option<u64>, guild: u64 },
   Copy(u64),
   Folder(u64),
}

/// Finds the mouse-move listeners that show the tooltips.
pub fn install(ix: &crate::located::LazyIndex<'_>) {
   match crate::located::get("scroll::mouse_move", || {
      phoenix_sigs::locate::scroll::mouse_move(ix)
   }) {
      Ok(moves) => {
         let _ = MOVES.set(moves);
      },
      Err(err) => log::warn!("account servers: {err}, servers have no tooltips"),
   }
   let badge = crate::located::GUILD_BADGE
      .get(ix)
      .and_then(|at| crate::sret_wrap(at).map_err(str::to_owned));
   match badge {
      // SAFETY: the locator found the badge drawer, of `BadgeFn`'s signature
      // with the return slot first.
      Ok(at) => {
         let _ = BADGE.set(unsafe { std::mem::transmute::<usize, BadgeFn>(at) });
      },
      Err(err) => log::warn!("account servers: {err}, tooltips have no badges"),
   }
}

/// Notes the account switched to, so its servers leave the list. An unknown
/// one is read from Discord's own record of the switch.
pub fn switched(user: Option<u64>) {
   let user = user.unwrap_or(0);
   if FRONT.swap(user, Ordering::AcqRel) != user || user == 0 {
      KNOWN.lock().unwrap_or_else(PoisonError::into_inner).at = None;
      crate::server_list::invalidate();
   }
}

/// The first other signed-in account whose server `guild` is.
pub fn owner(guild: u64) -> Option<u64> {
   KNOWN
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .owners
      .get(&guild)
      .copied()
}

/// Whether any other account has servers to draw, reading them again when
/// they are old.
pub fn any() -> bool {
   refresh();
   KNOWN
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .accounts
      .iter()
      .any(|account| !account.entries.is_empty())
}

/// How tall the other accounts' servers stand as [`push`] draws them, and
/// where each tile with a ping starts, or `None` with no pings.
pub fn pinged() -> Option<(f32, Vec<f32>)> {
   let known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
   let open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
   let (mut height, mut pinged) = (0.0, Vec::new());
   let mut place = |px: f32| {
      if height > 0.0 {
         height += SECTION_GAP;
      }
      let at = height;
      height += px;
      at
   };
   for account in known.accounts.iter().filter(|account| !account.entries.is_empty()) {
      place(DIVIDER_PX);
      for entry in &account.entries {
         match entry {
            Entry::Server(server) => {
               let at = place(ICON_PX);
               if server.mentions > 0 {
                  pinged.push(at);
               }
            },
            Entry::Folder { key, servers, .. } if open.contains(key) => {
               let mut rows = Vec::new();
               let mut below = ICON_PX + FOLDER_GAP;
               for server in servers {
                  if server.mentions > 0 {
                     rows.push(below);
                  }
                  below += ICON_PX + FOLDER_GAP;
               }
               let at = place(below);
               pinged.extend(rows.into_iter().map(|row| at + row));
            },
            Entry::Folder { servers, .. } => {
               let at = place(ICON_PX);
               if servers.iter().any(|server| server.mentions > 0) {
                  pinged.push(at);
               }
            },
         }
      }
   }
   drop((open, known));
   (!pinged.is_empty()).then_some((height, pinged))
}

/// `column` with a divider and the entries of each other account after it.
pub fn push(mut column: RawDiv) -> RawDiv {
   let known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
   let open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
   let mut tiles = Vec::new();
   for account in known.accounts.iter().filter(|account| !account.entries.is_empty()) {
      if let Some(line) = divider() {
         column = push_div(column, line);
      }
      for entry in &account.entries {
         match entry {
            Entry::Server(server) => {
               if let Some(tile) = server_tile(account.user, server, &mut tiles) {
                  column = push_div(column, tile);
               }
            },
            Entry::Folder {
               key,
               name,
               color,
               servers,
            } => {
               let label = name.clone().unwrap_or_else(|| {
                  servers.iter().map(|server| server.name.as_str()).collect::<Vec<_>>().join(", ")
               });
               let shown = if open.contains(key) {
                  open_folder(account.user, *key, &label, *color, servers, &mut tiles)
               } else {
                  closed_folder(*key, &label, *color, servers, &mut tiles)
               };
               if let Some(shown) = shown {
                  column = push_div(column, shown);
               }
            },
         }
      }
   }
   drop((open, known));
   *TILES.lock().unwrap_or_else(PoisonError::into_inner) = tiles;
   column
}

fn divider() -> Option<RawDiv> {
   let palette = sunbird_palette();
   let mut line = h_row(0.0, false)?;
   style_div(&mut line, |s| {
      s.length(s.at.size[0], gpui_px(32.0));
      s.length(s.at.size[1], gpui_px(DIVIDER_PX));
      s.lengths(&s.at.corner_radii, gpui_px(1.0));
      s.solid_background(color_to_hsla(palette.text_muted, Some(0.3)));
   });
   Some(line)
}

/// A square of `px` with Discord's rounding for its size, centering what it
/// holds on `background`.
fn square(px: f32, background: Option<[f32; 4]>) -> Option<RawDiv> {
   let mut square = h_row(0.0, false)?;
   style_div(&mut square, |s| {
      s.length(s.at.size[0], gpui_px(px));
      s.length(s.at.size[1], gpui_px(px));
      s.lengths(&s.at.corner_radii, gpui_px(px * ICON_RADIUS / ICON_PX));
      s.set(s.at.justify_content, CENTER);
      s.set(s.at.align_items, CENTER);
      if let Some(background) = background {
         s.solid_background(background);
      }
   });
   Some(square)
}

/// The server's icon at `px`, or its initials like Discord's own.
fn icon(server: &Server, px: f32) -> Option<RawDiv> {
   if let Some(url) = &server.icon {
      let mut tile = h_row(0.0, false)?;
      let mut image = gpui::image_any(url, px, px, px * ICON_RADIUS / ICON_PX)?;
      return push_any(&mut tile, &mut image).then_some(tile);
   }
   let palette = sunbird_palette();
   let tile = square(px, Some(color_to_hsla(palette.bg_surface, None)))?;
   let mut label = raw_div()?;
   style_div(&mut label, |s| {
      s.length(s.at.font_size, gpui_px((px * 0.3).max(7.0)));
      s.hsla(s.at.text_color, color_to_hsla(palette.text, None));
   });
   let mut text = str_to_any(&initials(&server.name))?;
   if !push_any(&mut label, &mut text) {
      return None;
   }
   Some(push_div(tile, label))
}

/// `tile` as a pressable slot opening `target`, with Discord's unread pill and
/// ping count on it and `tip` as its tooltip.
fn slot(
   tile: RawDiv,
   target: Target,
   tip: Tip,
   unread: bool,
   mentions: u32,
   tiles: &mut Vec<(Target, Tip)>,
) -> Option<RawDiv> {
   let mut slot = h_row(0.0, false)?;
   style_div(&mut slot, |s| {
      s.length(s.at.size[0], gpui_px(ICON_PX));
      s.length(s.at.size[1], gpui_px(ICON_PX));
      s.set(s.at.mouse_cursor, CURSOR_POINTING_HAND);
   });
   slot = push_div(slot, tile);
   if unread && let Some(pill) = pill() {
      slot = push_div(slot, pill);
   }
   if mentions > 0 && let Some(badge) = badge(mentions) {
      slot = push_div(slot, badge);
   }
   tiles.push((target, tip));
   // the index is never usize::MAX, so the data pointer is never null.
   let data = ptr::without_provenance_mut(tiles.len());
   modal::listen_mouse_down(&mut slot, data, &PRESS_VTBL);
   let releases = MOVES
      .get()
      .is_some_and(|moves| modal::listen_mouse_up(&mut slot, moves.listeners, data, &RELEASE_VTBL));
   RELEASES.store(releases, Ordering::Release);
   listen_moves(&mut slot, data);
   Some(slot)
}

/// Has the pointer's moves over `slot` show its tooltip.
fn listen_moves(slot: &mut RawDiv, data: *mut u8) {
   let Some(moves) = MOVES.get().copied() else {
      return;
   };
   let Some(interactivity) = modal::interactivity(slot) else {
      return;
   };
   // SAFETY: `interactivity` is the slot's live `Interactivity`, and
   // `listeners` the offset of a `Vec` inside it that `sigs` checked against
   // the struct's size.
   let listeners = unsafe { interactivity.add(moves.listeners) };
   if !gpui::holds_listeners(listeners) {
      return;
   }
   // SAFETY: `listeners` is a live `Vec` whose capacity and buffer were just
   // checked, `push` is Discord's own push for it, and `MOVE_VTBL` is
   // zero-sized, so GPUI neither reads nor frees `data`.
   unsafe { gpui::push_listener(moves.push, listeners.cast::<c_void>(), data, &raw const MOVE_VTBL) };
}

fn server_tile(user: u64, server: &Server, tiles: &mut Vec<(Target, Tip)>) -> Option<RawDiv> {
   let target = Target::Server {
      user,
      guild: server.id,
   };
   let tip = Tip {
      label: server.name.clone(),
      badge: server.badge,
      muted: server.muted,
   };
   slot(icon(server, ICON_PX)?, target, tip, server.unread, server.mentions, tiles)
}

fn folder_tip(label: &str) -> Tip {
   Tip {
      label: label.to_owned(),
      badge: None,
      muted: false,
   }
}

fn folder_background(color: Option<u32>, alpha: f32) -> [f32; 4] {
   color.map_or_else(
      || color_to_hsla(sunbird_palette().bg_surface, None),
      |rgb| {
         let [_, r, g, b] = rgb.to_be_bytes();
         color_to_hsla(Color::rgb(r, g, b), Some(alpha))
      },
   )
}

/// A closed folder: its first four servers two by two on its color, with the
/// unread state of them all.
fn closed_folder(
   key: u64,
   label: &str,
   color: Option<u32>,
   servers: &[Server],
   tiles: &mut Vec<(Target, Tip)>,
) -> Option<RawDiv> {
   let tile = square(ICON_PX, Some(folder_background(color, 0.4)))?;
   let mut grid = v_stack(MINI_GAP)?;
   for pair in servers.chunks(2).take(2) {
      let mut row = h_row(MINI_GAP, false)?;
      style_div(&mut row, |s| {
         s.length(s.at.size[0], gpui_px(MINI_ROW_PX));
      });
      for server in pair {
         if let Some(icon) = icon(server, MINI_PX) {
            row = push_div(row, icon);
         }
      }
      grid = push_div(grid, row);
   }
   let unread = servers.iter().any(|server| server.unread);
   let mentions = servers.iter().map(|server| server.mentions).sum();
   slot(push_div(tile, grid), Target::Folder(key), folder_tip(label), unread, mentions, tiles)
}

/// An open folder: its header, then each of its servers, on its color.
fn open_folder(
   user: u64,
   key: u64,
   label: &str,
   color: Option<u32>,
   servers: &[Server],
   tiles: &mut Vec<(Target, Tip)>,
) -> Option<RawDiv> {
   let tint = color.map_or_else(
      || color_to_hsla(sunbird_palette().text, None),
      |rgb| {
         let [_, r, g, b] = rgb.to_be_bytes();
         color_to_hsla(Color::rgb(r, g, b), None)
      },
   );
   let mut header = square(ICON_PX, None)?;
   if let Some(path) = registered(FOLDER_SVG)
      && let Some(mut glyph) = gpui::svg_any(path, gpui_px(24.0), tint)
   {
      push_any(&mut header, &mut glyph);
   }
   let mut stack = v_stack(FOLDER_GAP)?;
   style_div(&mut stack, |s| {
      s.length(s.at.size[0], gpui_px(ICON_PX));
      s.lengths(&s.at.corner_radii, gpui_px(ICON_RADIUS));
      s.length(s.at.padding[2], gpui_px(FOLDER_GAP));
      s.solid_background(folder_background(color, 0.15));
   });
   if let Some(header) = slot(header, Target::Folder(key), folder_tip(label), false, 0, tiles) {
      stack = push_div(stack, header);
   }
   for server in servers {
      if let Some(tile) = server_tile(user, server, tiles) {
         stack = push_div(stack, tile);
      }
   }
   Some(stack)
}

/// `svg`'s path for GPUI, which [`crate::icons::register`] keeps per source.
fn registered(svg: &str) -> Option<&'static str> {
   crate::icons::register(svg)
}

/// Discord's white pill on the rail's edge for a server with unread messages:
/// the right half of a dot.
fn pill() -> Option<RawDiv> {
   let inset = HOVER.lock().unwrap_or_else(PoisonError::into_inner).inset.unwrap_or(RAIL_INSET);
   let mut pill = raw_div()?;
   style_div(&mut pill, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.length(s.at.inset[0], gpui_px((ICON_PX - PILL_PX) / 2.0));
      s.length(s.at.inset[3], gpui_px(-inset));
      s.length(s.at.size[0], gpui_px(PILL_WIDTH));
      s.length(s.at.size[1], gpui_px(PILL_PX));
      s.length(s.at.corner_radii[1], gpui_px(PILL_WIDTH));
      s.length(s.at.corner_radii[2], gpui_px(PILL_WIDTH));
      s.solid_background(color_to_hsla(Color::rgb(0xFF, 0xFF, 0xFF), None));
   });
   Some(pill)
}

/// Discord's red ping count on a server's bottom right corner, ringed in the
/// list's background so it cuts into the icon.
fn badge(mentions: u32) -> Option<RawDiv> {
   let palette = sunbird_palette();
   let outer = BADGE_RING.mul_add(2.0, BADGE_PX);
   let mut badge = h_row(0.0, false)?;
   style_div(&mut badge, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.length(s.at.inset[1], gpui_px(-BADGE_RING - 2.0));
      s.length(s.at.inset[2], gpui_px(-BADGE_RING - 2.0));
      s.length(s.at.min_size[0], gpui_px(outer));
      s.length(s.at.size[1], gpui_px(outer));
      // one digit stays a circle, more stretch it to a pill.
      if mentions > 9 {
         s.lengths(&[s.at.padding[1], s.at.padding[3]], gpui_px(4.0));
      }
      s.lengths(&s.at.corner_radii, gpui_px(outer / 2.0));
      s.lengths(&s.at.border_widths, gpui_px(BADGE_RING));
      s.hsla(s.at.border_color, color_to_hsla(palette.bg_code, None));
      s.set(s.at.justify_content, CENTER);
      s.set(s.at.align_items, CENTER);
      s.solid_background(color_to_hsla(PING_RED, None));
   });
   let count = if mentions > 99 {
      "99+".to_owned()
   } else {
      mentions.to_string()
   };
   let white = color_to_hsla(Color::rgb(0xFF, 0xFF, 0xFF), None);
   // 12px gets a 16px line, the circle's inside, so the number sits centered.
   let text = gpui::text_line(&count, white, BADGE_PX - 4.0, Some(700.0))?;
   Some(push_div(badge, text))
}

fn initials(name: &str) -> String {
   name.split_whitespace().filter_map(|word| word.chars().next()).take(5).collect()
}

/// The server ids and folders `accounts` draw, which decide the list's
/// heights.
fn shape(accounts: &[Account]) -> Vec<Vec<u64>> {
   accounts
      .iter()
      .map(|account| {
         let mut ids = vec![account.user];
         for entry in &account.entries {
            match entry {
               Entry::Server(server) => ids.push(server.id),
               Entry::Folder { key, servers, .. } => {
                  ids.push(*key);
                  ids.extend(servers.iter().map(|server| server.id));
               },
            }
         }
         ids
      })
      .collect()
}

/// Reads the other accounts' servers again on a thread when they are old.
fn refresh() {
   let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
   if known.reading || known.at.is_some_and(|at| at.elapsed() < REREAD) {
      return;
   }
   known.reading = true;
   drop(known);
   let spawned = std::thread::Builder::new()
      .name("sunbird-account-servers".to_owned())
      .spawn(|| {
         let (accounts, front) = read_accounts().unwrap_or_default();
         let mut owners = BTreeMap::new();
         for account in accounts.iter().rev() {
            for entry in &account.entries {
               match entry {
                  Entry::Server(server) => {
                     owners.insert(server.id, account.user);
                  },
                  Entry::Folder { servers, .. } => {
                     owners.extend(servers.iter().map(|server| (server.id, account.user)));
                  },
               }
            }
         }
         let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
         let reshaped = shape(&known.accounts) != shape(&accounts);
         let changed = known.accounts != accounts;
         known.accounts = accounts;
         known.front = front;
         known.owners = owners;
         known.at = Some(Instant::now());
         known.reading = false;
         drop(known);
         if reshaped {
            crate::server_list::remeasure();
         } else if changed {
            crate::server_list::invalidate();
         }
      });
   if let Err(err) = spawned {
      log::warn!("account servers: {err}");
      KNOWN.lock().unwrap_or_else(PoisonError::into_inner).reading = false;
   }
}

/// Every signed-in account but the one on screen, with its entries, and the
/// servers of the one on screen.
///
/// Phoenix keeps a store for each account it syncs, which `accounts.json`
/// does not always list, and keeps it past a sign out, so only accounts with
/// a running client count.
fn read_accounts() -> Option<(Vec<Account>, BTreeSet<u64>)> {
   let files = phoenix_runtime::state()?.files_dir();
   let front = match FRONT.load(Ordering::Acquire) {
      0 => phoenix_runtime::store::front_account(&files)?.parse().ok()?,
      user => user,
   };
   let mut users: Vec<u64> = phoenix_runtime::store::caches(&files)
      .ok()?
      .iter()
      .filter_map(|cache| cache.parent()?.file_name()?.to_str()?.parse().ok())
      .filter(|&user| user != front)
      .filter(|&user| !crate::clients::kept() || crate::clients::runs(user))
      .collect();
   users.sort_unstable();
   let db = |user: u64| files.join("store").join(user.to_string()).join("cache.sqlite");
   let accounts = users
      .into_iter()
      .map(|user| {
         let db = db(user);
         Account {
            user,
            name: name_of(&db).unwrap_or_else(|| user.to_string()),
            entries: entries_of(&db, user).unwrap_or_default(),
         }
      })
      .collect();
   let front = phoenix_runtime::store::query(&db(front), "SELECT k FROM guilds", &[])
      .map_or_else(
         |_| BTreeSet::new(),
         |rows| {
            rows
               .rows
               .iter()
               .filter_map(|row| row.first()?.text()?.parse().ok())
               .collect()
         },
      );
   Some((accounts, front))
}

/// The account's display name, or its username without one.
fn name_of(db: &Path) -> Option<String> {
   #[derive(serde::Deserialize)]
   struct Me {
      username:    String,
      global_name: Option<String>,
   }
   let rows = phoenix_runtime::store::query(db, "SELECT v FROM meta WHERE k = 'me'", &[]).ok()?;
   let me = serde_json::from_str::<Me>(rows.first("v")?.text()?).ok()?;
   Some(me.global_name.filter(|name| !name.is_empty()).unwrap_or(me.username))
}

/// `user`'s list as Discord orders it: servers outside folders newest joined
/// first, then the folders and placed servers in the account's order.
fn entries_of(db: &Path, user: u64) -> Option<Vec<Entry>> {
   let mut servers = servers_of(db, user)?;
   let notify = notify_of(db).unwrap_or_default();
   let access = access_of(db, user).unwrap_or_default();
   let unread = unread_of(db, &notify, &access, separates_unreads(db)).unwrap_or_default();
   for (_, server) in servers.values_mut() {
      server.muted = notify.get(&server.id).is_some_and(|server| server.muted);
      if let Some(&(unread, mentions)) = unread.get(&server.id) {
         server.unread = unread;
         server.mentions = mentions;
      }
   }
   let folders = folders_of(db).unwrap_or_default();
   let placed: BTreeSet<u64> = folders.iter().flat_map(|folder| folder.guilds.iter().copied()).collect();
   let mut loose: Vec<(u64, u64)> = servers
      .iter()
      .filter(|(id, _)| !placed.contains(id))
      .map(|(&id, &(joined, _))| (joined, id))
      .collect();
   loose.sort_unstable_by_key(|&(joined, _)| std::cmp::Reverse(joined));
   let mut entries: Vec<Entry> = loose
      .into_iter()
      .filter_map(|(_, id)| Some(Entry::Server(servers.remove(&id)?.1)))
      .collect();
   for folder in folders {
      let mut inside: Vec<Server> = folder
         .guilds
         .iter()
         .filter_map(|id| Some(servers.remove(id)?.1))
         .collect();
      let Some(first) = inside.first().map(|server| server.id) else {
         continue;
      };
      if folder.id.is_none() && inside.len() == 1 {
         entries.extend(inside.pop().map(Entry::Server));
      } else {
         entries.push(Entry::Folder {
            key:     folder.id.unwrap_or(first),
            name:    folder.name,
            color:   folder.color,
            servers: inside,
         });
      }
   }
   Some(entries)
}

/// `user`'s servers by id, with when each was joined.
fn servers_of(db: &Path, user: u64) -> Option<BTreeMap<u64, (u64, Server)>> {
   #[derive(serde::Deserialize)]
   struct Guild {
      properties:   Properties,
      #[serde(default)]
      joined_at_ms: u64,
   }
   #[derive(serde::Deserialize)]
   struct Properties {
      #[serde(default)]
      name:         String,
      icon:         Option<String>,
      #[serde(default)]
      features:     Vec<String>,
      #[serde(default)]
      premium_tier: u8,
   }
   let rows = phoenix_runtime::store::query(db, "SELECT k, v FROM guilds", &[])
      .inspect_err(|err| log::warn!("account servers: an account's servers: {err}"))
      .ok()?;
   let cdn = servers::identity_of_user(user)
      .and_then(servers::media_server_of)
      .and_then(|server| server.cdn)
      .unwrap_or_else(|| DISCORD_CDN.to_owned());
   Some(
      rows
         .rows
         .iter()
         .filter_map(|row| {
            let id = row.first()?.text()?.parse().ok()?;
            let guild = serde_json::from_str::<Guild>(row.get(1)?.text()?).ok()?;
            let icon = guild
               .properties
               .icon
               .filter(|hash| !hash.is_empty())
               .map(|hash| format!("{cdn}/icons/{id}/{hash}.png?size=96"));
            let badge = badge_of(&guild.properties.features, guild.properties.premium_tier > 0);
            Some((id, (guild.joined_at_ms, Server {
               id,
               name: guild.properties.name,
               icon,
               unread: false,
               mentions: 0,
               muted: false,
               badge,
            })))
         })
         .collect(),
   )
}

/// The badge Discord gives a server with `features`, in the order its tooltip
/// checks them. Staff and hub servers get a mark of their own, left out.
fn badge_of(features: &[String], boosted: bool) -> Option<Badge> {
   let has = |feature: &str| features.iter().any(|known| known == feature);
   let kind = if has("INTERNAL_EMPLOYEE_ONLY") {
      return None;
   } else if has("VERIFIED") {
      1
   } else if has("PARTNERED") {
      2
   } else if has("COMMUNITY") && has("DISCOVERABLE") {
      3
   } else if has("COMMUNITY") {
      4
   } else {
      return None;
   };
   Some(Badge { kind, boosted })
}

/// Each channel past its read state or with a ping in it, with its server,
/// its category and its server's default notifications, as read-all counts
/// them: a channel's row can lag its read state's `last_message_id`, and one
/// never opened counts from when the account joined its server. A voice or
/// stage channel's chat counts only once opened, as Discord's does, and threads
/// only once joined, which the cache does not say, so they are left out.
const UNREAD: &str = "SELECT guild, channel, unread, mentions, parent, fallback, overwrites FROM \
                      (SELECT json_extract(CAST(c.v AS TEXT), '$.guild_id') AS guild, \
                      substr(c.k, -20) AS channel, json_extract(CAST(c.v AS TEXT), '$.parent_id') \
                      AS parent, json_extract(CAST(c.v AS TEXT), '$.permission_overwrites') AS \
                      overwrites, \
                      json_extract(CAST(g.v AS TEXT), \
                      '$.properties.default_message_notifications') AS fallback, \
                      max(coalesce(CAST(json_extract(CAST(c.v AS TEXT), \
                      '$.last_message_id') AS INTEGER), 0), \
                      coalesce(CAST(json_extract(CAST(r.v AS TEXT), '$.last_message_id') AS \
                      INTEGER), 0)) > coalesce(CAST(json_extract(CAST(r.v AS TEXT), \
                      '$.ack_message_id') AS INTEGER), (coalesce(json_extract(CAST(g.v AS \
                      TEXT), '$.joined_at_ms'), 0) - 1420070400000) * 4194304) AS unread, \
                      coalesce(json_extract(CAST(r.v AS TEXT), '$.mention_count'), 0) AS \
                      mentions FROM channels c LEFT JOIN read_states r ON r.k = substr(c.k, \
                      -20) LEFT JOIN guilds g ON g.k = substr(c.k, 1, 20) WHERE \
                      json_extract(CAST(c.v AS TEXT), '$.type') NOT IN (10, 11, 12) AND \
                      (r.k IS NOT NULL OR json_extract(CAST(c.v AS TEXT), '$.type') NOT IN (2, \
                      13))) WHERE \
                      guild IS NOT NULL AND (unread OR mentions > 0)";

/// Each server's unread state and pings. A channel counts as unread the way
/// Discord's list shows it: one the account can see, not muted, shown in the
/// server's channel list, and marked unread on every message rather than only
/// on pings.
fn unread_of(
   db: &Path,
   notify: &BTreeMap<u64, Notify>,
   access: &BTreeMap<u64, Access>,
   levels: bool,
) -> Option<BTreeMap<u64, (bool, u32)>> {
   let rows = phoenix_runtime::store::query(db, UNREAD, &[])
      .inspect_err(|err| log::warn!("account servers: an account's unread channels: {err}"))
      .ok()?;
   let int = |cell: Option<&Cell>| match cell {
      Some(Cell::Integer(value)) => u32::try_from(*value).ok(),
      _ => None,
   };
   let id = |cell: Option<&Cell>| cell.and_then(Cell::text).and_then(|id| id.parse::<u64>().ok());
   let none = Notify::default();
   let mut found: BTreeMap<u64, (bool, u32)> = BTreeMap::new();
   for row in &rows.rows {
      let Some(guild) = id(row.first()) else {
         continue;
      };
      let server = notify.get(&guild).unwrap_or(&none);
      let sees = || {
         let overwrites = row
            .get(6)
            .and_then(Cell::text)
            .and_then(|text| serde_json::from_str::<Vec<Overwrite>>(text).ok())
            .unwrap_or_default();
         access.get(&guild).is_none_or(|access| access.sees(guild, &overwrites))
      };
      let unread = int(row.get(2)).is_some_and(|unread| unread != 0)
         && sees()
         && server.unread(id(row.get(1)), id(row.get(4)), levels.then(|| int(row.get(5)).unwrap_or(0)));
      let entry = found.entry(guild).or_default();
      entry.0 |= unread;
      entry.1 += int(row.get(3)).unwrap_or(0);
   }
   Some(found)
}

const VIEW_CHANNEL: u64 = 1 << 10;
const ADMINISTRATOR: u64 = 1 << 3;

/// What the account may do in a server before a channel's overwrites: its
/// roles' permissions together, all of them for the owner or an
/// administrator.
struct Access {
   user:  u64,
   roles: BTreeSet<u64>,
   base:  u64,
}

/// A channel's permission overwrite, for a role or a member.
#[derive(serde::Deserialize)]
struct Overwrite {
   id:    String,
   #[serde(default)]
   allow: String,
   #[serde(default)]
   deny:  String,
}

impl Access {
   /// Whether the account can see a channel of `guild` with `overwrites`,
   /// applied as Discord does: the server's own role first, then every role
   /// the account has together, then the account itself.
   fn sees(&self, guild: u64, overwrites: &[Overwrite]) -> bool {
      if self.base & ADMINISTRATOR != 0 {
         return true;
      }
      let bits = |text: &str| text.parse::<u64>().unwrap_or(0);
      let of = |id: u64| {
         overwrites
            .iter()
            .filter(move |overwrite| overwrite.id.parse::<u64>().ok() == Some(id))
            .map(|overwrite| (bits(&overwrite.allow), bits(&overwrite.deny)))
      };
      let mut can = self.base;
      for (allow, deny) in of(guild) {
         can = can & !deny | allow;
      }
      let (allow, deny) = self
         .roles
         .iter()
         .flat_map(|&role| of(role))
         .fold((0, 0), |(allow, deny), (a, d)| (allow | a, deny | d));
      can = can & !deny | allow;
      for (allow, deny) in of(self.user) {
         can = can & !deny | allow;
      }
      can & VIEW_CHANNEL != 0
   }
}

/// What `user` may do in each server it is a member of, from the roles the
/// cache keeps.
fn access_of(db: &Path, user: u64) -> Option<BTreeMap<u64, Access>> {
   #[derive(serde::Deserialize)]
   struct Guild {
      #[serde(default)]
      roles:      Vec<Role>,
      properties: Owner,
   }
   #[derive(serde::Deserialize)]
   struct Owner {
      owner_id: Option<String>,
   }
   #[derive(serde::Deserialize)]
   struct Role {
      id:          String,
      #[serde(default)]
      permissions: String,
   }
   #[derive(serde::Deserialize)]
   struct Member {
      #[serde(default)]
      roles: Vec<String>,
   }
   let members = phoenix_runtime::store::query(db, "SELECT v FROM meta WHERE k = 'my_members'", &[])
      .ok()?
      .first("v")?
      .text()
      .and_then(|text| serde_json::from_str::<BTreeMap<String, Member>>(text).ok())?;
   let rows = phoenix_runtime::store::query(db, "SELECT k, v FROM guilds", &[]).ok()?;
   let mut found = BTreeMap::new();
   for row in &rows.rows {
      let Some(id) = row.first().and_then(Cell::text).and_then(|id| id.parse::<u64>().ok()) else {
         continue;
      };
      let Some(member) = members.get(&id.to_string()) else {
         continue;
      };
      let Some(guild) = row.get(1).and_then(Cell::text).and_then(|text| serde_json::from_str::<Guild>(text).ok())
      else {
         continue;
      };
      let roles: BTreeSet<u64> = member.roles.iter().filter_map(|role| role.parse().ok()).collect();
      let owns = guild.properties.owner_id.and_then(|owner| owner.parse().ok()) == Some(user);
      let base = if owns {
         u64::MAX
      } else {
         guild
            .roles
            .iter()
            .filter(|role| role.id.parse::<u64>().is_ok_and(|role| role == id || roles.contains(&role)))
            .fold(0, |base, role| base | role.permissions.parse::<u64>().unwrap_or(0))
      };
      found.insert(id, Access { user, roles, base });
   }
   Some(found)
}

/// Whether the account marks channels unread by their notification level,
/// Discord's newer notifications, rather than on every message.
fn separates_unreads(db: &Path) -> bool {
   const SEPARATE_UNREADS: u64 = 1 << 4;
   phoenix_runtime::store::query(db, "SELECT v FROM meta WHERE k = 'account_notification_flags'", &[])
      .ok()
      .and_then(|rows| rows.first("v")?.text()?.trim().parse::<u64>().ok())
      .is_some_and(|flags| flags & SEPARATE_UNREADS != 0)
}

/// `message_notifications` that defers to the level above.
const INHERIT: u32 = 3;
const ALL_MESSAGES: u32 = 0;
/// A server's flags: unread on every message, or only on pings, and showing
/// only the channels opted into.
const SERVER_UNREADS_ALL: u32 = 1 << 11;
const SERVER_UNREADS_MENTIONS: u32 = 1 << 12;
const OPT_IN_CHANNELS: u32 = 1 << 14;
/// A channel override's flags, the same two, and being opted into.
const CHANNEL_UNREADS_MENTIONS: u32 = 1 << 9;
const CHANNEL_UNREADS_ALL: u32 = 1 << 10;
const OPTED_IN: u32 = 1 << 12;

/// An account's notification settings for a server.
#[derive(Default)]
struct Notify {
   muted:    bool,
   flags:    u32,
   level:    u32,
   channels: BTreeMap<u64, ChannelNotify>,
}

/// A channel or category's override.
#[derive(Default)]
struct ChannelNotify {
   muted: bool,
   flags: u32,
   level: u32,
}

impl ChannelNotify {
   /// Whether it is marked unread on every message, or `None` to defer.
   const fn all(&self) -> Option<bool> {
      if self.flags & CHANNEL_UNREADS_ALL != 0 {
         Some(true)
      } else if self.flags & CHANNEL_UNREADS_MENTIONS != 0 {
         Some(false)
      } else if self.level == INHERIT {
         None
      } else {
         Some(self.level == ALL_MESSAGES)
      }
   }
}

impl Notify {
   /// Whether a new message in `channel`, in `parent`, marks the server
   /// unread, with `fallback` the server's own default notifications when
   /// the account marks unreads by notification level.
   fn unread(&self, channel: Option<u64>, parent: Option<u64>, fallback: Option<u32>) -> bool {
      let none = ChannelNotify {
         level: INHERIT,
         ..ChannelNotify::default()
      };
      let of = |id: Option<u64>| id.and_then(|id| self.channels.get(&id)).unwrap_or(&none);
      let (own, category) = (of(channel), of(parent));
      if self.muted || own.muted || category.muted {
         return false;
      }
      if self.flags & OPT_IN_CHANNELS != 0 && (own.flags | category.flags) & OPTED_IN == 0 {
         return false;
      }
      let Some(fallback) = fallback else {
         return true;
      };
      own.all().or_else(|| category.all()).unwrap_or_else(|| {
         if self.flags & SERVER_UNREADS_ALL != 0 {
            true
         } else if self.flags & SERVER_UNREADS_MENTIONS != 0 {
            false
         } else {
            let level = if self.level == INHERIT { fallback } else { self.level };
            level == ALL_MESSAGES
         }
      })
   }
}

/// Each server's notification settings, with mutes that end counted only
/// until then.
fn notify_of(db: &Path) -> Option<BTreeMap<u64, Notify>> {
   #[derive(serde::Deserialize)]
   struct Settings {
      guild_id:              Option<String>,
      #[serde(default)]
      muted:                 bool,
      mute_config:           Option<MuteConfig>,
      #[serde(default)]
      flags:                 u32,
      #[serde(default = "inherit")]
      message_notifications: u32,
      #[serde(default)]
      channel_overrides:     Vec<Override>,
   }
   #[derive(serde::Deserialize)]
   struct Override {
      channel_id:            String,
      #[serde(default)]
      muted:                 bool,
      mute_config:           Option<MuteConfig>,
      #[serde(default)]
      flags:                 u32,
      #[serde(default = "inherit")]
      message_notifications: u32,
   }
   #[derive(serde::Deserialize)]
   struct MuteConfig {
      end_time: Option<String>,
   }
   const fn inherit() -> u32 {
      INHERIT
   }
   let rows = phoenix_runtime::store::query(
      db,
      "SELECT v, strftime('%Y-%m-%dT%H:%M:%S', 'now') FROM user_guild_settings",
      &[],
   )
   .ok()?;
   let mut servers = BTreeMap::new();
   for row in &rows.rows {
      let Some(settings) = row
         .first()
         .and_then(Cell::text)
         .and_then(|text| serde_json::from_str::<Settings>(text).ok())
      else {
         continue;
      };
      let Some(guild) = settings.guild_id.as_deref().and_then(|id| id.parse().ok()) else {
         continue;
      };
      let now = row.get(1).and_then(Cell::text).unwrap_or_default();
      let lasts = |muted: bool, config: Option<&MuteConfig>| {
         muted && config.and_then(|config| config.end_time.as_deref()).is_none_or(|end| end > now)
      };
      let channels = settings
         .channel_overrides
         .iter()
         .filter_map(|channel| {
            Some((channel.channel_id.parse::<u64>().ok()?, ChannelNotify {
               muted: lasts(channel.muted, channel.mute_config.as_ref()),
               flags: channel.flags,
               level: channel.message_notifications,
            }))
         })
         .collect();
      servers.insert(guild, Notify {
         muted: lasts(settings.muted, settings.mute_config.as_ref()),
         flags: settings.flags,
         level: settings.message_notifications,
         channels,
      });
   }
   Some(servers)
}

struct Folder {
   id:     Option<u64>,
   name:   Option<String>,
   color:  Option<u32>,
   guilds: Vec<u64>,
}

/// The account's `guild_folders`, field 14 of its saved
/// `PreloadedUserSettings`: each `GuildFolder` has its servers as fixed64s
/// in field 1, its id and color as wrapped varints in fields 2 and 4, and its
/// name as a wrapped string in field 3.
fn folders_of(db: &Path) -> Option<Vec<Folder>> {
   let rows = phoenix_runtime::store::query(
      db,
      "SELECT v FROM user_settings_proto WHERE k = 'settings.preloaded'",
      &[],
   )
   .ok()?;
   let Cell::Blob(settings) = rows.first("v")? else {
      return None;
   };
   let (_, folders) = proto::fields(settings)?.into_iter().find(|&(number, _)| number == 14)?;
   Some(
      proto::fields(folders.bytes()?)?
         .into_iter()
         .filter(|&(number, _)| number == 1)
         .filter_map(|(_, folder)| {
            let mut found = Folder {
               id:     None,
               name:   None,
               color:  None,
               guilds: Vec::new(),
            };
            for (number, field) in proto::fields(folder.bytes()?)? {
               match (number, field) {
                  (1, proto::Field::Bytes(packed)) => found.guilds.extend(
                     packed
                        .as_chunks::<8>()
                        .0
                        .iter()
                        .map(|id| u64::from_le_bytes(*id)),
                  ),
                  (1, proto::Field::Fixed64(id)) => found.guilds.push(id),
                  (2, proto::Field::Bytes(id)) => found.id = wrapped(id).and_then(|id| id.varint()),
                  (3, proto::Field::Bytes(name)) => {
                     found.name = wrapped(name)
                        .and_then(|name| name.bytes())
                        .and_then(|name| std::str::from_utf8(name).ok())
                        .filter(|name| !name.is_empty())
                        .map(str::to_owned);
                  },
                  (4, proto::Field::Bytes(color)) => {
                     found.color = wrapped(color)
                        .and_then(|color| color.varint())
                        .and_then(|color| u32::try_from(color).ok());
                  },
                  _ => {},
               }
            }
            Some(found)
         })
         .collect(),
   )
}

/// The value of a protobuf wrapper message, its field 1.
fn wrapped(bytes: &[u8]) -> Option<proto::Field<'_>> {
   proto::fields(bytes)?.into_iter().find_map(|(number, field)| (number == 1).then_some(field))
}

mod proto {
   pub enum Field<'a> {
      Varint(u64),
      Fixed64(u64),
      Bytes(&'a [u8]),
      Fixed32,
   }

   impl<'a> Field<'a> {
      pub const fn varint(&self) -> Option<u64> {
         match self {
            Self::Varint(value) => Some(*value),
            _ => None,
         }
      }

      pub const fn bytes(&self) -> Option<&'a [u8]> {
         match self {
            Self::Bytes(bytes) => Some(bytes),
            _ => None,
         }
      }
   }

   fn varint(bytes: &mut &[u8]) -> Option<u64> {
      let mut value = 0u64;
      for shift in (0..64).step_by(7) {
         let (&byte, rest) = bytes.split_first()?;
         *bytes = rest;
         value |= u64::from(byte & 0x7F) << shift;
         if byte < 0x80 {
            return Some(value);
         }
      }
      None
   }

   /// A message's fields by number, or `None` when it is cut short or uses a
   /// group.
   pub fn fields(mut bytes: &[u8]) -> Option<Vec<(u64, Field<'_>)>> {
      let mut fields = Vec::new();
      while !bytes.is_empty() {
         let key = varint(&mut bytes)?;
         let field = match key & 7 {
            0 => Field::Varint(varint(&mut bytes)?),
            1 => {
               let (word, rest) = bytes.split_first_chunk::<8>()?;
               bytes = rest;
               Field::Fixed64(u64::from_le_bytes(*word))
            },
            2 => {
               let len = usize::try_from(varint(&mut bytes)?).ok()?;
               let (inner, rest) = bytes.split_at_checked(len)?;
               bytes = rest;
               Field::Bytes(inner)
            },
            5 => {
               bytes = bytes.get(4..)?;
               Field::Fixed32
            },
            _ => return None,
         };
         fields.push((key >> 3, field));
      }
      Some(fields)
   }
}

/// A press on a tile. It is zero-sized, so the tile's index in [`TILES`] plus
/// one rides in its data pointer, which GPUI never reads or frees.
static PRESS_VTBL: RcFnVtbl = RcFnVtbl::zst(press as *const c_void);
static RELEASE_VTBL: RcFnVtbl = RcFnVtbl::zst(release as *const c_void);
/// A press on a menu row, which carries the row's index plus one.
static ROW_VTBL: RcFnVtbl = RcFnVtbl::zst(row_press as *const c_void);
/// The pointer moving anywhere, which shows or hides a tile's tooltip.
static MOVE_VTBL: RcFnVtbl = RcFnVtbl::zst(on_move as *const c_void);
/// A press anywhere outside the menu, which closes it.
static AWAY_VTBL: RcFnVtbl = RcFnVtbl::zst(away_press as *const c_void);

/// Rust ABI like the `Fn::call` slot it fills, see `modal::scrim_press`.
unsafe fn press(
   data: *const u8,
   event: *mut u8,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   _app: *mut u8,
) {
   let _ = std::panic::catch_unwind(|| {
      if phase != modal::PHASE_BUBBLE || !modal::hovered(hitbox, window) {
         return;
      }
      let Some(target) = data
         .addr()
         .checked_sub(1)
         .and_then(|at| TILES.lock().unwrap_or_else(PoisonError::into_inner).get(at).map(|tile| tile.0))
      else {
         return;
      };
      if !crate::double_click::primary_press(event.cast()) {
         open_menu(target, event);
         return;
      }
      if RELEASES.load(Ordering::Acquire) {
         ARMED.store(data.addr(), Ordering::Release);
      } else {
         open(target);
      }
   });
}

/// The button coming up anywhere: a tile pressed and still under the pointer
/// opens, and one the pointer left lets go.
unsafe fn release(
   data: *const u8,
   _event: *mut u8,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   _app: *mut u8,
) {
   let _ = std::panic::catch_unwind(|| {
      if phase != modal::PHASE_BUBBLE || ARMED.load(Ordering::Acquire) != data.addr() {
         return;
      }
      ARMED.store(0, Ordering::Release);
      if !modal::hovered(hitbox, window) {
         return;
      }
      let target = data
         .addr()
         .checked_sub(1)
         .and_then(|at| TILES.lock().unwrap_or_else(PoisonError::into_inner).get(at).map(|tile| tile.0));
      if let Some(target) = target {
         open(target);
      }
   });
}

fn open(target: Target) {
   act(match target {
      Target::Server { user, guild } => Action::Open {
         user: Some(user),
         guild,
      },
      Target::Folder(key) => Action::Folder(key),
   });
}

fn act(action: Action) {
   match action {
      Action::Open {
         user: Some(user),
         guild,
      } => {
         crate::app_switch::request(user, guild);
      },
      Action::Open { user: None, guild } => crate::open_guild(guild),
      Action::Copy(guild) => {
         if let Err(err) = phoenix_ui_desktop::copy(&guild.to_string()) {
            log::warn!("account servers: copy: {err}");
         }
      },
      Action::Folder(key) => {
         let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
         if !open.remove(&key) {
            open.insert(key);
         }
         drop(open);
         crate::server_list::remeasure();
      },
   }
}

/// Opens the menu of `target` where `event` pressed it: a row for each
/// account the server can open with, and its id to copy.
fn open_menu(target: Target, event: *const u8) {
   #[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
   let at = crate::double_click::press_position(event.cast());
   #[cfg(not(all(x86_desktop, any(windows, target_os = "linux"))))]
   let at: Option<(f32, f32)> = {
      let _ = event;
      None
   };
   let Some(at) = at else {
      return;
   };
   let known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
   let items = match target {
      Target::Folder(key) => {
         let open = OPEN.lock().unwrap_or_else(PoisonError::into_inner).contains(&key);
         let label = if open { "Close Folder" } else { "Open Folder" };
         vec![(label.to_owned(), Action::Folder(key))]
      },
      Target::Server { user, guild } => {
         let mut items = Vec::new();
         if known.front.contains(&guild) {
            items.push(("Open Here".to_owned(), Action::Open { user: None, guild }));
         }
         // the account whose section was pressed comes first.
         let mut with: Vec<&Account> = known
            .accounts
            .iter()
            .filter(|account| account.entries.iter().any(|entry| holds(entry, guild)))
            .collect();
         with.sort_by_key(|account| account.user != user);
         items.extend(with.into_iter().map(|account| {
            (format!("Open as {}", account.name), Action::Open {
               user: Some(account.user),
               guild,
            })
         }));
         items.push(("Copy Server ID".to_owned(), Action::Copy(guild)));
         items
      },
   };
   drop(known);
   *MENU.lock().unwrap_or_else(PoisonError::into_inner) = Some(Menu { at, items });
   modal::refresh_overlays();
}

fn holds(entry: &Entry, guild: u64) -> bool {
   match entry {
      Entry::Server(server) => server.id == guild,
      Entry::Folder { servers, .. } => servers.iter().any(|server| server.id == guild),
   }
}

fn close_menu() {
   if MENU.lock().unwrap_or_else(PoisonError::into_inner).take().is_some() {
      modal::refresh_overlays();
   }
}

/// The open menu, or the tooltip of the tile under the pointer, over the
/// window.
pub fn overlay() -> Option<RawDiv> {
   let menu = MENU
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .as_ref()
      .map(|menu| (menu.at, menu.items.iter().map(|(label, _)| label.clone()).collect::<Vec<_>>()));
   match menu {
      Some((at, labels)) => menu_card(at, &labels),
      None => tooltip(),
   }
}

/// The tooltip of the tile under the pointer, beside it like Discord's own:
/// the server's badge and name, and whether it is muted.
fn tooltip() -> Option<RawDiv> {
   let (at, bounds) = HOVER.lock().unwrap_or_else(PoisonError::into_inner).tile?;
   let tip = TILES.lock().unwrap_or_else(PoisonError::into_inner).get(at)?.1.clone();
   let palette = sunbird_palette();
   let height = if tip.muted { 52.0 } else { 36.0 };
   let mut card = v_stack(0.0)?;
   style_div(&mut card, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.length(s.at.inset[0], gpui_px((bounds[1] + (bounds[3] - height) / 2.0).max(0.0)));
      s.length(s.at.inset[3], gpui_px(bounds[0] + bounds[2] + TIP_GAP));
      s.length(s.at.max_size[0], gpui_px(TIP_MAX_PX + 24.0));
      s.length(s.at.padding[0], gpui_px(8.0));
      s.length(s.at.padding[2], gpui_px(8.0));
      s.length(s.at.padding[1], gpui_px(12.0));
      s.length(s.at.padding[3], gpui_px(12.0));
      s.lengths(&s.at.corner_radii, gpui_px(8.0));
      s.lengths(&s.at.border_widths, gpui_px(1.0));
      s.hsla(s.at.border_color, color_to_hsla(palette.border, None));
      s.solid_background(color_to_hsla(palette.bg_code, None));
   });
   let mut row = h_row(6.0, false)?;
   style_div(&mut row, |s| s.set(s.at.align_items, CENTER));
   if let Some(mut badge) = tip.badge.and_then(discord_badge) {
      push_any(&mut row, &mut badge);
   }
   if let Some(name) = wrapping_name(&tip.label) {
      row = push_div(row, name);
   }
   card = push_div(card, row);
   if tip.muted
      && let Some(muted) =
         gpui::text_line("Muted", color_to_hsla(palette.text_muted, None), 12.0, Some(600.0))
   {
      card = push_div(card, muted);
   }
   Some(card)
}

/// Discord's own badge for `badge`, drawn by its tooltip's badge drawer.
fn discord_badge(badge: Badge) -> Option<RawAnyElement> {
   let draw = BADGE.get()?;
   let app = gpui::current_app();
   if app.is_null() {
      return None;
   }
   let mut out = std::mem::MaybeUninit::<RawAnyElement>::uninit();
   // SAFETY: the badge drawer writes a whole element into `out`, given a kind
   // it knows and the live `&mut App` of the render this runs in.
   unsafe {
      draw(out.as_mut_ptr(), usize::from(badge.kind), TIP_BADGE_PX, usize::from(badge.boosted), app);
      Some(out.assume_init())
   }
}

/// A tooltip's name in Discord's tooltip text, wrapping past the widest a
/// tooltip grows.
fn wrapping_name(label: &str) -> Option<RawDiv> {
   let mut name = raw_div()?;
   style_div(&mut name, |s| {
      s.length(s.at.font_size, gpui_px(TIP_FONT_PX));
      s.length(s.at.line_height, gpui_px(TIP_LINE_PX));
      s.length(s.at.min_size[0], gpui_px(0.0));
      s.float(s.at.flex_shrink, 1.0);
      s.hsla(s.at.text_color, color_to_hsla(sunbird_palette().text, None));
      if let Some(field) = s.at.font_weight {
         s.float(field, 600.0);
      }
   });
   let mut text = str_to_any(label)?;
   push_any(&mut name, &mut text).then_some(name)
}

/// The menu at `at`, kept inside the window, with a layer under it that
/// closes it on a press anywhere else.
fn menu_card(at: (f32, f32), labels: &[String]) -> Option<RawDiv> {
   let palette = sunbird_palette();
   let mut away = raw_div()?;
   style_div(&mut away, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.lengths(&s.at.inset, gpui_px(0.0));
   });
   modal::listen_mouse_down(&mut away, ptr::dangling_mut::<u8>(), &AWAY_VTBL);
   let mut card = v_stack(2.0)?;
   #[expect(clippy::cast_precision_loss, reason = "a handful of rows")]
   let height = (labels.len() as f32).mul_add(MENU_ROW_PX + 2.0, 12.0);
   let (width, tall) = phoenix_ui_desktop::window_size().unwrap_or((f32::MAX, f32::MAX));
   let left = at.0.min(width - MENU_WIDTH - 8.0).max(0.0);
   let top = at.1.min(tall - height - 8.0).max(0.0);
   style_div(&mut card, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.length(s.at.inset[0], gpui_px(top));
      s.length(s.at.inset[3], gpui_px(left));
      s.length(s.at.size[0], gpui_px(MENU_WIDTH));
      s.lengths(&s.at.padding, gpui_px(6.0));
      s.lengths(&s.at.corner_radii, gpui_px(8.0));
      s.lengths(&s.at.border_widths, gpui_px(1.0));
      s.hsla(s.at.border_color, color_to_hsla(palette.border, None));
      s.solid_background(color_to_hsla(palette.bg_code, None));
   });
   modal::swallow_presses(&mut card);
   for (at, label) in labels.iter().enumerate() {
      let mut row = h_row(0.0, false)?;
      style_div(&mut row, |s| {
         s.length(s.at.size[1], gpui_px(MENU_ROW_PX));
         s.length(s.at.padding[1], gpui_px(8.0));
         s.length(s.at.padding[3], gpui_px(8.0));
         s.lengths(&s.at.corner_radii, gpui_px(4.0));
         s.set(s.at.align_items, CENTER);
         s.set(s.at.mouse_cursor, CURSOR_POINTING_HAND);
      });
      #[cfg(all(windows, x86_desktop))]
      gpui::hover_background(
         &mut row,
         &format!("sunbird-account-menu-{at}"),
         color_to_hsla(palette.accent, None),
      );
      if let Some(text) = gpui::text_line(label, color_to_hsla(palette.text, None), 14.0, None) {
         row = push_div(row, text);
      }
      modal::listen_mouse_down(&mut row, ptr::without_provenance_mut(at + 1), &ROW_VTBL);
      card = push_div(card, row);
   }
   Some(push_div(away, card))
}

/// Rust ABI like [`press`].
unsafe fn row_press(
   data: *const u8,
   _event: *mut u8,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   app: *mut u8,
) {
   let _ = std::panic::catch_unwind(|| {
      if phase != modal::PHASE_BUBBLE || !modal::hovered(hitbox, window) {
         return;
      }
      let action = MENU.lock().unwrap_or_else(PoisonError::into_inner).take().and_then(|menu| {
         let at = data.addr().checked_sub(1)?;
         menu.items.into_iter().nth(at).map(|(_, action)| action)
      });
      // SAFETY: GPUI hands mouse listeners the live `&mut App`.
      unsafe { modal::stop_propagation(app) };
      modal::refresh_overlays();
      if let Some(action) = action {
         act(action);
      }
   });
}

/// Rust ABI like [`press`], for a `MouseMoveEvent`.
unsafe fn on_move(
   data: *const u8,
   _event: *const u8,
   _phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   _app: *mut u8,
) {
   let _ = std::panic::catch_unwind(|| {
      let Some(moves) = MOVES.get().copied() else {
         return;
      };
      let Some(at) = data.addr().checked_sub(1) else {
         return;
      };
      // SAFETY: this listener's live hitbox, whose `bounds` is an origin then
      // a size, two `f32` each, at the offset `sigs` decoded.
      let bounds = unsafe {
         hitbox
            .cast::<u8>()
            .add(moves.hitbox_bounds)
            .cast::<[f32; 4]>()
            .read_unaligned()
      };
      if !bounds.iter().all(|value| value.is_finite()) {
         return;
      }
      let over = modal::hovered(hitbox, window);
      let mut hover = HOVER.lock().unwrap_or_else(PoisonError::into_inner);
      // the rail starts at the window's left edge.
      let inset = Some(bounds[0].clamp(4.0, 32.0));
      let moved_inset = hover.inset != inset;
      hover.inset = inset;
      let was = hover.tile;
      if over {
         hover.tile = Some((at, bounds));
      } else if was.is_some_and(|(tile, _)| tile == at) {
         hover.tile = None;
      }
      let changed = hover.tile != was;
      drop(hover);
      if changed {
         modal::refresh_overlays();
      }
      if moved_inset {
         crate::server_list::invalidate();
      }
   });
}

/// Rust ABI like [`press`].
unsafe fn away_press(
   _data: *const u8,
   _event: *mut u8,
   phase: u8,
   _hitbox: *const c_void,
   _window: *const c_void,
   app: *mut u8,
) {
   let _ = std::panic::catch_unwind(|| {
      if phase == modal::PHASE_BUBBLE {
         // SAFETY: GPUI hands mouse listeners the live `&mut App`.
         unsafe { modal::stop_propagation(app) };
         close_menu();
      }
   });
}
