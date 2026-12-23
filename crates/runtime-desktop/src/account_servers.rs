//! Other signed-in accounts' servers around the server list's own.
//!
//! Every account has its place in the list, the one on screen too, so the
//! accounts above it are drawn before Discord's own servers and the rest after
//! them, and switching moves nothing. The order is kept in a file.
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
         AtomicU32,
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
use phoenix_sigs::{
   layout,
   locate::scroll::MouseMove,
};
use phoenix_themes::Color;

use crate::{
   gpui::{
      self,
      RawAnyElement,
      RawDiv,
      RcFnVtbl,
      SharedString,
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
   tween::Tween,
};

const REREAD: Duration = Duration::from_secs(5);
/// A server's icon, in px at 100% zoom as every size drawn in the list.
const SERVER_PX: f32 = 40.0;
/// A closed folder, or an open one's header.
const FOLDER_PX: f32 = 48.0;
/// Both are squares with this much rounding.
const ICON_RADIUS: f32 = 16.0;
/// A closed folder's first four servers, from its top left: how wide they are,
/// how far from its edge and from one another, and their rounding, more in the
/// folder's own corners.
const MINI_PX: f32 = 19.0;
const MINI_EDGE: f32 = 4.0;
const MINI_STEP: f32 = 21.0;
const MINI_RADIUS: f32 = 4.0;
const MINI_CORNER: f32 = 13.0;
/// What an open folder leaves under its last server.
const FOLDER_BOTTOM: f32 = 4.0;
/// How much of a folder's color shows, closed and open.
const FOLDER_TINT: f32 = 0.4;
const FOLDER_OPEN_TINT: f32 = 0.15;
/// The color Discord gives a folder's glyph without one of its own, and
/// takes as none.
const BLURPLE: u32 = 0x58_65F2;
/// The list's width before a move measures it.
const RAIL_PX: f32 = 72.0;
/// The divider before each account's servers.
const DIVIDER_PX: f32 = 2.0;
const PILL_WIDTH: f32 = 4.0;
/// The pill's height for an unread server, and one under the pointer.
const PILL_PX: f32 = 8.0;
const PILL_HOVER_PX: f32 = 20.0;
/// How long Discord's folders and pills take to change.
const FOLDER_TIME: Duration = Duration::from_millis(150);
const PILL_TIME: Duration = Duration::from_millis(200);
/// How long a server without an icon takes to light up under the pointer.
const FACE_TIME: Duration = Duration::from_millis(150);
const BADGE_PX: f32 = 16.0;
const BADGE_RING: f32 = 3.0;
/// Discord's red for ping counts, darker than the theme's danger color.
const PING_RED: Color = Color::rgb(0xDA, 0x37, 0x3C);
const DISCORD_CDN: &str = "https://cdn.discordapp.com";
/// `AlignItems::Center`, and `JustifyContent::Center`.
const CENTER: u8 = 4;
const CURSOR_POINTING_HAND: u8 = 5;
const POSITION_ABSOLUTE: u8 = 1;
/// How large a server's letters are by how many there are, the last for any
/// more, on a tile and in a closed folder.
const LETTERS_PX: [f32; 7] = [18.0, 18.0, 16.0, 16.0, 14.0, 12.0, 10.0];
const MINI_LETTERS_PX: [f32; 7] = [12.0, 12.0, 10.0, 10.0, 8.0, 6.0, 4.0];
const FOLDER_SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\"><path \
                          fill=\"#ffffff\" d=\"M2 6.5A2.5 2.5 0 0 1 4.5 4h4.3a2 2 0 0 1 1.4.6L12 \
                          6.4h7.5A2.5 2.5 0 0 1 22 8.9v8.6a2.5 2.5 0 0 1-2.5 2.5h-15A2.5 2.5 0 0 \
                          1 2 17.5Z\"/></svg>";
/// How wide a tooltip's text gets before it wraps.
const TIP_WIDTH: f32 = 190.0;
/// Discord's server badge in a tooltip.
const TIP_BADGE_PX: f32 = 18.0;

#[derive(PartialEq, Eq)]
struct Server {
   id:       u64,
   name:     String,
   /// Its picture's address, without a size.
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

/// The servers of the accounts above the one on screen, and of those below it,
/// and the unread DMs of them all.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Part {
   Above,
   Below,
   Dms,
}

impl Part {
   /// The parts with servers.
   pub const BOTH: [Self; 2] = [Self::Above, Self::Below];
   pub const ALL: [Self; 3] = [Self::Above, Self::Below, Self::Dms];
}

/// A server or folder of an account, by its place among them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spot {
   pub user:  u64,
   pub entry: usize,
}

/// The entry a part goes with, whether before it, and how far that is from the
/// list's end.
type Carrier = Option<(usize, bool, usize)>;

/// What a render of the server list finds: the list it drew last, that one
/// with these servers on other entries, or another one.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Begun {
   Same,
   Moved,
   Fresh,
}

struct Known {
   at:       Option<Instant>,
   reading:  bool,
   /// Every account that runs, in the list's order.
   accounts: Vec<Account>,
   /// The account on screen, as Discord's own store has it.
   user:     u64,
   owners:   BTreeMap<u64, u64>,
}

static KNOWN: Mutex<Known> = Mutex::new(Known {
   at:       None,
   reading:  false,
   accounts: Vec::new(),
   user:     0,
   owners:   BTreeMap::new(),
});
/// The accounts read last and the one on screen, for the next frame to take:
/// a frame places the list by them and draws them later, so they stay the
/// same in between.
static READ: Mutex<Option<(Vec<Account>, u64)>> = Mutex::new(None);
/// The accounts' order, by user, signed out ones too. Empty before it is read.
static ORDER: Mutex<Vec<u64>> = Mutex::new(Vec::new());
/// The accounts the other windows show, which this frame leaves out.
static ELSEWHERE: Mutex<Vec<u64>> = Mutex::new(Vec::new());
/// The list drawn last and the account it is of.
static SHOWN: Mutex<Shown> = Mutex::new(Shown::NONE);
/// The entries the parts could go with, as the list was last seen.
static AROUND: Mutex<[Carrier; 3]> = Mutex::new([None; 3]);
/// Since when the list has no servers, which a new one has none of at first.
static EMPTY: Mutex<Option<Instant>> = Mutex::new(None);
/// Whether the list drawn is in its first frame.
static FIRST_FRAME: AtomicBool = AtomicBool::new(false);
/// The server pressed last, which opens with a switch to its account.
static PRESSED: Mutex<Option<(Spot, Instant)>> = Mutex::new(None);
/// How far from the list's end the entry carrying each part is.
static CARRIERS: [AtomicUsize; 3] = [const { AtomicUsize::new(usize::MAX) }; 3];
/// Whether the account on screen has servers for the others to go around.
static HAS_TILES: AtomicBool = AtomicBool::new(true);
/// The account last switched to, 0 before any switch.
static FRONT: AtomicU64 = AtomicU64::new(0);
/// The tile a press landed on, by the index its listeners carry, which opens
/// when the button comes up over it as Discord's own do, or 0.
static ARMED: AtomicUsize = AtomicUsize::new(0);
/// Whether the tiles hear the button come up, else they open on the press.
static RELEASES: AtomicBool = AtomicBool::new(false);
/// The folders opened in place, by key.
static OPEN: Mutex<BTreeSet<u64>> = Mutex::new(BTreeSet::new());
/// What each part's tiles drawn last open, by the index their press carries.
static TILES: Mutex<[Vec<Target>; 3]> = Mutex::new([const { Vec::new() }; 3]);
/// The tile under the pointer, by the tiles' mouse-move listeners.
static HOVER: Mutex<Option<Target>> = Mutex::new(None);
/// Discord's zoom and the list's width at 100%, as `f32` bits, which the same
/// listeners measure off the tile they are on. 0 before.
static ZOOM: AtomicU32 = AtomicU32::new(0);
/// Whether the zoom is Discord's own number, not one measured.
static ZOOM_READ: AtomicBool = AtomicBool::new(false);
/// How many pixels of the screen one of the window's is, as `f32` bits.
static PIXELS: AtomicU32 = AtomicU32::new(0);
static RAIL: AtomicU32 = AtomicU32::new(0);
/// Where the list has each part, once it measured it.
static PLACE: Mutex<[Option<Place>; 3]> = Mutex::new([None; 3]);
static MOVES: OnceLock<MouseMove> = OnceLock::new();

/// Where these servers start in the list, how much of it is on screen and how
/// far it is scrolled, in window pixels.
#[derive(Clone, Copy)]
struct Place {
   start:    f64,
   shown:    f64,
   scrolled: f64,
}

/// A window's own state of the list, see [`crate::rail_views`].
pub struct View {
   shown:       Shown,
   around:      [Carrier; 3],
   empty:       Option<Instant>,
   first_frame: bool,
   pressed:     Option<(Spot, Instant)>,
   carriers:    [usize; 3],
   has_tiles:   bool,
   armed:       usize,
   tiles:       [Vec<Target>; 3],
   hover:       Option<Target>,
   rail:        u32,
   place:       [Option<Place>; 3],
   motion:      Motion,
   focus:       Vec<(Target, FocusHandle)>,
}

impl View {
   /// The account the list is of, 0 before it drew.
   pub const fn account(&self) -> u64 {
      self.shown.user
   }
}

impl Default for View {
   fn default() -> Self {
      Self {
         shown:       Shown::NONE,
         around:      [None; 3],
         empty:       None,
         first_frame: false,
         pressed:     None,
         carriers:    [usize::MAX; 3],
         has_tiles:   true,
         armed:       0,
         tiles:       [const { Vec::new() }; 3],
         hover:       None,
         rail:        0,
         place:       [None; 3],
         motion:      Motion {
            frame:   None,
            heights: [None; 3],
            folders: BTreeMap::new(),
            pills:   BTreeMap::new(),
            faces:   BTreeMap::new(),
         },
         focus:       Vec::new(),
      }
   }
}

/// Trades the state held here for `view`'s.
pub fn swap(view: &mut View) {
   fn trade<T>(held: &Mutex<T>, view: &mut T) {
      std::mem::swap(&mut *held.lock().unwrap_or_else(PoisonError::into_inner), view);
   }
   trade(&SHOWN, &mut view.shown);
   trade(&AROUND, &mut view.around);
   trade(&EMPTY, &mut view.empty);
   trade(&PRESSED, &mut view.pressed);
   trade(&TILES, &mut view.tiles);
   trade(&HOVER, &mut view.hover);
   trade(&PLACE, &mut view.place);
   trade(&MOTION, &mut view.motion);
   trade(&FOCUS, &mut view.focus);
   view.first_frame = FIRST_FRAME.swap(view.first_frame, Ordering::Relaxed);
   view.has_tiles = HAS_TILES.swap(view.has_tiles, Ordering::Relaxed);
   view.armed = ARMED.swap(view.armed, Ordering::AcqRel);
   view.rail = RAIL.swap(view.rail, Ordering::Relaxed);
   for (held, carrier) in CARRIERS.iter().zip(&mut view.carriers) {
      *carrier = held.swap(*carrier, Ordering::AcqRel);
   }
}

struct Shown {
   rail:     usize,
   user:     u64,
   /// When another account came on screen without another list yet.
   switched: Option<Instant>,
   /// What the list was when its servers last told whose it is, and when.
   told:     Option<(Look, Instant)>,
}

impl Shown {
   const NONE: Self = Self {
      rail:     0,
      user:     0,
      switched: None,
      told:     None,
   };
}

/// How many entries a list has, and the account last switched to.
type Look = (usize, u64);

/// How far each folder is open, from 0 to 1, each tile's pill, how much it
/// shows and its height, and how far each server without an icon is lit.
struct Motion {
   /// When the frame being drawn began, so all of it agrees.
   frame:   Option<Instant>,
   /// How tall the list has each part.
   heights: [Option<f32>; 3],
   folders: BTreeMap<u64, Tween>,
   pills:   BTreeMap<Target, [Tween; 2]>,
   faces:   BTreeMap<Target, Tween>,
}

