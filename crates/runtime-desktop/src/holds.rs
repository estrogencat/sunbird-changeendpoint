//! The switches plugins of either engine hold on. Each stays on while any
//! plugin holds it.

use std::sync::{
   Mutex,
   PoisonError,
   atomic::{
      AtomicU64,
      Ordering,
   },
};

use phoenix_runtime::{
   FolderAct,
   RoleColorPlace,
   RowLook,
};

#[cfg(all(target_os = "linux", x86_desktop))] use crate::wheel;
use crate::{
   account_limit,
   account_pings,
   avatar_viewer,
   call_buttons,
   call_idle::{
      self,
      Timer,
   },
   composer,
   custom_sounds::Clip,
   counts::{
      self,
      Count,
   },
   folder_icons,
   forward,
   idle_timeout,
   reactions,
   roles,
   sidebar,
   sound_volume,
   spotify::{
      self,
      Tweak,
   },
   stream,
   super_reactions,
   user_link,
};

#[derive(Clone, PartialEq, Eq)]
pub enum Hold {
   HiddenCount(Count),
   CallIdleOff(Timer),
   AvatarViewer,
   FavoriteMedia,
   StreamQuality,
   CollapsedChannels,
   AccountPings,
   AccountLimit,
   FolderColumn,
   /// The server list across the window.
   HorizontalServers(RowLook),
   ExpandRoles,
   StayAfterForward,
   NoDeleteConfirm,
   RepliesWithoutPing,
   OpenUnloadedUsers,
   SuperReactions,
   QuickReactions(u8),
   SoundVolume(u8),
   SilentAlert(u64),
   Sound(u16, Clip),
   IdleTimeout(u16),
   HiddenGift,
   HiddenCalls,
   HiddenRow(composer::Row),
   NoF1,
   Spotify(Tweak),
   SpotifyPremium,
   WheelLineHeight,
   Autoscroll,
   NativeTitlebar,
   NoMessageFade,
   StillTypingDots,
   RoleColors(RoleColorPlace),
   NoUnblockToJump,
   CtrlEnterSend,
   GifPaste,
   ExpandedMessageToolbar,
   ActiveAccountBadge,
   PlainFolders,
   Folders(FolderAct),
   VoiceSpectrum,
   VoiceWave,
   /// `YouTube` embeds strip their ads ([`crate::embed_script`]).
   YoutubeEmbedAds,
   /// Refused `YouTube` embeds reopen on `youtube-nocookie.com`
   /// ([`crate::embed_script`]).
   YoutubeEmbedUnblock,
}

struct Held {
   id:    u64,
   owner: String,
   hold:  Hold,
}