static MOTION: Mutex<Motion> = Mutex::new(Motion {
   frame:   None,
   heights: [None; 3],
   folders: BTreeMap::new(),
   pills:   BTreeMap::new(),
   faces:   BTreeMap::new(),
});

struct Tip {
   label: String,
   badge: Option<Badge>,
   below: Option<Note>,
}

/// The line under a tooltip's name.
#[derive(Clone, Copy)]
enum Note {
   Muted,
   /// The account something is on.
   Account(u64),
}

/// A tile, on another account's server, folder or DM.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Target {
   Server { user: u64, guild: u64 },
   Folder(u64),
   Dm { user: u64, channel: u64 },
}

/// What a row of a menu does.
#[derive(Clone, Copy)]
pub enum Action {
   /// Opens the server with `user`, or where it is without a switch.
   Open { user: Option<u64>, guild: u64 },
   OpenDm { user: u64, channel: u64 },
   Copy(u64),
   /// Marks an account's server read.
   Read { user: u64, guild: u64 },
   ReadDm { user: u64, channel: u64 },
   Folder(u64),
   /// Moves an account's servers past the account above or below.
   Move { user: u64, up: bool },
}

/// Finds the mouse-move listeners that light the tiles up, and Discord's tiles
/// and tooltips.
pub fn install(ix: &crate::located::LazyIndex<'_>) {
   crate::headers::locate_chrome_scale(ix);
   match crate::located::get("scroll::mouse_move", || {
      phoenix_sigs::locate::scroll::mouse_move(ix)
   }) {
      Ok(moves) => {
         let _ = MOVES.set(moves);
      },
      Err(err) => log::warn!("account servers: {err}, servers don't light up"),
   }
   #[cfg(x86_desktop)]
   match crate::located::RAIL_TOOLTIP
      .get(ix)
      .and_then(|tip| Ok((tip, crate::located::RAIL_FOCUS.get(ix)?)))
   {
      // SAFETY: the locators found the functions of these signatures.
      Ok((tip, focus)) => unsafe {
         let _ = ATTACH.set((
            std::mem::transmute::<usize, AttachFn>(tip),
            std::mem::transmute::<usize, FocusFn>(focus),
         ));
      },
      Err(err) => log::warn!("account servers: {err}, servers have no tooltips"),
   }
   #[cfg(x86_desktop)]
   match crate::located::RAIL_TILE
      .get(ix)
      .and_then(|tile| Ok((tile, crate::located::ELEMENT_LAYOUT.get(ix)?.names[0])))
   {
      // SAFETY: the locator found the function of `TileFn`'s signature.
      Ok((tile, name)) => {
         let _ = TILE.set((unsafe { std::mem::transmute::<usize, TileFn>(tile) }, name));
      },
      Err(err) => log::warn!("account servers: {err}, drawing tiles of our own"),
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
      crate::account_dms::reread();
      crate::server_list::invalidate();
   }
}

/// Whose the account last switched to is, `None` before any switch or while it
/// is not known.
pub fn front_identity() -> Option<servers::Identity> {
   match FRONT.load(Ordering::Acquire) {
      0 => None,
      user => servers::identity_of_user(user),
   }
}

/// The first signed-in account whose server `guild` is.
pub fn owner(guild: u64) -> Option<u64> {
   KNOWN
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .owners
      .get(&guild)
      .copied()
}

/// The account the list drawn last is of.
pub fn shown_account() -> u64 {
   SHOWN.lock().unwrap_or_else(PoisonError::into_inner).user
}

/// Whether any other account has servers in the list.
pub fn drawn() -> bool {
   Part::BOTH.into_iter().any(|part| tall(part) > 0.0)
}

/// Begins a frame of the list, finding which account's it is and which of its
/// entries the others' servers are drawn with.
///
/// # Safety
///
/// `rail` is the live `Rail` on the UI thread.
pub unsafe fn begin(rail: *const u8) -> Begun {
   take_read();
   refresh();
   let now = Instant::now();
   MOTION.lock().unwrap_or_else(PoisonError::into_inner).frame = Some(now);
   let zoomed = read_zoom();
   // SAFETY: as the caller promises.
   let fresh = unsafe { shows(rail) };
   let elsewhere = crate::rail_views::elsewhere();
   if fresh && !elsewhere.is_empty() {
      // the others leave out another account now.
      crate::server_list::invalidate();
   }
   crate::account_dms::step(shown_account(), &elsewhere, now, fresh);
   *ELSEWHERE.lock().unwrap_or_else(PoisonError::into_inner) = elsewhere;
   if crate::account_dms::moving(now) {
      crate::server_list::invalidate();
   }
   FIRST_FRAME.store(fresh, Ordering::Relaxed);
   if fresh {
      *EMPTY.lock().unwrap_or_else(PoisonError::into_inner) = None;
   }
   // SAFETY: as the caller promises.
   let moved = carry(unsafe { carriers(rail) }) || zoomed;
   if fresh {
      Begun::Fresh
   } else if moved {
      Begun::Moved
   } else {
      Begun::Same
   }
}

/// Has the parts drawn with `carriers`, and whether those are others than
/// before.
fn carry(mut carriers: [Carrier; 3]) -> bool {
   /// How long an account may take to show its servers.
   const LOADING: Duration = Duration::from_millis(300);
   *AROUND.lock().unwrap_or_else(PoisonError::into_inner) = carriers;
   let mut empty = EMPTY.lock().unwrap_or_else(PoisonError::into_inner);
   let mut tiles = true;
   if carriers[0].is_some() {
      *empty = None;
   } else if empty.get_or_insert_with(Instant::now).elapsed() < LOADING {
      carriers = [None; 3];
      crate::server_list::invalidate();
   } else {
      tiles = false;
   }
   drop(empty);
   HAS_TILES.store(tiles, Ordering::Relaxed);
   let mut moved = false;
   for (part, carrier) in Part::ALL.into_iter().zip(carriers) {
      // a DM comes and goes without the whole list measured again.
      let carrier = carrier.filter(|_| part == Part::Dms || tall(part) > 0.0);
      crate::unread_pills::carried(part, carrier.map(|(at, before, _)| (at, before)));
      let from_end = carrier.map_or(usize::MAX, |(.., from_end)| from_end);
      let was = CARRIERS[part as usize].swap(from_end, Ordering::AcqRel);
      moved |= was != from_end;
   }
   moved
}

/// The entry each part goes with, whether before it, and how far that is from
/// the list's end, as a dm above them shifts every index. The DMs go before
/// the divider over the servers, which Discord's own are right above. Without
/// servers of its own, the others' go under Home.
///
/// Discord gives the entries of servers and folders a height of its own, so
/// only the ones around them make room for more.
///
/// # Safety
///
/// As [`begin`].
unsafe fn carriers(rail: *const u8) -> [Carrier; 3] {
   const HOME: (usize, bool, usize) = (0, false, usize::MAX - 1);
   // SAFETY: as the caller promises.
   let (first, after) = unsafe {
      (crate::folder_column::first_tile(rail), crate::folder_column::after_tiles(rail))
   };
   let above = first.and_then(|(at, count)| Some((at.checked_sub(1)?, count - at + 1)));
   [
      above.map(|(at, from_end)| (at, false, from_end)),
      Some(after.map_or(HOME, |(at, before, count)| (at, before, count - at))),
      Some(above.map_or(HOME, |(at, from_end)| (at, at > 0, from_end))),
   ]
}

/// Has the parts drawn with the entries the list has now, which its render
/// changes after [`begin`], and whether it measured others for them.
///
/// # Safety
///
/// As [`begin`].
pub unsafe fn follow(rail: *const u8) -> bool {
   // SAFETY: as the caller promises.
   let carriers = unsafe { carriers(rail) };
   if *AROUND.lock().unwrap_or_else(PoisonError::into_inner) == carriers {
      return false;
   }
   // nothing is measured yet in a list's first frame.
   carry(carriers) && !FIRST_FRAME.load(Ordering::Relaxed)
}

/// The server whose press brought the account on screen.
pub fn pressed() -> Option<Spot> {
   /// How long a switch may take.
   const SWITCH: Duration = Duration::from_secs(5);
   let (spot, at) = PRESSED.lock().unwrap_or_else(PoisonError::into_inner).take()?;
   (spot.user == shown_account() && at.elapsed() < SWITCH).then_some(spot)
}

/// Notes the server pressed, to hold the list by.
fn press_noted(user: u64, guild: u64) {
   let entry = KNOWN
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .accounts
      .iter()
      .find(|account| account.user == user)
      .and_then(|account| {
         account.entries.iter().position(|entry| match entry {
            Entry::Server(server) => server.id == guild,
            Entry::Folder { servers, .. } => servers.iter().any(|server| server.id == guild),
         })
      });
   *PRESSED.lock().unwrap_or_else(PoisonError::into_inner) =
      entry.map(|entry| (Spot { user, entry }, Instant::now()));
}

/// Whether an entry on screen leaves no room for the part it is drawn with,
/// which would then lie over the entries after it.
///
/// # Safety
///
/// As [`crate::unread_pills::place`].
pub unsafe fn squeezed(rail: *const u8) -> bool {
   Part::ALL.into_iter().any(|part| {
      let height = tall(part);
      // SAFETY: as the caller promises.
      height > 0.0
         && unsafe { crate::unread_pills::squeezed(rail, part, f64::from(height * zoom())) }
   })
}

/// The account whose list `rail` is, by the servers in it, or `None` while it
/// has none.
///
/// # Safety
///
/// As [`begin`].
unsafe fn account_of(rail: *const u8) -> Option<u64> {
   let known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
   let servers: Vec<(u64, BTreeSet<u64>)> = known
      .accounts
      .iter()
      .map(|account| {
         let ids = account.entries.iter().flat_map(Entry::servers).map(|server| server.id);
         (account.user, ids.collect())
      })
      .collect();
   drop(known);
   // SAFETY: as the caller promises.
   let listed = unsafe {
      crate::folder_toggle::servers(rail, |id| servers.iter().any(|(_, ids)| ids.contains(&id)))
   };
   let shown = shown_account();
   let front = FRONT.load(Ordering::Acquire);
   closest(&listed, &servers, [shown, front])
}

/// The account with the servers most like `listed`, the first of `likely` it
/// may be when several are.
fn closest(
   listed: &BTreeSet<u64>,
   accounts: &[(u64, BTreeSet<u64>)],
   likely: [u64; 2],
) -> Option<u64> {
   let differs = |ids: &BTreeSet<u64>| listed.symmetric_difference(ids).count();
   let least = accounts
      .iter()
      .filter(|(_, ids)| !listed.is_disjoint(ids))
      .map(|(_, ids)| differs(ids))
      .min()?;
   let same = || accounts.iter().filter(|(_, ids)| differs(ids) == least).map(|&(user, _)| user);
   likely.into_iter().find(|&user| same().any(|held| held == user)).or_else(|| same().next())
}

/// Notes the list at `rail` as the one on screen, and whether it is another
/// one than before, or another account's.
///
/// # Safety
///
/// As [`begin`].
unsafe fn shows(rail: *const u8) -> bool {
   /// How long the last account's list may still draw after a switch.
   const LINGER: Duration = Duration::from_millis(300);
   /// How long its servers are taken to be the same.
   const TELL: Duration = Duration::from_secs(1);
   // SAFETY: as the caller promises.
   let look = (unsafe { crate::folder_column::entries(rail) }, FRONT.load(Ordering::Acquire));
   let (last, told) = {
      let shown = SHOWN.lock().unwrap_or_else(PoisonError::into_inner);
      (shown.user, shown.told.filter(|_| shown.rail == rail.addr()))
   };
   let mut now_told = told;
   let user = match told {
      Some((held, at)) if held == look && at.elapsed() < TELL => Some(last),
      _ => {
         // SAFETY: as the caller promises.
         let user = unsafe { account_of(rail) };
         if user.is_some() {
            now_told = Some((look, Instant::now()));
         }
         // a list with no servers for a moment is still the same account's.
         user.or_else(|| told.filter(|(held, _)| held.1 == look.1).map(|_| last))
      },
   };
   let rail = rail.addr();
   let front = user.unwrap_or_else(|| match FRONT.load(Ordering::Acquire) {
      0 => KNOWN.lock().unwrap_or_else(PoisonError::into_inner).user,
      user => user,
   });
   let mut shown = SHOWN.lock().unwrap_or_else(PoisonError::into_inner);
   if shown.rail == rail && shown.user == front {
      shown.switched = None;
      shown.told = now_told;
      return false;
   }
   if shown.rail == rail && user.is_none() {
      let since = *shown.switched.get_or_insert_with(Instant::now);
      if shown.user != 0 && since.elapsed() < LINGER {
         // drawn again until then, in case no other list comes.
         crate::server_list::invalidate();
         return false;
      }
   }
   *shown = Shown {
      rail,
      user: front,
      switched: None,
      told: now_told,
   };
   true
}

/// Has the folders of the account on screen open in its own list as they were
/// among the others' servers, and the other way around.
///
/// # Safety
///
/// `rail` and `cx` are the list render's live `Rail` and `Context<Rail>`.
pub unsafe fn match_folders(rail: *mut u8, cx: *mut c_void, fresh: bool) {
   /// Set once a list was drawn, whose folders Discord opened itself.
   static DRAWN: AtomicBool = AtomicBool::new(false);
   let user = shown_account();
   let keys: BTreeSet<u64> = KNOWN
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .accounts
      .iter()
      .filter(|account| account.user == user)
      .flat_map(|account| &account.entries)
      .filter_map(|entry| match entry {
         Entry::Folder { key, .. } => Some(*key),
         Entry::Server(_) => None,
      })
      .collect();
   if keys.is_empty() {
      return;
   }
   // SAFETY: as the caller promises.
   let mut folders = unsafe { crate::folder_toggle::folders(rail) };
   folders.retain(|(id, _)| keys.contains(id));
   let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
   if DRAWN.swap(true, Ordering::AcqRel) && fresh {
      let flips: Vec<(u64, bool)> = folders
         .into_iter()
         .filter(|&(id, is_open)| open.contains(&id) != is_open)
         .map(|(id, is_open)| (id, !is_open))
         .collect();
      drop(open);
      // SAFETY: as the caller promises.
      unsafe { crate::folder_toggle::set_folders(rail, cx, &flips) };
      return;
   }
   let mut motion = MOTION.lock().unwrap_or_else(PoisonError::into_inner);
   for (id, is_open) in folders {
      if is_open {
         open.insert(id);
      } else {
         open.remove(&id);
      }
      motion.folders.remove(&id);
   }
   drop((open, motion));
}

/// Whether any tile still moves, once they were drawn.
pub fn moving() -> bool {
   let motion = MOTION.lock().unwrap_or_else(PoisonError::into_inner);
   let now = motion.frame.unwrap_or_else(Instant::now);
   if crate::account_dms::moving(now) {
      return true;
   }
   let marks = motion.pills.values().flatten().chain(motion.faces.values());
   motion.folders.values().chain(marks).any(|part| !part.settled(now))
}

/// How much taller `part` is drawn this frame than the list has it, in window
/// pixels.
pub fn grown(part: Part) -> f32 {
   let height = tall(part);
   // the gap above them.
   let height = if height > 0.0 { height + gap() } else { 0.0 };
   let mut motion = MOTION.lock().unwrap_or_else(PoisonError::into_inner);
   let was = motion.heights[part as usize].replace(height);
   drop(motion);
   was.map_or(0.0, |was| (height - was) * zoom())
}

fn measured(cell: &AtomicU32) -> Option<f32> {
   Some(f32::from_bits(cell.load(Ordering::Relaxed))).filter(|&value| value > 0.0)
}

/// Keeps a measured `value`, and whether it changed by more than rounding.
fn remember(cell: &AtomicU32, value: f32) -> bool {
   let changed = measured(cell).is_none_or(|was| (was - value).abs() > was * 0.02);
   if changed {
      cell.store(value.to_bits(), Ordering::Relaxed);
   }
   changed
}

/// Discord's zoom, 1 at 100%.
pub fn zoom() -> f32 {
   measured(&ZOOM).unwrap_or(1.0)
}

/// Reads Discord's zoom and the screen's pixels for a frame, and whether the
/// zoom is another one than before.
fn read_zoom() -> bool {
   let pixels = phoenix_ui_desktop::window_scale()
      .unwrap_or(if cfg!(target_os = "macos") { 2.0 } else { 1.0 });
   PIXELS.store(pixels.to_bits(), Ordering::Relaxed);
   let Some(zoom) = crate::headers::chrome_scale().filter(|&zoom| zoom > 0.0) else {
      return false;
   };
   ZOOM_READ.store(true, Ordering::Relaxed);
   ZOOM.swap(zoom.to_bits(), Ordering::Relaxed) != zoom.to_bits()
}

/// `px` at 100% zoom as Discord's list has it. Rems follow the chat's font
/// size too, which the list doesn't.
fn zoomed(px: f32) -> u64 {
   if ZOOM_READ.load(Ordering::Relaxed) {
      gpui_px(px * zoom())
   } else {
      gpui::zoomed(px)
   }
}

/// The smallest size Discord's servers have pictures in that still fills `px`
/// at 100% zoom, as one much larger looks jagged when it is drawn smaller.
fn picture_size(px: f32) -> u32 {
   const SIZES: [u16; 17] =
      [16, 20, 22, 24, 28, 32, 40, 44, 48, 56, 60, 64, 80, 96, 100, 128, 160];
   let needed = px * zoom() * measured(&PIXELS).unwrap_or(1.0);
   // 44.000002 is 44.
   let size = SIZES.into_iter().find(|&size| f32::from(size) + 0.1 >= needed);
   u32::from(size.unwrap_or(256))
}

/// The list's width at 100% zoom.
fn rail() -> f32 {
   measured(&RAIL).unwrap_or(RAIL_PX)
}

/// What Discord leaves between its tiles, and above an open folder's first
/// server, which come with the list's width.
fn spacing() -> (f32, f32) {
   match rail() {
      width if width < 68.0 => (6.0, 2.0),
      width if width > 76.0 => (10.0, 6.0),
      _ => (8.0, 4.0),
   }
}

/// The gap between the list's tiles.
pub fn gap() -> f32 {
   spacing().0
}

/// Where `part` starts in the list and how much of the list is on screen, in
/// window pixels, once the list measured it.
///
/// # Safety
///
/// As [`crate::unread_pills::place`].
pub unsafe fn place(rail: *const u8, part: Part) -> Option<(f64, f64)> {
   let height = tall(part);
   if height <= 0.0 {
      return None;
   }
   // SAFETY: as the caller promises.
   unsafe { crate::unread_pills::place(rail, part, f64::from(height * zoom())) }
}

/// Notes where the list has each part, so only the tiles near the screen are
/// drawn.
pub fn placed(at: [Option<(f64, f64)>; 3]) {
   *PLACE.lock().unwrap_or_else(PoisonError::into_inner) = at.map(|at| {
      at.map(|(start, shown)| {
         Place {
            start,
            shown,
            scrolled: start,
         }
      })
   });
}

/// Notes how far the list is scrolled as it draws them.
pub fn scrolled(to: Option<f64>) {
   for place in PLACE.lock().unwrap_or_else(PoisonError::into_inner).iter_mut() {
      match (to, place.as_mut()) {
         (Some(to), Some(place)) => place.scrolled = to,
         _ => *place = None,
      }
   }
}

/// What of `part` to draw, from its start at 100% zoom: what is on screen, and
/// as much again on either side.
fn near(part: Part) -> (f32, f32) {
   let place = PLACE.lock().unwrap_or_else(PoisonError::into_inner)[part as usize];
   place.map_or((f32::MIN, f32::MAX), |place| {
      let zoom = f64::from(zoom());
      #[expect(clippy::cast_possible_truncation, reason = "list offsets fit an f32's pixels")]
      let at = |px: f64| (px / zoom) as f32;
      let top = place.scrolled - place.start;
      (at(top - place.shown), at(place.shown.mul_add(2.0, top)))
   })
}

/// When the frame being drawn began.
fn frame() -> Instant {
   MOTION
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .frame
      .unwrap_or_else(Instant::now)
}

/// How far folder `key` is open, which only a press animates.
fn share(key: u64, open: bool) -> f32 {
   let now = frame();
   MOTION
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .folders
      .get(&key)
      .map_or(if open { 1.0 } else { 0.0 }, |share| share.at(now))
}

/// How tall a folder's servers stand under its header once it is open.
fn servers_height(servers: &[Server]) -> f32 {
   #[expect(clippy::cast_precision_loss, reason = "an account's servers")]
   let count = servers.len() as f32;
   let (gap, top) = spacing();
   count.mul_add(SERVER_PX + gap, top + FOLDER_BOTTOM - gap)
}

/// How tall `part` stands as [`section`] draws it, and where each of its tiles
/// with a ping starts, in window pixels, or `None` with no pings.
pub fn pinged(part: Part) -> Option<(f32, Vec<f32>)> {
   let Laid {
      height,
      mut pinged,
      ..
   } = laid_out(part);
   let zoom = zoom();
   for at in &mut pinged {
      *at *= zoom;
   }
   (!pinged.is_empty()).then_some((height * zoom, pinged))
}

/// How tall `part` stands at 100% zoom, 0 with no servers in it.
pub fn tall(part: Part) -> f32 {
   laid_out(part).height
}

/// Where each server and folder in `part` starts, in window pixels.
pub fn starts(part: Part) -> Vec<(Spot, f64)> {
   let zoom = zoom();
   laid_out(part)
      .starts
      .into_iter()
      .map(|(spot, at)| (spot, f64::from(at * zoom)))
      .collect()
}

/// The entry `part` is drawn with, once it is under the list's entries' count.
///
/// # Safety
///
/// `rail` is the live `Rail`.
pub unsafe fn carrier(rail: *const u8, part: Part) -> Option<usize> {
   let (at, _) = crate::unread_pills::carrier(part)?;
   // SAFETY: as the caller promises.
   (at < unsafe { crate::folder_column::entries(rail) }).then_some(at)
}

/// A part's layout at 100% zoom.
struct Laid {
   height: f32,
   /// Where the tiles with a ping start.
   pinged: Vec<f32>,
   /// Where each server and folder starts.
   starts: Vec<(Spot, f32)>,
}

/// What a part holds, top to bottom.
enum Row<'known> {
   Divider,
   Entry(&'known Account, &'known Entry),
}

/// `part`'s rows, its accounts apart from one another and from the servers of
/// the one on screen.
fn rows(known: &Known, part: Part) -> Vec<Row<'_>> {
   let shown = shown_account();
   let front = known.accounts.iter().position(|account| account.user == shown);
   let split = HAS_TILES.load(Ordering::Relaxed);
   let elsewhere = ELSEWHERE.lock().unwrap_or_else(PoisonError::into_inner);
   let mut rows = Vec::new();
   for (at, account) in known.accounts.iter().enumerate() {
      let above = split && front.is_some_and(|front| at < front);
      let left_out = account.user == shown || elsewhere.contains(&account.user);
      if left_out || account.entries.is_empty() || above != (part == Part::Above) {
         continue;
      }
      if part == Part::Below {
         rows.push(Row::Divider);
      }
      rows.extend(account.entries.iter().map(|entry| Row::Entry(account, entry)));
      if part == Part::Above {
         rows.push(Row::Divider);
      }
   }
   drop(elsewhere);
   rows
}