impl Hold {
   /// What the hold patches, for a plugin whose hold this build lacks.
   const fn what(&self) -> &'static str {
      match self {
         Self::HiddenCount(_) => "request counts",
         Self::CallIdleOff(_) => "call idle timers",
         Self::AvatarViewer => "avatar viewer",
         Self::FavoriteMedia => "favorite media",
         Self::StreamQuality => "stream quality",
         Self::CollapsedChannels => "channel sidebar",
         Self::AccountPings => "account switcher pings",
         Self::AccountLimit => "account limit",
         Self::FolderColumn => "server folder column",
         Self::HorizontalServers(_) => "horizontal server list",
         Self::ExpandRoles => "profile roles",
         Self::StayAfterForward => "forwarding",
         Self::NoDeleteConfirm => "delete confirmation",
         Self::RepliesWithoutPing => "reply pings",
         Self::OpenUnloadedUsers => "user links",
         Self::SuperReactions => "super reactions",
         Self::QuickReactions(_) => "quick reactions",
         Self::SoundVolume(_) => "sound volume",
         Self::SilentAlert(_) => "message alerts",
         Self::Sound(..) => "sounds",
         Self::IdleTimeout(_) => "idle timeout",
         Self::HiddenGift => "gift button",
         Self::HiddenCalls => "DM call buttons",
         Self::HiddenRow(_) => "DM list rows",
         Self::NoF1 => "F1 key",
         Self::Spotify(_) => "Spotify",
         Self::SpotifyPremium => "Spotify profile",
         Self::WheelLineHeight => "scroll wheel",
         Self::Autoscroll => "middle-click scrolling",
         Self::NativeTitlebar => "titlebar",
         Self::NoMessageFade => "message fade",
         Self::StillTypingDots => "typing dots",
         Self::RoleColors(RoleColorPlace::Mentions) => "mention role colors",
         Self::RoleColors(RoleColorPlace::MemberList) => "member list role colors",
         Self::RoleColors(RoleColorPlace::VoiceUsers) => "voice user role colors",
         Self::RoleColors(RoleColorPlace::Reactors) => "reactor role colors",
         Self::RoleColors(RoleColorPlace::PollVoters) => "poll voter role colors",
         Self::NoUnblockToJump => "jump prompt",
         Self::CtrlEnterSend => "message box keys",
         Self::GifPaste => "GIF picker",
         Self::ActiveAccountBadge => "active account badge",
         Self::ExpandedMessageToolbar => "expanded message toolbar",
         Self::PlainFolders => "server folders",
         Self::Folders(_) => "server folder toggles",
         Self::VoiceSpectrum | Self::VoiceWave => "voice messages",
         Self::YoutubeEmbedAds => "YouTube embed ads",
         Self::YoutubeEmbedUnblock => "refused YouTube embeds",
      }
   }
}

static HELD: Mutex<Vec<Held>> = Mutex::new(Vec::new());
static NEXT: AtomicU64 = AtomicU64::new(1);
/// Each plugin and what it tried to hold that this build lacks. One entry
/// per plugin and label, so it stays as small as the plugin list.
static MISSING: Mutex<Vec<(String, &'static str)>> = Mutex::new(Vec::new());

/// What plugin `owner` tried to hold on this Discord build and could not, or
/// holds and lost since.
pub fn missing(owner: &str) -> Vec<&'static str> {
   let mut missing = MISSING
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .iter()
      .filter_map(|(known, what)| (known == owner).then_some(*what))
      .collect::<Vec<_>>();
   let held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
   // The hooks of these go in at the flush after `take`, so they can still
   // fail once the hold is taken.
   let lost = held.iter().filter(|entry| {
      entry.owner == owner
         && match entry.hold {
            Hold::HorizontalServers(_) => !crate::rail_row::ready(),
            #[cfg(x86_desktop)]
            Hold::RoleColors(RoleColorPlace::VoiceUsers) => !crate::role_colors::voice_ready(),
            #[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
            Hold::VoiceSpectrum | Hold::VoiceWave => {
               !crate::elements::voice_message::ready()
            },
            _ => false,
         }
   });
   for what in lost.map(|entry| entry.hold.what()) {
      // A retake that failed noted the same feature already.
      if !missing.contains(&what) {
         missing.push(what);
      }
   }
   drop(held);
   missing
}

fn note(owner: &str, hold: &Hold, taken: bool) {
   let what = hold.what();
   let mut missing = MISSING.lock().unwrap_or_else(PoisonError::into_inner);
   let at = missing
      .iter()
      .position(|(known, label)| known == owner && *label == what);
   match (at, taken) {
      (Some(at), true) => {
         missing.remove(at);
      },
      (None, false) => missing.push((owner.to_owned(), what)),
      _ => {},
   }
}

/// Whether the message in Discord's channel/message pair has a silent hold.
#[cfg(all(windows, x86_desktop))]
pub fn silent_alert(ids: [u64; 2]) -> bool {
   HELD
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .iter()
      .any(|entry| matches!(entry.hold, Hold::SilentAlert(id) if ids.contains(&id)))
}