/// The DMs' layout, each with the gap over it but the first.
fn laid_out_dms() -> Laid {
   let gap = gap();
   let mut height = 0.0;
   let mut pinged = Vec::new();
   for share in crate::account_dms::shares(frame()) {
      height = share.mul_add(SERVER_PX + gap, height);
      pinged.push((height - SERVER_PX - gap).max(0.0));
   }
   Laid {
      height: (height - gap).max(0.0),
      pinged,
      starts: Vec::new(),
   }
}

fn laid_out(part: Part) -> Laid {
   if part == Part::Dms {
      return laid_out_dms();
   }
   let (gap, folder_top) = spacing();
   let known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
   let open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
   let mut laid = Laid {
      height: 0.0,
      pinged: Vec::new(),
      starts: Vec::new(),
   };
   for row in rows(&known, part) {
      if laid.height > 0.0 {
         laid.height += gap;
      }
      let at = laid.height;
      let Row::Entry(account, entry) = row else {
         laid.height += DIVIDER_PX;
         continue;
      };
      let user = account.user;
      let place = match laid.starts.last() {
         Some((last, _)) if last.user == user => last.entry + 1,
         _ => 0,
      };
      laid.starts.push((Spot { user, entry: place }, at));
      laid.height += match entry {
         Entry::Server(server) => {
            if server.mentions > 0 {
               laid.pinged.push(at);
            }
            SERVER_PX
         },
         Entry::Folder { key, servers, .. } => {
            let is_open = open.contains(key);
            if is_open {
               let mut below = at + FOLDER_PX + folder_top;
               for server in servers {
                  if server.mentions > 0 {
                     laid.pinged.push(below);
                  }
                  below += SERVER_PX + gap;
               }
            } else if servers.iter().any(|server| server.mentions > 0) {
               laid.pinged.push(at);
            }
            share(*key, is_open).mul_add(servers_height(servers), FOLDER_PX)
         },
      };
   }
   drop((open, known));
   laid
}

/// A part as it is being drawn into the list's column.
struct Drawing {
   part:   Part,
   window: *mut c_void,
   tiles:  Vec<Target>,
   /// Where the next tile starts, and what is near enough the screen to draw.
   at:     f32,
   near:   (f32, f32),
}

impl Drawing {
   /// Room `height` tall in place of what is too far off the screen to draw,
   /// with the `tiles` it stands for still counted.
   fn far(&mut self, height: f32, tiles: impl IntoIterator<Item = Target>) -> Option<RawDiv> {
      if self.at + height >= self.near.0 && self.at <= self.near.1 {
         return None;
      }
      let mut room = raw_div()?;
      style_div(&mut room, |s| {
         s.length(s.at.size[0], zoomed(FOLDER_PX));
         s.length(s.at.size[1], zoomed(height));
         s.float(s.at.flex_shrink, 0.0);
      });
      self.tiles.extend(tiles);
      Some(room)
   }

   /// `server`'s tile, or room for it.
   fn server(&mut self, user: u64, server: &Server) -> Option<RawDiv> {
      let target = Target::Server {
         user,
         guild: server.id,
      };
      self.far(SERVER_PX, [target]).or_else(|| server_tile(target, server, self))
   }
}

/// The other accounts' unread DMs in a column, each under a gap.
fn dm_section(window: *mut c_void) -> Option<RawDiv> {
   let gap = gap();
   let mut column = v_stack(0.0)?;
   let mut drawing = Drawing {
      part: Part::Dms,
      window,
      tiles: Vec::new(),
      at: 0.0,
      near: near(Part::Dms),
   };
   for (dm, share) in crate::account_dms::tiles(frame()) {
      let target = Target::Dm {
         user:    dm.user,
         channel: dm.channel,
      };
      let tip = Tip {
         label: dm.name.clone(),
         badge: None,
         below: Some(Note::Account(dm.user)),
      };
      let picture = Picture {
         name: &dm.name,
         url:  dm.picture.as_deref(),
      };
      let lit = if dm.picture.is_none() { lit(target) } else { 0.0 };
      let face = Face {
         icon:     icon(picture, SERVER_PX, lit)?,
         px:       SERVER_PX,
         tip:      &tip,
         unread:   true,
         mentions: dm.unread,
      };
      let mut tile = slot(face, target, &mut drawing)?;
      let room = share * (SERVER_PX + gap);
      // it slides out from under what is above it as its room grows.
      style_div(&mut tile, |s| {
         s.set(s.at.position, POSITION_ABSOLUTE);
         s.length(s.at.inset[0], zoomed(room - SERVER_PX));
         s.length(s.at.inset[3], gpui_px(0.0));
         s.float(s.at.opacity, share);
      });
      let mut row = raw_div()?;
      style_div(&mut row, |s| {
         s.length(s.at.size[0], zoomed(rail()));
         s.length(s.at.size[1], zoomed(room));
         s.float(s.at.flex_shrink, 0.0);
      });
      column = push_div(column, push_div(row, tile));
   }
   TILES.lock().unwrap_or_else(PoisonError::into_inner)[Part::Dms as usize] = drawing.tiles;
   Some(column)
}

/// `part`'s servers and dividers in a column, under the gap to what is above
/// them, or its DMs.
pub fn section(part: Part, window: *mut c_void) -> Option<RawDiv> {
   if part == Part::Dms {
      return dm_section(window);
   }
   let known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
   let open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
   let gap = gap();
   let mut column = spaced(v_stack(0.0), gap)?;
   style_div(&mut column, |s| {
      s.set(s.at.align_items, CENTER);
      s.length(s.at.padding[0], zoomed(gap));
   });
   let mut drawing = Drawing {
      part,
      window,
      tiles: Vec::new(),
      at: 0.0,
      near: near(part),
   };
   for row in rows(&known, part) {
      let start = drawing.at;
      let (drawn, height) = match row {
         Row::Divider => (divider(), DIVIDER_PX),
         Row::Entry(account, Entry::Server(server)) => {
            (drawing.server(account.user, server), SERVER_PX)
         },
         Row::Entry(
            account,
            Entry::Folder {
               key,
               name,
               color,
               servers,
            },
         ) => {
            let folder = Folding {
               key: *key,
               open: open.contains(key),
               share: share(*key, open.contains(key)),
               color: color.filter(|&color| color != BLURPLE),
            };
            let label = || {
               name.clone().unwrap_or_else(|| {
                  servers.iter().map(|server| server.name.as_str()).collect::<Vec<_>>().join(", ")
               })
            };
            (folder.draw(account.user, label, servers, &mut drawing), folder.height(servers))
         },
      };
      if let Some(drawn) = drawn {
         column = push_div(column, drawn);
      }
      drawing.at = start + height + gap;
   }
   drop((open, known));
   TILES.lock().unwrap_or_else(PoisonError::into_inner)[part as usize] = drawing.tiles;
   Some(column)
}

/// `stack` with `gap` between what it holds.
fn spaced(stack: Option<RawDiv>, gap: f32) -> Option<RawDiv> {
   let mut stack = stack?;
   style_div(&mut stack, |s| s.lengths(&s.at.gap, zoomed(gap)));
   Some(stack)
}

fn divider() -> Option<RawDiv> {
   let palette = sunbird_palette();
   let mut line = h_row(0.0, false)?;
   style_div(&mut line, |s| {
      s.length(s.at.size[0], zoomed(32.0));
      s.length(s.at.size[1], zoomed(DIVIDER_PX));
      s.float(s.at.flex_shrink, 0.0);
      s.lengths(&s.at.corner_radii, zoomed(1.0));
      s.solid_background(color_to_hsla(palette.text_muted, Some(0.3)));
   });
   Some(line)
}

/// A square of `px` with Discord's rounding for its size, centering what it
/// holds on `background`.
fn square(px: f32, background: Option<[f32; 4]>) -> Option<RawDiv> {
   let mut square = h_row(0.0, false)?;
   style_div(&mut square, |s| {
      s.length(s.at.size[0], zoomed(px));
      s.length(s.at.size[1], zoomed(px));
      s.lengths(&s.at.corner_radii, zoomed(ICON_RADIUS));
      s.set(s.at.justify_content, CENTER);
      s.set(s.at.align_items, CENTER);
      if let Some(background) = background {
         s.solid_background(background);
      }
   });
   Some(square)
}

/// What an icon shows: the picture at an address, or without one the initials
/// of a name.
#[derive(Clone, Copy)]
struct Picture<'known> {
   name: &'known str,
   url:  Option<&'known str>,
}

impl Server {
   fn picture(&self) -> Picture<'_> {
      Picture {
         name: &self.name,
         url:  self.icon.as_deref(),
      }
   }
}

/// The picture at `px`, or its initials like Discord's own, on the accent color
/// as far as they are `lit`.
fn icon(picture: Picture<'_>, px: f32, lit: f32) -> Option<RawDiv> {
   icon_cornered(picture, px, lit, [ICON_RADIUS; 4])
}

/// [`icon`] with a rounding for each corner, clockwise from the top left.
fn icon_cornered(picture: Picture<'_>, px: f32, lit: f32, radii: [f32; 4]) -> Option<RawDiv> {
   let radii = radii.map(zoomed);
   if let Some(url) = picture.url {
      let mut tile = h_row(0.0, false)?;
      let url = format!("{url}?size={}", picture_size(px));
      let mut image = gpui::image_cornered(&url, zoomed(px), zoomed(px), radii)?;
      return push_any(&mut tile, &mut image).then_some(tile);
   }
   let palette = sunbird_palette();
   let small = px < SERVER_PX;
   let plain = if small { palette.server } else { folder_plain() };
   let face = plain.mix(palette.accent, lit);
   let ink = palette.text.mix(Color::rgb(0xFF, 0xFF, 0xFF), lit);
   let mut tile = square(px, Some(color_to_hsla(face, None)))?;
   style_div(&mut tile, |s| {
      for (&corner, radius) in s.at.corner_radii.iter().zip(radii) {
         s.length(corner, radius);
      }
   });
   let letters = initials(picture.name);
   let sizes = if small { MINI_LETTERS_PX } else { LETTERS_PX };
   let font = sizes[letters.chars().count().clamp(1, sizes.len()) - 1];
   Some(push_div(tile, line(&letters, ink, font, font * 1.2, None)?))
}

/// A line of `text`, `font` in size and `tall`.
fn line(text: &str, ink: Color, font: f32, tall: f32, weight: Option<f32>) -> Option<RawDiv> {
   let mut line = raw_div()?;
   style_div(&mut line, |s| {
      s.length(s.at.font_size, zoomed(font));
      s.length(s.at.line_height, zoomed(tall));
      s.hsla(s.at.text_color, color_to_hsla(ink, None));
      if let (Some(field), Some(weight)) = (s.at.font_weight, weight) {
         // `Some(FontWeight(weight))`, laid out as `Some(f32)`.
         s.float(field, weight);
      }
   });
   let mut text = str_to_any(text)?;
   push_any(&mut line, &mut text).then_some(line)
}

/// `server` as the closed folder's icon number `at`, of the four from its top
/// left.
fn mini(server: &Server, at: usize) -> Option<RawDiv> {
   // the folder's corner each is in, clockwise from the top left.
   let corner = [0, 1, 3, 2].get(at)?;
   let mut radii = [MINI_RADIUS; 4];
   radii[*corner] = MINI_CORNER;
   let mut mini = icon_cornered(server.picture(), MINI_PX, 0.0, radii)?;
   let (left, down) = (at % 2 == 1, at >= 2);
   let place = |past: bool| zoomed(if past { MINI_EDGE + MINI_STEP } else { MINI_EDGE });
   style_div(&mut mini, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.length(s.at.inset[0], place(down));
      s.length(s.at.inset[3], place(left));
   });
   Some(mini)
}