/// Takes `hold` for plugin `owner`, or `None` where this build lacks it.
#[expect(clippy::too_many_lines, reason = "one arm per hold")]
pub fn take(owner: &str, hold: Hold) -> Option<u64> {
   let taken = match hold {
      Hold::CollapsedChannels => sidebar::collapse(true),
      Hold::AccountPings => account_pings::show(true),
      Hold::AccountLimit => account_limit::lift(true),
      Hold::FolderColumn => crate::folder_column::ready(),
      Hold::HorizontalServers(_) => crate::rail_row::ready(),
      Hold::ExpandRoles => roles::acquire(),
      Hold::StayAfterForward => forward::acquire(),
      Hold::NoDeleteConfirm | Hold::RepliesWithoutPing => crate::delete_confirm::ready(),
      Hold::OpenUnloadedUsers => user_link::acquire(),
      #[cfg(all(target_os = "linux", x86_desktop))]
      Hold::WheelLineHeight => wheel::acquire(),
      #[cfg(not(all(target_os = "linux", x86_desktop)))]
      Hold::WheelLineHeight => false,
      #[cfg(any(x86_desktop, target_os = "macos"))]
      Hold::Autoscroll => crate::autoscroll::acquire(),
      #[cfg(not(any(x86_desktop, target_os = "macos")))]
      Hold::Autoscroll => false,
      #[cfg(target_os = "linux")]
      Hold::NativeTitlebar => crate::titlebar::ready(),
      #[cfg(not(target_os = "linux"))]
      Hold::NativeTitlebar => false,
      #[cfg(x86_desktop)]
      Hold::NoMessageFade => crate::message_fade::ready(),
      #[cfg(not(x86_desktop))]
      Hold::NoMessageFade => false,
      #[cfg(any(x86_desktop, all(target_os = "macos", target_arch = "aarch64")))]
      // Retain the request while page permissions recover. Only apply it
      // once ready, so disabling or unloading still cancels it normally.
      Hold::RoleColors(place) => crate::role_colors::installed(place),
      #[cfg(not(any(x86_desktop, all(target_os = "macos", target_arch = "aarch64"))))]
      Hold::RoleColors(_) => false,
      #[cfg(all(windows, x86_desktop))]
      Hold::NoUnblockToJump => crate::jump_gate::acquire(),
      #[cfg(not(all(windows, x86_desktop)))]
      Hold::NoUnblockToJump => false,
      #[cfg(any(x86_desktop, target_os = "macos"))]
      Hold::CtrlEnterSend => crate::ctrl_enter::ready(),
      #[cfg(not(any(x86_desktop, target_os = "macos")))]
      Hold::CtrlEnterSend => false,
      #[cfg(any(x86_desktop, arm64_desktop))]
      Hold::GifPaste => crate::gif_paste::ready(),
      #[cfg(not(any(x86_desktop, arm64_desktop)))]
      Hold::GifPaste => false,
      #[cfg(all(x86_desktop, windows))]
      Hold::StillTypingDots => crate::typing_dots::ready(),
      #[cfg(all(x86_desktop, windows))]
      Hold::ActiveAccountBadge => crate::active_badge::ready(),
      #[cfg(all(x86_desktop, windows))]
      Hold::ExpandedMessageToolbar => crate::message_toolbar::expanded::ready(),
      #[cfg(not(all(x86_desktop, windows)))]
      Hold::ActiveAccountBadge | Hold::ExpandedMessageToolbar | Hold::StillTypingDots => false,
      Hold::PlainFolders => folder_icons::plain_ready(),
      Hold::Folders(_) => crate::folder_toggle::ready(),
      #[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
      Hold::VoiceSpectrum | Hold::VoiceWave => crate::elements::voice_message::ready(),
      #[cfg(not(all(x86_desktop, any(windows, target_os = "linux"))))]
      Hold::VoiceSpectrum | Hold::VoiceWave => false,
      Hold::QuickReactions(_) => reactions::ready(),
      Hold::SoundVolume(_) => sound_volume::ready(),
      #[cfg(all(windows, x86_desktop))]
      Hold::SilentAlert(_) => crate::message_alerts::ready(),
      #[cfg(not(all(windows, x86_desktop)))]
      Hold::SilentAlert(_) => false,
      Hold::Sound(..) => crate::custom_sounds::ready(),
      Hold::IdleTimeout(_) => idle_timeout::ready(),
      Hold::HiddenGift => composer::hide_gift(true),
      Hold::Spotify(tweak) => spotify::acquire(tweak),
      Hold::SpotifyPremium => crate::discord::rewrites_responses(),
      Hold::AvatarViewer => avatar_viewer::ready(),
      #[cfg(x86_desktop)]
      Hold::FavoriteMedia => crate::favorite_media::ready(),
      #[cfg(not(x86_desktop))]
      Hold::FavoriteMedia => false,
      Hold::StreamQuality => stream::ready(),
      Hold::SuperReactions => super_reactions::ready(),
      Hold::HiddenCalls => call_buttons::ready(),
      Hold::HiddenRow(_) => composer::buttons::ids_hooked(),
      Hold::HiddenCount(_) | Hold::CallIdleOff(_) | Hold::NoF1 => true,
      #[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
      Hold::YoutubeEmbedAds | Hold::YoutubeEmbedUnblock => crate::embed_script::hooked(),
      #[cfg(not(all(x86_desktop, any(windows, target_os = "linux"))))]
      Hold::YoutubeEmbedAds | Hold::YoutubeEmbedUnblock => false,
   };
   note(owner, &hold, taken);
   if !taken {
      return None;
   }
   let id = NEXT.fetch_add(1, Ordering::Relaxed);
   let mut holds = HELD.lock().unwrap_or_else(PoisonError::into_inner);
   // The newest hold wins, so its count is the one to show.
   if let Hold::QuickReactions(count) = hold
      && !reactions::set(Some(count))
   {
      return None;
   }
   holds.push(Held {
      id,
      owner: owner.to_owned(),
      hold,
   });
   apply(&holds);
   drop(holds);
   Some(id)
}

/// Drops the hold [`take`] returned `id` for.
pub fn release(id: u64) {
   drop_where(|held| held.id == id);
}

/// Drops every hold plugin `owner` took.
pub fn forget(owner: &str) {
   drop_where(|held| held.owner == owner);
}

fn drop_where(gone: impl Fn(&Held) -> bool) {
   let mut holds = HELD.lock().unwrap_or_else(PoisonError::into_inner);
   let mut reactions_gone = false;
   holds.retain(|entry| {
      if !gone(entry) {
         return true;
      }
      match entry.hold {
         Hold::CollapsedChannels => {
            sidebar::collapse(false);
         },
         Hold::AccountPings => {
            account_pings::show(false);
         },
         Hold::AccountLimit => {
            account_limit::lift(false);
         },
         Hold::StayAfterForward => forward::release(),
         Hold::OpenUnloadedUsers => user_link::release(),
         #[cfg(all(windows, x86_desktop))]
         Hold::NoUnblockToJump => crate::jump_gate::release(),
         #[cfg(not(all(windows, x86_desktop)))]
         Hold::NoUnblockToJump => {},
         Hold::ExpandRoles => roles::release(),
         #[cfg(all(target_os = "linux", x86_desktop))]
         Hold::WheelLineHeight => wheel::release(),
         #[cfg(not(all(target_os = "linux", x86_desktop)))]
         Hold::WheelLineHeight => {},
         #[cfg(any(x86_desktop, target_os = "macos"))]
         Hold::Autoscroll => crate::autoscroll::release(),
         #[cfg(not(any(x86_desktop, target_os = "macos")))]
         Hold::Autoscroll => {},
         Hold::HiddenGift => {
            composer::hide_gift(false);
         },
         Hold::Spotify(tweak) => spotify::release(tweak),
         Hold::QuickReactions(_) => reactions_gone = true,
         Hold::AvatarViewer
         | Hold::FavoriteMedia
         | Hold::FolderColumn
         | Hold::HorizontalServers(_)
         | Hold::NoMessageFade
         | Hold::StillTypingDots
         | Hold::RoleColors(_)
         | Hold::NoDeleteConfirm
         | Hold::RepliesWithoutPing
         | Hold::NativeTitlebar
         | Hold::CtrlEnterSend
         | Hold::GifPaste
         | Hold::ActiveAccountBadge
         | Hold::ExpandedMessageToolbar
         | Hold::PlainFolders
         | Hold::Folders(_)
         | Hold::VoiceSpectrum
         | Hold::VoiceWave
         | Hold::StreamQuality
         | Hold::SpotifyPremium
         | Hold::SuperReactions
         | Hold::HiddenCalls
         | Hold::HiddenRow(_)
         | Hold::NoF1
         | Hold::SoundVolume(_)
         | Hold::SilentAlert(_)
         | Hold::Sound(..)
         | Hold::IdleTimeout(_)
         | Hold::HiddenCount(_)
         | Hold::CallIdleOff(_)
         | Hold::YoutubeEmbedAds
         | Hold::YoutubeEmbedUnblock => {},
      }
      false
   });
   if reactions_gone {
      reactions::set(quick_reactions(&holds));
   }
   apply(&holds);
   drop(holds);
}