/// The ring round a tile the keyboard is on, which none here is, opening with
/// the tile's size.
type Ring = [u16; 8];
/// What draws Discord's own tiles, `fn(out, id, selected, unread, content,
/// ring, size, pill, ringed, window, &App) -> out`.
type TileFn = unsafe extern "C" fn(
   *mut RawDiv,
   *const gpui::ElementIdBuf,
   usize,
   usize,
   *mut RawAnyElement,
   *const Ring,
   f32,
   usize,
   *const c_void,
   *mut c_void,
   *mut c_void,
) -> *mut RawDiv;
/// With the tag of an `ElementId::Name` and where it keeps its text.
static TILE: OnceLock<(TileFn, (u8, usize))> = OnceLock::new();

/// What `target`'s tile is named, for Discord to keep its state by.
fn tile_id(target: Target) -> &'static str {
   gpui::intern_str(&match target {
      Target::Server { user, guild } => format!("sunbird-rail-{user}-{guild}"),
      Target::Folder(key) => format!("sunbird-rail-folder-{key}"),
      Target::Dm { user, channel } => format!("sunbird-rail-dm-{user}-{channel}"),
   })
}

/// `content`, `px` tall, in the middle of a tile as wide as the list, with the
/// unread pill on its edge: Discord's own tile, or one like it.
fn tile(
   content: RawDiv,
   target: Target,
   px: f32,
   unread: bool,
   window: *mut c_void,
) -> Option<RawDiv> {
   let app = gpui::current_app();
   let native = TILE.get().filter(|_| {
      !window.is_null()
         && !app.is_null()
         && gpui::layout().is_some_and(|layout| layout.div.size <= layout::DIV_CAP)
   });
   let Some(&(build, (tag, name))) = native else {
      return own_tile(content, target, px, unread);
   };
   let mut content = gpui::div_any(content)?;
   let mut id = gpui::ElementIdBuf::zeroed();
   id.put(0, tag);
   // static, so the copies Discord makes free nothing.
   id.put(name, SharedString::from_static(tile_id(target)));
   #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a tile's size")]
   let ring: Ring = [px as u16, 0, 0, 0, 0, 0, 0, 0];
   let mut out = RawDiv::zeroed();
   // SAFETY: the locator found the function of this signature. It moves
   // `content`, copies the id, leaves `ring` unread with nothing ringed, and
   // writes a `Div` into `out`.
   unsafe {
      build(
         &raw mut out,
         &raw const id,
         0,
         usize::from(unread),
         &raw mut content,
         &raw const ring,
         px,
         1,
         ptr::null(),
         window,
         app,
      );
   }
   Some(out)
}

/// [`tile`] where Discord's was not found.
fn own_tile(content: RawDiv, target: Target, px: f32, unread: bool) -> Option<RawDiv> {
   let mut tile = h_row(0.0, false)?;
   style_div(&mut tile, |s| {
      s.length(s.at.size[0], zoomed(rail()));
      s.length(s.at.size[1], zoomed(px));
      s.float(s.at.flex_shrink, 0.0);
      s.set(s.at.justify_content, CENTER);
      s.set(s.at.mouse_cursor, CURSOR_POINTING_HAND);
   });
   tile = push_div(tile, content);
   if let Some(pill) = pill(target, px, unread) {
      tile = push_div(tile, pill);
   }
   Some(tile)
}

/// What a tile shows.
struct Face<'tip> {
   icon:     RawDiv,
   px:       f32,
   tip:      &'tip Tip,
   unread:   bool,
   mentions: u32,
}

/// `face` as a pressable tile opening `target`.
fn slot(face: Face<'_>, target: Target, drawing: &mut Drawing) -> Option<RawDiv> {
   let Face {
      icon,
      px,
      tip,
      unread,
      mentions,
   } = face;
   let mut content = push_div(square(px, None)?, icon);
   if mentions > 0 && let Some(badge) = badge(mentions) {
      content = push_div(content, badge);
   }
   let mut slot = tile(content, target, px, unread, drawing.window)?;
   let tiles = &mut drawing.tiles;
   tiles.push(target);
   // counted from 1, so the data pointer is never null.
   let data = ptr::without_provenance_mut(tiles.len() << PART_BITS | drawing.part as usize);
   modal::listen_mouse_down(&mut slot, data, &PRESS_VTBL);
   let releases = MOVES
      .get()
      .is_some_and(|moves| modal::listen_mouse_up(&mut slot, moves.listeners, data, &RELEASE_VTBL));
   RELEASES.store(releases, Ordering::Release);
   listen_moves(&mut slot, data);
   Some(attach_tip(slot, target, px, tip))
}

/// How much of the index a tile's listeners carry is its part.
const PART_BITS: usize = 2;

/// The tile whose listeners carry `data`.
fn target_of(data: *const u8) -> Option<Target> {
   let at = (data.addr() >> PART_BITS).checked_sub(1)?;
   let part = data.addr() & ((1 << PART_BITS) - 1);
   TILES.lock().unwrap_or_else(PoisonError::into_inner).get(part)?.get(at).copied()
}

/// Has the pointer's moves over `slot` light it up.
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

fn server_tile(target: Target, server: &Server, drawing: &mut Drawing) -> Option<RawDiv> {
   let tip = Tip {
      label: server.name.clone(),
      badge: server.badge,
      below: server.muted.then_some(Note::Muted),
   };
   let lit = if server.icon.is_none() { lit(target) } else { 0.0 };
   let face = Face {
      icon:     icon(server.picture(), SERVER_PX, lit)?,
      px:       SERVER_PX,
      tip:      &tip,
      unread:   server.unread,
      mentions: server.mentions,
   };
   slot(face, target, drawing)
}

fn folder_tip(label: &str) -> Tip {
   Tip {
      label: label.to_owned(),
      badge: None,
      below: None,
   }
}

/// A folder's background with its `color` as strong as `tint`, or Discord's own
/// without one.
fn folder_background(color: Option<u32>, tint: f32) -> [f32; 4] {
   color.map_or_else(
      || color_to_hsla(folder_plain(), None),
      |rgb| color_to_hsla(rgb_of(rgb), Some(tint)),
   )
}

fn folder_plain() -> Color {
   let palette = sunbird_palette();
   if crate::mana_theme::has_gradient() { palette.folder_strong } else { palette.folder }
}

const fn rgb_of(rgb: u32) -> Color {
   let [_, r, g, b] = rgb.to_be_bytes();
   Color::rgb(r, g, b)
}

/// A folder as it is drawn, somewhere between closed and open.
struct Folding {
   key:   u64,
   open:  bool,
   /// How far it is open, from 0 to 1.
   share: f32,
   color: Option<u32>,
}

impl Folding {
   /// How tall it stands as it is drawn.
   fn height(&self, servers: &[Server]) -> f32 {
      self.share.mul_add(servers_height(servers), FOLDER_PX)
   }

   /// The folder's header, then what shows of its servers, on its color.
   fn draw(
      &self,
      user: u64,
      label: impl FnOnce() -> String,
      servers: &[Server],
      drawing: &mut Drawing,
   ) -> Option<RawDiv> {
      let height = self.height(servers);
      let target = Target::Folder(self.key);
      let inside = servers.iter().filter(|_| self.share > 0.0).map(|server| {
         Target::Server {
            user,
            guild: server.id,
         }
      });
      if let Some(room) = drawing.far(height, std::iter::once(target).chain(inside)) {
         return Some(room);
      }
      let rail = rail();
      let mut stack = v_stack(0.0)?;
      style_div(&mut stack, |s| {
         s.length(s.at.size[0], zoomed(rail));
         s.length(s.at.size[1], zoomed(height));
         s.float(s.at.flex_shrink, 0.0);
      });
      if self.share > 0.0 {
         let palette = sunbird_palette();
         let mut back = raw_div()?;
         style_div(&mut back, |s| {
            s.set(s.at.position, POSITION_ABSOLUTE);
            s.length(s.at.inset[0], gpui_px(0.0));
            s.length(s.at.inset[3], zoomed((rail - FOLDER_PX) / 2.0));
            s.length(s.at.size[0], zoomed(FOLDER_PX));
            s.length(s.at.size[1], zoomed(height));
            s.lengths(&s.at.corner_radii, zoomed(ICON_RADIUS));
            s.lengths(&s.at.border_widths, gpui_px(1.0));
            s.hsla(s.at.border_color, color_to_hsla(palette.border_muted, None));
            s.solid_background(self.color.map_or_else(
               || color_to_hsla(palette.folder, None),
               |rgb| color_to_hsla(rgb_of(rgb), Some(FOLDER_OPEN_TINT)),
            ));
         });
         stack = push_div(stack, back);
      }
      // its servers show their own marks once it is open.
      let mentions = if self.open {
         0
      } else {
         servers.iter().map(|server| server.mentions).sum()
      };
      let face = Face {
         icon: self.header(servers)?,
         px: FOLDER_PX,
         tip: &folder_tip(&label()),
         unread: !self.open && servers.iter().any(|server| server.unread),
         mentions,
      };
      stack = push_div(stack, slot(face, target, drawing)?);
      if self.share > 0.0 {
         drawing.at += FOLDER_PX;
         stack = push_div(stack, self.servers(user, servers, drawing)?);
      }
      Some(stack)
   }

   /// Its first four servers on its color, which slide down out of the header
   /// as the folder glyph slides in from above.
   fn header(&self, servers: &[Server]) -> Option<RawDiv> {
      let mut header = square(FOLDER_PX, None)?;
      if self.share < 1.0 {
         let down = self.share * FOLDER_PX;
         let mut back = raw_div()?;
         style_div(&mut back, |s| {
            s.length(s.at.size[0], zoomed(FOLDER_PX));
            s.length(s.at.size[1], zoomed(FOLDER_PX - down));
            s.lengths(&s.at.corner_radii, zoomed(ICON_RADIUS));
            s.solid_background(folder_background(self.color, FOLDER_TINT));
         });
         header = push_div(header, slid(back, down));
         let mut grid = square(FOLDER_PX, None)?;
         for (at, server) in servers.iter().take(4).enumerate() {
            if let Some(mini) = mini(server, at) {
               grid = push_div(grid, mini);
            }
         }
         header = push_div(header, slid(grid, down));
      }
      if self.share > 0.0 {
         let tint = color_to_hsla(rgb_of(self.color.unwrap_or(BLURPLE)), None);
         let plain = color_to_hsla(sunbird_palette().folder, None);
         let mut face = square(FOLDER_PX, Some(plain))?;
         if let Some(path) = registered(FOLDER_SVG)
            && let Some(mut glyph) = gpui::svg_any(path, zoomed(24.0), tint)
         {
            push_any(&mut face, &mut glyph);
         }
         header = push_div(header, slid(face, (self.share - 1.0) * FOLDER_PX));
      }
      style_div(&mut header, clip);
      Some(header)
   }

   /// As much of its servers as shows.
   fn servers(&self, user: u64, servers: &[Server], drawing: &mut Drawing) -> Option<RawDiv> {
      let full = servers_height(servers);
      let (gap, top) = spacing();
      let mut column = spaced(v_stack(0.0), gap)?;
      style_div(&mut column, |s| {
         s.set(s.at.position, POSITION_ABSOLUTE);
         s.length(s.at.inset[0], gpui_px(0.0));
         s.length(s.at.inset[3], gpui_px(0.0));
         s.length(s.at.size[0], zoomed(rail()));
         s.length(s.at.size[1], zoomed(full));
         s.length(s.at.padding[0], zoomed(top));
         s.set(s.at.align_items, CENTER);
      });
      drawing.at += top;
      for server in servers {
         if let Some(tile) = drawing.server(user, server) {
            column = push_div(column, tile);
         }
         drawing.at += SERVER_PX + gap;
      }
      let mut area = raw_div()?;
      style_div(&mut area, |s| {
         s.length(s.at.size[0], zoomed(rail()));
         s.length(s.at.size[1], zoomed(self.share * full));
         s.float(s.at.flex_shrink, 0.0);
         if self.share < 1.0 {
            clip(s);
         }
      });
      Some(push_div(area, column))
   }
}