fn quick_reactions(held: &[Held]) -> Option<u8> {
   held.iter().rev().find_map(|entry| {
      if let Hold::QuickReactions(count) = entry.hold { Some(count) } else { None }
   })
}

#[cfg(x86_desktop)]
pub fn refresh_role_colors() {
   let held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
   apply_role_colors(&held);
}

#[cfg(any(x86_desktop, all(target_os = "macos", target_arch = "aarch64")))]
fn apply_role_colors(held: &[Held]) {
   #[cfg(x86_desktop)]
   let ready = crate::role_colors::voice_ready();
   #[cfg(not(x86_desktop))]
   let ready = true;
   crate::role_colors::show(requested_colors(held, ready));
}

#[cfg(any(x86_desktop, all(target_os = "macos", target_arch = "aarch64")))]
fn requested_colors(held: &[Held], voice_ready: bool) -> impl Iterator<Item = RoleColorPlace> {
   held.iter().filter_map(move |entry| match entry.hold {
      Hold::RoleColors(RoleColorPlace::VoiceUsers) if !voice_ready => None,
      Hold::RoleColors(place) => Some(place),
      _ => None,
   })
}

#[cfg(all(test, x86_desktop))]
#[test]
fn voice_recovery_respects_released_requests() {
   use RoleColorPlace::{Mentions, VoiceUsers};
   let mut held = vec![
      Held { id: 1, owner: "one".into(), hold: Hold::RoleColors(Mentions) },
      Held { id: 2, owner: "two".into(), hold: Hold::RoleColors(VoiceUsers) },
   ];
   assert!(requested_colors(&held, false).eq([Mentions]));
   assert!(requested_colors(&held, true).eq([Mentions, VoiceUsers]));
   held.pop();
   assert!(requested_colors(&held, true).eq([Mentions]));
}