/// Has a div cut off what reaches out of it.
fn clip(s: &gpui::Style) {
   s.set(s.at.overflow_x, gpui::OVERFLOW_HIDDEN);
   s.set(s.at.overflow_y, gpui::OVERFLOW_HIDDEN);
}

/// `face` laid over a folder's header, `down` from its top.
fn slid(mut face: RawDiv, down: f32) -> RawDiv {
   style_div(&mut face, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.length(s.at.inset[0], zoomed(down));
      s.length(s.at.inset[3], gpui_px(0.0));
   });
   face
}

/// `svg`'s path for GPUI, which [`crate::icons::register`] keeps per source.
fn registered(svg: &str) -> Option<&'static str> {
   crate::icons::register(svg)
}

fn hovered(target: Target) -> bool {
   *HOVER.lock().unwrap_or_else(PoisonError::into_inner) == Some(target)
}

/// How far a server without an icon is lit, all the way under the pointer.
fn lit(target: Target) -> f32 {
   let to = if hovered(target) { 1.0 } else { 0.0 };
   let now = frame();
   let mut motion = MOTION.lock().unwrap_or_else(PoisonError::into_inner);
   let face = motion.faces.entry(target).or_insert_with(|| Tween::resting(to, now));
   face.toward(to, FACE_TIME, now);
   let face = *face;
   drop(motion);
   face.at(now)
}

/// Discord's white pill on the rail's edge, the right half of a dot for a
/// server with unread messages, which grows under the pointer.
fn pill(target: Target, px: f32, unread: bool) -> Option<RawDiv> {
   let hovered = hovered(target);
   let shown = if hovered || unread { 1.0 } else { 0.0 };
   let tall = if hovered { PILL_HOVER_PX } else { PILL_PX };
   let now = frame();
   let [shown, height] = {
      let mut motion = MOTION.lock().unwrap_or_else(PoisonError::into_inner);
      let parts = motion
         .pills
         .entry(target)
         .or_insert_with(|| [Tween::resting(shown, now), Tween::resting(tall, now)]);
      parts[0].toward(shown, PILL_TIME, now);
      parts[1].toward(tall, PILL_TIME, now);
      let parts = *parts;
      drop(motion);
      parts.map(|part| part.at(now))
   };
   if shown < 0.01 {
      return None;
   }
   let mut pill = raw_div()?;
   style_div(&mut pill, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.length(s.at.inset[0], zoomed((px - height) / 2.0));
      s.length(s.at.inset[3], gpui_px(0.0));
      s.length(s.at.size[0], zoomed(PILL_WIDTH));
      s.length(s.at.size[1], zoomed(height));
      s.length(s.at.corner_radii[1], zoomed(PILL_WIDTH));
      s.length(s.at.corner_radii[2], zoomed(PILL_WIDTH));
      s.solid_background(color_to_hsla(Color::rgb(0xFF, 0xFF, 0xFF), None));
      s.float(s.at.opacity, shown);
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
      s.length(s.at.inset[1], zoomed(-BADGE_RING - 2.0));
      s.length(s.at.inset[2], zoomed(-BADGE_RING - 2.0));
      s.length(s.at.min_size[0], zoomed(outer));
      s.length(s.at.size[1], zoomed(outer));
      // one digit stays a circle, more stretch it to a pill.
      if mentions > 9 {
         s.lengths(&[s.at.padding[1], s.at.padding[3]], zoomed(4.0));
      }
      s.lengths(&s.at.corner_radii, zoomed(outer / 2.0));
      s.lengths(&s.at.border_widths, zoomed(BADGE_RING));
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
   let white = Color::rgb(0xFF, 0xFF, 0xFF);
   // as tall as the circle's inside, so the number sits centered.
   let text = line(&count, white, BADGE_PX - 4.0, BADGE_PX, Some(700.0))?;
   Some(push_div(badge, text))
}

/// The letters Discord shows for a server without an icon: every word's first,
/// and what is neither a word nor a space as it is.
fn initials(name: &str) -> String {
   let mut letters = String::new();
   let mut inside = false;
   let mut rest = name;
   while let Some(next) = rest.chars().next() {
      if let Some(after) = rest.strip_prefix("'s ") {
         rest = after;
         inside = false;
         continue;
      }
      let word = next.is_ascii_alphanumeric() || next == '_';
      if !(next.is_whitespace() || word && inside) {
         letters.push(next);
      }
      inside = word;
      rest = &rest[next.len_utf8()..];
   }
   letters
}

/// Takes the accounts read since the last frame.
fn take_read() {
   let read = READ.lock().unwrap_or_else(PoisonError::into_inner).take();
   if let Some((accounts, user)) = read {
      let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
      known.accounts = accounts;
      known.user = user;
      // they may have been moved since they were read.
      sort_accounts(&mut known.accounts);
   }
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
         let (accounts, user) = read_accounts().unwrap_or_default();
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
         let changed = known.accounts != accounts || known.user != user;
         known.owners = owners;
         known.at = Some(Instant::now());
         known.reading = false;
         drop(known);
         *READ.lock().unwrap_or_else(PoisonError::into_inner) = Some((accounts, user));
         if changed {
            crate::server_list::invalidate();
         }
      });
   if let Err(err) = spawned {
      log::warn!("account servers: {err}");
      KNOWN.lock().unwrap_or_else(PoisonError::into_inner).reading = false;
   }
}

/// Every signed-in account with its entries, in the list's order, and the one
/// on screen.
///
/// Phoenix keeps a store for each account it syncs, which `accounts.json`
/// does not always list, and keeps it past a sign out, so only accounts with
/// a running client count.
fn read_accounts() -> Option<(Vec<Account>, u64)> {
   let files = phoenix_runtime::state()?.files_dir();
   let (front, mut users) = signed_in_users(&files)?;
   users.sort_unstable();
   learn_order(&users, front);
   let db = |user: u64| store_of(&files, user);
   let mut accounts: Vec<Account> = users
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
   sort_accounts(&mut accounts);
   Some((accounts, front))
}

fn order_file() -> std::path::PathBuf {
   crate::endpoints::data_dir().join("sunbird").join("server-list-order.json")
}

/// Reads the accounts' order the first time, and adds the `users` new to it:
/// the one on screen first in a new order, any other last.
fn learn_order(users: &[u64], front: u64) {
   let mut order = ORDER.lock().unwrap_or_else(PoisonError::into_inner);
   if order.is_empty() {
      let kept = std::fs::read(order_file())
         .ok()
         .and_then(|bytes| serde_json::from_slice::<Vec<String>>(&bytes).ok());
      order.extend(kept.iter().flatten().filter_map(|user| user.parse::<u64>().ok()));
   }
   let before = order.len();
   for user in std::iter::once(front).chain(users.iter().copied()) {
      if user != 0 && !order.contains(&user) {
         order.push(user);
      }
   }
   if order.len() != before {
      save_order(&order);
   }
}

fn save_order(order: &[u64]) {
   // ids are past what a number keeps in other JSON readers.
   let users: Vec<String> = order.iter().map(u64::to_string).collect();
   let saved = serde_json::to_vec(&users)
      .map_err(std::io::Error::from)
      .and_then(|bytes| std::fs::write(order_file(), bytes));
   if let Err(err) = saved {
      log::warn!("account servers: the accounts' order: {err}");
   }
}

fn sort_accounts(accounts: &mut [Account]) {
   let order = ORDER.lock().unwrap_or_else(PoisonError::into_inner);
   accounts.sort_by_key(|account| {
      order.iter().position(|&user| user == account.user).unwrap_or(usize::MAX)
   });
}

/// The account `user`'s servers trade places with when they move `up` or down,
/// among those in the list.
fn neighbor(known: &Known, user: u64, up: bool) -> Option<u64> {
   let shown = shown_account();
   let listed: Vec<u64> = known
      .accounts
      .iter()
      .filter(|account| account.user == shown || !account.entries.is_empty())
      .map(|account| account.user)
      .collect();
   let at = listed.iter().position(|&held| held == user)?;
   listed.get(if up { at.checked_sub(1)? } else { at + 1 }).copied()
}

/// `order` with `user` right before or after `other`.
fn moved_past(order: &mut Vec<u64>, user: u64, other: u64, up: bool) {
   order.retain(|&held| held != user);
   if let Some(at) = order.iter().position(|&held| held == other) {
      order.insert(if up { at } else { at + 1 }, user);
   }
}

/// Moves `user`'s servers past the account above or below, under the pointer
/// where they were.
fn move_account(user: u64, up: bool) {
   let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
   let Some(other) = neighbor(&known, user, up) else {
      return;
   };
   let mut order = ORDER.lock().unwrap_or_else(PoisonError::into_inner);
   moved_past(&mut order, user, other, up);
   save_order(&order);
   drop(order);
   sort_accounts(&mut known.accounts);
   drop(known);
   crate::rail_anchor::hold_by(user);
   crate::server_list::remeasure();
}

/// What the list calls account `user`.
fn account_name(user: u64) -> Option<String> {
   KNOWN
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .accounts
      .iter()
      .find(|account| account.user == user)
      .map(|account| account.name.clone())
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
   let loose = servers
      .iter()
      .filter(|(id, _)| !placed.contains(id))
      .map(|(&id, &(joined, _))| (id, joined))
      .collect();
   let mut entries: Vec<Entry> = newest_first(loose, &order_of(db))
      .into_iter()
      .filter_map(|id| Some(Entry::Server(servers.remove(&id)?.1)))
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

/// The order Discord got the account's servers in.
fn order_of(db: &Path) -> Vec<u64> {
   phoenix_runtime::store::query(db, "SELECT v FROM meta WHERE k = 'guild_order'", &[])
      .ok()
      .and_then(|rows| serde_json::from_str::<Vec<String>>(rows.first("v")?.text()?).ok())
      .unwrap_or_default()
      .iter()
      .filter_map(|id| id.parse().ok())
      .collect()
}

/// `servers`, each with when it was joined, the way Discord lists the ones
/// outside its saved order: the last it got on top. Ones not in `order` yet
/// are the newest.
fn newest_first(mut servers: Vec<(u64, u64)>, order: &[u64]) -> Vec<u64> {
   servers.sort_by_key(|&(id, joined)| {
      let at = order.iter().position(|&known| known == id).unwrap_or(usize::MAX);
      std::cmp::Reverse((at, joined))
   });
   servers.into_iter().map(|(id, _)| id).collect()
}

/// Where the pictures `user` sees come from.
pub fn cdn_of(user: u64) -> String {
   servers::identity_of_user(user)
      .and_then(servers::media_server_of)
      .and_then(|server| server.cdn)
      .unwrap_or_else(|| DISCORD_CDN.to_owned())
}

/// `user`'s servers by id, with when each was joined.
fn servers_of(db: &Path, user: u64) -> Option<BTreeMap<u64, (u64, Server)>> {
   #[derive(serde::Deserialize)]
   struct Guild {
      properties:   Properties,
      joined_at_ms: Option<u64>,
   }
   #[derive(serde::Deserialize)]
   struct Properties {
      #[serde(default)]
      name:         String,
      icon:         Option<String>,
      features:     Option<Vec<String>>,
      premium_tier: Option<u8>,
   }
   let rows = phoenix_runtime::store::query(db, "SELECT k, v FROM guilds", &[])
      .inspect_err(|err| log::warn!("account servers: an account's servers: {err}"))
      .ok()?;
   let cdn = cdn_of(user);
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
               .map(|hash| format!("{cdn}/icons/{id}/{hash}.png"));
            let badge = badge_of(
               &guild.properties.features.unwrap_or_default(),
               guild.properties.premium_tier.is_some_and(|tier| tier > 0),
            );
            Some((id, (guild.joined_at_ms.unwrap_or_default(), Server {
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
      let overwrites = row
         .get(6)
         .and_then(Cell::text)
         .and_then(|text| serde_json::from_str::<Vec<Overwrite>>(text).ok())
         .unwrap_or_default();
      // Harmony also reports pings in channels the account can't open.
      if access.get(&guild).is_some_and(|access| !access.sees(guild, &overwrites)) {
         continue;
      }
      let unread = int(row.get(2)).is_some_and(|unread| unread != 0)
         && server.unread(id(row.get(1)), id(row.get(4)), levels.then(|| int(row.get(5)).unwrap_or(0)));
      let entry = found.entry(guild).or_default();
      entry.0 |= unread;
      entry.1 += int(row.get(3)).unwrap_or(0);
   }
   Some(found)
}

/// Each channel the account sees with something unread or a ping in it, with
/// its newest message. The same channels as [`UNREAD`], muted ones included.
const NEWEST: &str = "SELECT guild, channel, newest, parent, overwrites FROM (SELECT \
                      json_extract(CAST(c.v AS TEXT), '$.guild_id') AS guild, substr(c.k, -20) AS \
                      channel, json_extract(CAST(c.v AS TEXT), '$.parent_id') AS parent, \
                      json_extract(CAST(c.v AS TEXT), '$.permission_overwrites') AS overwrites, \
                      max(coalesce(CAST(json_extract(CAST(c.v AS TEXT), '$.last_message_id') AS \
                      INTEGER), 0), coalesce(CAST(json_extract(CAST(r.v AS TEXT), \
                      '$.last_message_id') AS INTEGER), 0)) AS newest, \
                      coalesce(CAST(json_extract(CAST(r.v AS TEXT), '$.ack_message_id') AS \
                      INTEGER), (coalesce(json_extract(CAST(g.v AS TEXT), '$.joined_at_ms'), 0) - \
                      1420070400000) * 4194304) AS seen, coalesce(json_extract(CAST(r.v AS TEXT), \
                      '$.mention_count'), 0) AS mentions FROM channels c LEFT JOIN read_states r \
                      ON r.k = substr(c.k, -20) LEFT JOIN guilds g ON g.k = substr(c.k, 1, 20) \
                      WHERE json_extract(CAST(c.v AS TEXT), '$.type') NOT IN (10, 11, 12) AND \
                      (r.k IS NOT NULL OR json_extract(CAST(c.v AS TEXT), '$.type') NOT IN (2, \
                      13))) WHERE guild IS NOT NULL AND newest > 0 AND (newest > seen OR mentions \
                      > 0)";

/// The channels to mark read in each server of the account, with their newest
/// message. Leaves out muted servers unless `muted`.
pub fn unread_channels(db: &Path, user: u64, muted: bool) -> Option<BTreeMap<u64, Vec<(u64, u64)>>> {
   let rows = phoenix_runtime::store::query(db, NEWEST, &[])
      .inspect_err(|err| log::warn!("account servers: an account's unread channels: {err}"))
      .ok()?;
   let access = access_of(db, user).unwrap_or_default();
   let notify = notify_of(db).unwrap_or_default();
   let none = Notify::default();
   let id = |cell: Option<&Cell>| match cell {
      Some(Cell::Integer(value)) => u64::try_from(*value).ok(),
      cell => cell.and_then(Cell::text).and_then(|id| id.parse::<u64>().ok()),
   };
   let mut found: BTreeMap<u64, Vec<(u64, u64)>> = BTreeMap::new();
   for row in &rows.rows {
      let (Some(guild), Some(channel), Some(newest)) = (id(row.first()), id(row.get(1)), id(row.get(2)))
      else {
         continue;
      };
      let server = notify.get(&guild).unwrap_or(&none);
      let overwrites = row
         .get(4)
         .and_then(Cell::text)
         .and_then(|text| serde_json::from_str::<Vec<Overwrite>>(text).ok())
         .unwrap_or_default();
      if (muted || !server.muted)
         && server.shows(Some(channel), id(row.get(3)))
         && access.get(&guild).is_none_or(|access| access.sees(guild, &overwrites))
      {
         found.entry(guild).or_default().push((channel, newest));
      }
   }
   Some(found)
}

/// The account on screen, and the store of every signed-in account.
pub fn signed_in() -> Option<(u64, Vec<(u64, std::path::PathBuf)>)> {
   let files = phoenix_runtime::state()?.files_dir();
   let (front, users) = signed_in_users(&files)?;
   Some((
      front,
      users
         .into_iter()
         .map(|user| (user, store_of(&files, user)))
         .collect(),
   ))
}

fn store_of(files: &Path, user: u64) -> std::path::PathBuf {
   files.join("store").join(user.to_string()).join("cache.sqlite")
}

/// The account on screen and every one with a running client.
fn signed_in_users(files: &Path) -> Option<(u64, Vec<u64>)> {
   let front = match FRONT.load(Ordering::Acquire) {
      0 => phoenix_runtime::store::front_account(files)?.parse().ok()?,
      user => user,
   };
   let users = phoenix_runtime::store::caches(files)
      .ok()?
      .iter()
      .filter_map(|cache| cache.parent()?.file_name()?.to_str()?.parse().ok())
      .filter(|&user| user == front || !crate::clients::kept() || crate::clients::runs(user))
      .collect();
   Some((front, users))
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
   /// Whether the server's channel list shows `channel`, in `parent`, which
   /// takes opting in where the account picked its channels.
   fn shows(&self, channel: Option<u64>, parent: Option<u64>) -> bool {
      let flags = |id: Option<u64>| {
         id.and_then(|id| self.channels.get(&id))
            .map_or(0, |channel| channel.flags)
      };
      self.flags & OPT_IN_CHANNELS == 0 || (flags(channel) | flags(parent)) & OPTED_IN != 0
   }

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
      if !self.shows(channel, parent) {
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
/// The pointer moving anywhere, which lights a tile up or lets it go.
static MOVE_VTBL: RcFnVtbl = RcFnVtbl::zst(on_move as *const c_void);

/// Rust ABI like the `Fn::call` slot it fills, see `modal::scrim_press`.
unsafe fn press(
   data: *const u8,
   event: *mut u8,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   app: *mut u8,
) {
   let _ = std::panic::catch_unwind(|| {
      crate::rail_views::enter(window);
      if phase != modal::PHASE_BUBBLE || !modal::hovered(hitbox, window) {
         return;
      }
      let Some(target) = target_of(data) else {
         return;
      };
      if !crate::double_click::primary_press(event.cast()) {
         #[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
         if let Some(at) = crate::double_click::press_position(event.cast()) {
            // SAFETY: GPUI hands mouse listeners the live window and App.
            unsafe { crate::server_menu::open(target, at, window, app.cast()) };
         }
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
      crate::rail_views::enter(window);
      if phase != modal::PHASE_BUBBLE || ARMED.load(Ordering::Acquire) != data.addr() {
         return;
      }
      ARMED.store(0, Ordering::Release);
      if !modal::hovered(hitbox, window) {
         return;
      }
      if let Some(target) = target_of(data) {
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
      Target::Dm { user, channel } => Action::OpenDm { user, channel },
   });
}

pub fn act(action: Action) {
   match action {
      Action::Open {
         user: Some(user),
         guild,
      } => {
         press_noted(user, guild);
         crate::app_switch::request(user, crate::app_switch::Place::Guild(guild));
      },
      Action::OpenDm { user, channel } => {
         crate::app_switch::request(user, crate::app_switch::Place::Dm(channel));
      },
      Action::Open { user: None, guild } => crate::open_guild(guild),
      Action::Copy(guild) => {
         if let Err(err) = phoenix_ui_desktop::copy(&guild.to_string()) {
            log::warn!("account servers: copy: {err}");
         }
      },
      Action::Read { user, guild } => crate::read_everywhere::read_server(user, guild),
      Action::ReadDm { user, channel } => crate::read_everywhere::read_dm(user, channel),
      Action::Move { user, up } => move_account(user, up),
      Action::Folder(key) => {
         let mut folders = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
         let open = !folders.remove(&key);
         if open {
            folders.insert(key);
         }
         drop(folders);
         let now = Instant::now();
         let (from, to) = if open { (0.0, 1.0) } else { (1.0, 0.0) };
         MOTION
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .folders
            .entry(key)
            .or_insert_with(|| Tween::resting(from, now))
            .toward(to, FOLDER_TIME, now);
         crate::server_list::invalidate();
      },
   }
}

/// A menu's rows, by label, in the groups its separators make.
type Rows = Vec<Vec<(String, Action)>>;

/// The menu of `target`.
pub fn menu_of(target: Target) -> Rows {
   rows_of(&KNOWN.lock().unwrap_or_else(PoisonError::into_inner), target)
}

fn rows_of(known: &Known, target: Target) -> Rows {
   match target {
      Target::Folder(key) => {
         let open = OPEN.lock().unwrap_or_else(PoisonError::into_inner).contains(&key);
         let label = if open { "Close Folder" } else { "Open Folder" };
         let owner = known.accounts.iter().find(|account| {
            account
               .entries
               .iter()
               .any(|entry| matches!(entry, Entry::Folder { key: held, .. } if *held == key))
         });
         vec![
            vec![(label.to_owned(), Action::Folder(key))],
            owner.map_or_else(Vec::new, |account| moves(known, account.user)),
         ]
      },
      Target::Server { user, guild } => {
         let mut open = Vec::new();
         let shown = shown_account();
         let front = known.accounts.iter().find(|account| account.user == shown);
         if front.is_some_and(|front| front.entries.iter().any(|entry| holds(entry, guild))) {
            open.push(("Open Here".to_owned(), Action::Open { user: None, guild }));
         }
         open.extend(open_as(known, guild, user));
         let unread = known
            .accounts
            .iter()
            .filter(|account| account.user == user)
            .flat_map(|account| account.entries.iter().flat_map(Entry::servers))
            .any(|server| server.id == guild && (server.unread || server.mentions > 0));
         let read = unread.then(|| ("Mark As Read".to_owned(), Action::Read { user, guild }));
         vec![
            read.into_iter().collect(),
            open,
            moves(known, user),
            vec![("Copy Server ID".to_owned(), Action::Copy(guild))],
         ]
      },
      Target::Dm { user, channel } => vec![
         vec![("Mark As Read".to_owned(), Action::ReadDm { user, channel })],
         known
            .accounts
            .iter()
            .filter(|account| account.user == user)
            .map(|account| {
               (format!("Open as {}", account.name), Action::OpenDm { user, channel })
            })
            .collect(),
         vec![("Copy Channel ID".to_owned(), Action::Copy(channel))],
      ],
   }
}

/// What the menu of `guild`, a server of the account on screen, gets beside
/// Discord's own rows.
pub fn menu_beside(guild: u64) -> Rows {
   if !drawn() {
      return Vec::new();
   }
   let known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
   vec![open_as(&known, guild, 0), moves(&known, shown_account())]
}

/// Opening `guild` with each other account in it, `first` ahead of the rest.
fn open_as(known: &Known, guild: u64, first: u64) -> Vec<(String, Action)> {
   let shown = shown_account();
   let elsewhere = ELSEWHERE.lock().unwrap_or_else(PoisonError::into_inner);
   let mut with: Vec<&Account> = known
      .accounts
      .iter()
      .filter(|account| account.user != shown && !elsewhere.contains(&account.user))
      .filter(|account| account.entries.iter().any(|entry| holds(entry, guild)))
      .collect();
   with.sort_by_key(|account| account.user != first);
   with
      .into_iter()
      .map(|account| {
         (format!("Open as {}", account.name), Action::Open {
            user: Some(account.user),
            guild,
         })
      })
      .collect()
}

/// Moving `user`'s servers up or down, where another account's are.
fn moves(known: &Known, user: u64) -> Vec<(String, Action)> {
   [(true, "Move Account Up"), (false, "Move Account Down")]
      .into_iter()
      .filter(|&(up, _)| neighbor(known, user, up).is_some())
      .map(|(up, label)| (label.to_owned(), Action::Move { user, up }))
      .collect()
}

fn holds(entry: &Entry, guild: u64) -> bool {
   entry.servers().iter().any(|server| server.id == guild)
}

impl Entry {
   /// The server it is, or the ones in the folder.
   const fn servers(&self) -> &[Server] {
      match self {
         Self::Server(server) => std::slice::from_ref(server),
         Self::Folder { servers, .. } => servers.as_slice(),
      }
   }
}

/// Room for what [`AttachFn`] returns, the tile and the texts read aloud.
type Tipped = gpui::Scratch<0x200>;
/// `Option<Rc<dyn Fn>>`, whose null pointer is `None`.
type Slot = [usize; 2];
/// What gives Discord's own tiles their tooltips, `fn(out, div, text,
/// Option<SharedString>, placement, offset, slots, focus) -> out`.
type AttachFn = unsafe extern "C" fn(
   *mut Tipped,
   *mut RawDiv,
   *mut SharedString,
   *mut SharedString,
   usize,
   *const TipOffset,
   *mut [Slot; 3],
   *const FocusHandle,
) -> *mut Tipped;
/// GPUI's `FocusHandle`: its id, the map it is in, its tab index and stop.
type FocusHandle = [u64; 4];
/// `App::focus_handle(out, &App) -> out`.
type FocusFn = unsafe extern "C" fn(*mut FocusHandle, *mut c_void) -> *mut FocusHandle;
static ATTACH: OnceLock<(AttachFn, FocusFn)> = OnceLock::new();
/// The tiles' focus handles, which their tooltips also open by. Never freed,
/// so their ids stay their own.
static FOCUS: Mutex<Vec<(Target, FocusHandle)>> = Mutex::new(Vec::new());

/// `target`'s focus handle, made with `make` the first time.
fn focus_handle(target: Target, make: FocusFn, app: *mut c_void) -> FocusHandle {
   let mut held = FOCUS.lock().unwrap_or_else(PoisonError::into_inner);
   if let Some((_, handle)) = held.iter().find(|(tile, _)| *tile == target) {
      return *handle;
   }
   let mut handle = [0; 4];
   // SAFETY: `make` is `App::focus_handle`, given the live `App` of the
   // render this runs in.
   unsafe { make(&raw mut handle, app) };
   held.push((target, handle));
   handle
}

/// Where a tooltip opens from its tile, as Discord's own tiles have it: past
/// what the rail leaves beside them.
#[repr(C)]
struct TipOffset {
   main:  f32,
   cross: f32,
   zero:  u32,
   kind:  u32,
}

/// `Placement::Right`.
const RIGHT: usize = 3;
/// An unset `Option<SharedString>`'s tag.
const NO_TEXT: u8 = 0xFF;
/// The badge before a tooltip's name, `fn(out: &mut Option<AnyElement>,
/// &self, cx) -> out`, and what it shows in the name's place, with the window
/// before `cx`.
static LEADING_VTBL: RcFnVtbl = RcFnVtbl::for_u64(tip_badge as *const c_void);
static NAME_VTBL: RcFnVtbl = RcFnVtbl::for_u64(tip_name as *const c_void);
/// The names with a note under them, by tile, whose place here their tooltips
/// carry.
static NOTED: Mutex<Vec<(Target, String, Note)>> = Mutex::new(Vec::new());

/// Keeps `name` and its `note` for `target`'s tooltip, and where.
fn noted(target: Target, name: &str, note: Note) -> usize {
   let mut noted = NOTED.lock().unwrap_or_else(PoisonError::into_inner);
   let at = noted.iter().position(|(tile, ..)| *tile == target);
   if let Some(at) = at {
      let held = &mut noted[at];
      if held.1 != name {
         name.clone_into(&mut held.1);
      }
      held.2 = note;
      return at;
   }
   noted.push((target, name.to_owned(), note));
   noted.len() - 1
}

/// `slot` with Discord's own tooltip for `tip`, which follows it as the list
/// scrolls and fades in and out as the others do.
fn attach_tip(mut slot: RawDiv, target: Target, px: f32, tip: &Tip) -> RawDiv {
   let app = gpui::current_app();
   let (Some(&(attach, make)), Some(layout)) = (ATTACH.get(), gpui::layout()) else {
      return slot;
   };
   // the tooltip keeps whether it is open under the tile's id.
   if app.is_null()
      || layout.div.size > layout::DIV_CAP
      || !modal::set_div_id(&mut slot, tile_id(target))
   {
      return slot;
   }
   // Discord clones the text into what it returns, so it is one it won't free.
   let mut text = SharedString::from_static(gpui::intern_str(&tip.label));
   let mut unset = SharedString::from_static("");
   unset.tag = NO_TEXT;
   let inset = (rail() - px) / 2.0;
   let offset = TipOffset {
      main:  inset - 1.0,
      cross: inset,
      zero:  0,
      kind:  1,
   };
   let badge = tip.badge.map(|badge| u64::from(badge.kind) | u64::from(badge.boosted) << 8);
   let mut slots = [
      badge.map_or([0; 2], |badge| closure(badge, &LEADING_VTBL)),
      tip.below.map_or([0; 2], |note| {
         closure(noted(target, &tip.label, note) as u64, &NAME_VTBL)
      }),
      [0; 2],
   ];
   let focus = focus_handle(target, make, app);
   let mut out = Tipped::zeroed();
   let mut tipped = RawDiv::zeroed();
   // SAFETY: the locator found the function of this signature. It takes the
   // tile, texts and closures over, clones `focus` and opens `out` with a
   // `Div`, copied out in its own size. The rest of `out` holds copies of the static texts.
   unsafe {
      attach(
         &raw mut out,
         &raw mut slot,
         &raw mut text,
         &raw mut unset,
         RIGHT,
         &raw const offset,
         &raw mut slots,
         &raw const focus,
      );
      ptr::copy_nonoverlapping(out.as_ptr(), tipped.as_mut_ptr(), layout.div.size);
   }
   tipped
}

/// An `Rc<dyn Fn>` over `value`, which Discord frees.
fn closure(value: u64, vtbl: &'static RcFnVtbl) -> Slot {
   let held = gpui::host_alloc(size_of::<[u64; 3]>(), align_of::<u64>()).map_or_else(
      || gpui::pinned_rc_u64(value).cast::<u8>(),
      |held| {
         // SAFETY: a fresh allocation of three words: both counts, then the
         // value.
         unsafe { held.cast::<[u64; 3]>().write_unaligned([1, 1, value]) };
         held
      },
   );
   [held.expose_provenance(), ptr::from_ref(vtbl).expose_provenance()]
}

/// Writes `drawn` as an `Option<AnyElement>`, `None` as a null first word.
const fn put(out: *mut RawAnyElement, drawn: Option<RawAnyElement>) -> *mut RawAnyElement {
   // SAFETY: the caller's return slot for one element.
   unsafe {
      match drawn {
         Some(drawn) => out.write(drawn),
         None => out.cast::<u64>().write_unaligned(0),
      }
   }
   out
}

/// Rust ABI, for a tooltip's badge.
unsafe extern "C" fn tip_badge(
   out: *mut RawAnyElement,
   data: *const u64,
   app: *mut c_void,
) -> *mut RawAnyElement {
   let drawn = std::panic::catch_unwind(|| {
      // SAFETY: the closure's own value, made in `closure`.
      let badge = unsafe { data.read() };
      let [kind, boosted, ..] = badge.to_le_bytes();
      gpui::with_app(app, || {
         discord_badge(Badge {
            kind,
            boosted: boosted != 0,
         })
      })
   });
   put(out, drawn.ok().flatten())
}

/// Rust ABI, for a tooltip's name with its note under it, by its place in
/// [`NOTED`].
unsafe extern "C" fn tip_name(
   out: *mut RawAnyElement,
   data: *const u64,
   _window: *mut c_void,
) -> *mut RawAnyElement {
   let drawn = std::panic::catch_unwind(|| {
      // SAFETY: the closure's own value, made in `closure`.
      let at = usize::try_from(unsafe { data.read() }).ok()?;
      let (_, name, note) =
         NOTED.lock().unwrap_or_else(PoisonError::into_inner).get(at)?.clone();
      let note = match note {
         Note::Muted => Some("Muted".to_owned()),
         Note::Account(user) => account_name(user),
      };
      let palette = sunbird_palette();
      let mut lines = v_stack(0.0)?;
      style_div(&mut lines, |s| s.length(s.at.max_size[0], zoomed(TIP_WIDTH)));
      lines = push_div(lines, line(&name, palette.text, 14.0, 18.0, Some(500.0))?);
      if let Some(note) = note {
         lines = push_div(lines, line(&note, palette.text_muted, 12.0, 16.0, Some(500.0))?);
      }
      gpui::div_any(lines)
   });
   put(out, drawn.ok().flatten())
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
      crate::rail_views::enter(window);
      let over = modal::hovered(hitbox, window);
      let Some(target) = target_of(data) else {
         return;
      };
      let [_, _, width, height] = bounds;
      let px = if matches!(target, Target::Folder(_)) { FOLDER_PX } else { SERVER_PX };
      // the tile is as wide as the list, and `px` tall at 100% zoom.
      let resized = height > 0.0 && {
         let zoom = height / px;
         let changed = !ZOOM_READ.load(Ordering::Relaxed) && remember(&ZOOM, zoom);
         remember(&RAIL, width / self::zoom()) || changed
      };
      let mut hover = HOVER.lock().unwrap_or_else(PoisonError::into_inner);
      let was = *hover;
      *hover = if over { Some(target) } else { was.filter(|&was| was != target) };
      let changed = *hover != was;
      drop(hover);
      if changed || resized {
         crate::server_list::invalidate();
      }
   });
}

#[cfg(test)]
mod tests {
   use super::{
      closest,
      initials,
      moved_past,
   };

   #[test]
   fn a_list_is_the_account_with_its_servers() {
      let accounts = [(1, [10, 11, 12].into()), (2, [11, 20].into()), (3, [11, 20].into())];
      assert_eq!(closest(&[10, 11].into(), &accounts, [2, 0]), Some(1));
      assert_eq!(closest(&[11, 20].into(), &accounts, [0, 3]), Some(3));
      assert_eq!(closest(&[11, 20].into(), &accounts, [1, 1]), Some(2));
      assert_eq!(closest(&[].into(), &accounts, [1, 1]), None);
      assert_eq!(closest(&[99].into(), &accounts, [1, 1]), None);
   }

   #[test]
   fn lists_the_newest_server_first() {
      let servers = vec![(1, 90), (2, 10), (3, 30), (4, 0)];
      assert_eq!(super::newest_first(servers.clone(), &[1, 2, 3, 4]), [4, 3, 2, 1]);
      assert_eq!(super::newest_first(servers.clone(), &[2, 1]), [3, 4, 1, 2]);
      assert_eq!(super::newest_first(servers, &[]), [1, 3, 2, 4]);
   }

   #[test]
   fn a_server_has_the_letters_discord_gives_it() {
      assert_eq!(initials("some server"), "ss");
      assert_eq!(initials("Lua's Extra-Rare  room"), "LE-Rr");
      assert_eq!(initials("L-ER"), "L-E");
      assert_eq!(initials("Zo\u{eb} & co"), "Z\u{eb}&c");
      assert_eq!(initials(""), "");
   }

   #[test]
   fn an_account_moves_past_its_neighbor_over_ones_signed_out() {
      let mut order = vec![1, 2, 3, 4];
      moved_past(&mut order, 4, 2, true);
      assert_eq!(order, [1, 4, 2, 3]);
      moved_past(&mut order, 1, 2, false);
      assert_eq!(order, [4, 2, 1, 3]);
   }
}