/// Sets the switches that take the whole set of holds at once.
fn apply(held: &[Held]) {
   counts::hide(held.iter().filter_map(|entry| {
      if let Hold::HiddenCount(count) = entry.hold { Some(count) } else { None }
   }));
   call_idle::turn_off(held.iter().filter_map(|entry| {
      if let Hold::CallIdleOff(timer) = entry.hold { Some(timer) } else { None }
   }));
   sound_volume::set(held.iter().filter_map(|entry| {
      if let Hold::SoundVolume(percent) = entry.hold { Some(percent) } else { None }
   }));
   crate::custom_sounds::set(held.iter().filter_map(|entry| {
      match entry.hold {
         Hold::Sound(index, ref clip) => Some((index, clip)),
         _ => None,
      }
   }));
   idle_timeout::set(held.iter().filter_map(|entry| {
      if let Hold::IdleTimeout(minutes) = entry.hold { Some(minutes) } else { None }
   }));
   avatar_viewer::unlock(held.iter().any(|entry| entry.hold == Hold::AvatarViewer));
   crate::folder_column::enable(held.iter().any(|entry| entry.hold == Hold::FolderColumn));
   crate::rail_row::enable(held.iter().rev().find_map(|entry| {
      if let Hold::HorizontalServers(look) = entry.hold {
         Some(look)
      } else {
         None
      }
   }));
   #[cfg(x86_desktop)]
   crate::favorite_media::enable(held.iter().any(|entry| entry.hold == Hold::FavoriteMedia));
   #[cfg(target_os = "linux")]
   crate::titlebar::enable(held.iter().any(|entry| entry.hold == Hold::NativeTitlebar));
   crate::delete_confirm::skip(held.iter().any(|entry| entry.hold == Hold::NoDeleteConfirm));
   crate::delete_confirm::quiet_replies(
      held
         .iter()
         .any(|entry| entry.hold == Hold::RepliesWithoutPing),
   );
   #[cfg(x86_desktop)]
   crate::message_fade::enable(held.iter().any(|entry| entry.hold == Hold::NoMessageFade));
   #[cfg(all(windows, x86_desktop))]
   crate::typing_dots::enable(held.iter().any(|entry| entry.hold == Hold::StillTypingDots));
   #[cfg(any(x86_desktop, target_os = "macos"))]
   crate::ctrl_enter::enable(held.iter().any(|entry| entry.hold == Hold::CtrlEnterSend));
   #[cfg(any(x86_desktop, arm64_desktop))]
   crate::gif_paste::enable(held.iter().any(|entry| entry.hold == Hold::GifPaste));
   #[cfg(all(x86_desktop, windows))]
   crate::active_badge::enable(held.iter().any(|h| h.hold == Hold::ActiveAccountBadge));
   #[cfg(all(x86_desktop, windows))]
   crate::message_toolbar::expanded::enable(
      held
         .iter()
         .any(|entry| entry.hold == Hold::ExpandedMessageToolbar),
   );
   crate::folder_toggle::set(held.iter().filter_map(|entry| {
      if let Hold::Folders(act) = entry.hold { Some(act) } else { None }
   }));
   #[cfg(any(x86_desktop, all(target_os = "macos", target_arch = "aarch64")))]
   apply_role_colors(held);
   #[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
   crate::elements::voice_message::show(
      held.iter().any(|entry| entry.hold == Hold::VoiceSpectrum),
      held.iter().any(|entry| entry.hold == Hold::VoiceWave),
   );
   folder_icons::show_plain(held.iter().any(|entry| entry.hold == Hold::PlainFolders));
   stream::unlock(held.iter().any(|entry| entry.hold == Hold::StreamQuality));
   phoenix_runtime::discord::premium_spotify(
      held.iter().any(|entry| entry.hold == Hold::SpotifyPremium),
   );
   super_reactions::enable(held.iter().any(|entry| entry.hold == Hold::SuperReactions));
   call_buttons::hide(held.iter().any(|entry| entry.hold == Hold::HiddenCalls));
   composer::hide_rows(held.iter().filter_map(|entry| {
      if let Hold::HiddenRow(row) = entry.hold { Some(row) } else { None }
   }));
   phoenix_ui_desktop::take_f1(held.iter().any(|entry| entry.hold == Hold::NoF1));
   #[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
   crate::embed_script::set(
      held.iter().any(|entry| entry.hold == Hold::YoutubeEmbedAds),
      held
         .iter()
         .any(|entry| entry.hold == Hold::YoutubeEmbedUnblock),
   );
}
