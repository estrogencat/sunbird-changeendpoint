use crate::{
   MenuSide,
   MenuTarget,
   MountSlot,
   PageControl,
   Tweak,
   UiRefusal,
   codecs::Preferences,
};

pub enum MobileSlot {
   Composer,
   Header,
   GifPicker,
}

impl TryFrom<MountSlot> for MobileSlot {
   type Error = UiRefusal;

   fn try_from(slot: MountSlot) -> Result<Self, UiRefusal> {
      match slot {
         MountSlot::ComposerActions => Ok(Self::Composer),
         MountSlot::HeaderActions => Ok(Self::Header),
         MountSlot::GifPicker => Ok(Self::GifPicker),
         MountSlot::ServerList | MountSlot::AccountActions => Err(UiRefusal::NotOnThisPlatform),
      }
   }
}

impl MenuTarget {
   /// Phones open a profile where Desktop has a person's menu.
   pub const fn on_mobile(self) -> Result<(), UiRefusal> {
      match self {
         Self::Message | Self::Channel | Self::Guild | Self::Status => Ok(()),
         Self::User | Self::MessageToolbar | Self::EditBox | Self::Folder | Self::Attach => {
            Err(UiRefusal::NotOnThisPlatform)
         },
      }
   }
}

/// The names of Discord's own rows a plugin's row can go beside on desktop.
pub const DESKTOP_MENU_ROWS: [&str; 11] = [
   "mark-read",
   "mute",
   "privacy",
   "roles",
   "close-dm",
   "leave-group",
   "reply",
   "forward",
   "copy-text",
   "copy-link",
   "delete",
];

/// Whether desktop can place a row beside Discord's one named `row`.
pub fn on_desktop_beside(row: &str) -> Result<(), UiRefusal> {
   DESKTOP_MENU_ROWS
      .contains(&row)
      .then_some(())
      .ok_or(UiRefusal::NotFoundInThisBuild)
}

impl MenuSide {
   /// Phones place a row at the top of the message or channel menu or leave it
   /// above the last group.
   pub fn on_mobile(self, row: &str) -> Result<(), UiRefusal> {
      (self == Self::Before && row == "first")
         .then_some(())
         .ok_or(UiRefusal::NotOnThisPlatform)
   }
}

impl PageControl {
   /// Phoenix's settings rows stand in for a radio group and a checkbox, and
   /// it has nothing like the others.
   pub const fn on_mobile(self) -> Result<(), UiRefusal> {
      match self {
         Self::Radio | Self::Checkbox => Ok(()),
         Self::Segmented
         | Self::Progress
         | Self::Slider
         | Self::Range
         | Self::Badge
         | Self::ColorPicker
         | Self::ColorSwatches
         | Self::Markup
         | Self::HoverRow
         | Self::Panes
         | Self::ContextMenu
         | Self::ServerIcon
         | Self::Tabs => Err(UiRefusal::NotOnThisPlatform),
      }
   }
}

pub enum MobileTweak {
   StreamCodecs(Preferences),
   NoHaptics,
   YoutubeEmbedAds,
   OpenUnloadedUsers,
   NoDeleteConfirm,
   RepliesWithoutPing,
   FavoriteMedia,
}

impl TryFrom<Tweak> for MobileTweak {
   type Error = UiRefusal;

   fn try_from(tweak: Tweak) -> Result<Self, UiRefusal> {
      match tweak {
         Tweak::StreamCodecs(options) => Ok(Self::StreamCodecs(options)),
         Tweak::NoHaptics => Ok(Self::NoHaptics),
         Tweak::YoutubeEmbedAds => Ok(Self::YoutubeEmbedAds),
         Tweak::OpenUnloadedUsers => Ok(Self::OpenUnloadedUsers),
         Tweak::NoDeleteConfirm => Ok(Self::NoDeleteConfirm),
         Tweak::RepliesWithoutPing => Ok(Self::RepliesWithoutPing),
         Tweak::FavoriteMedia => Ok(Self::FavoriteMedia),
         Tweak::HideFriendRequestCount
         | Tweak::HideMessageRequestCount
         | Tweak::KeepDmCalls
         | Tweak::NoAfkMove
         | Tweak::SaveAvatars
         | Tweak::CollapseChannels
         | Tweak::ExpandProfileRoles
         | Tweak::StayAfterForward
         | Tweak::NoF1
         | Tweak::SuperReactions
         | Tweak::NativeTitlebar
         | Tweak::QuickReactions(_)
         | Tweak::SoundVolume(_)
         | Tweak::SilenceAlert(_)
         | Tweak::IdleTimeout(_)
         | Tweak::SpotifyKeepPlayingInVoice
         | Tweak::SpotifyKeepActivityWhenIdle
         | Tweak::SpotifyFreeListenAlong
         | Tweak::UnlockStreamQuality
         | Tweak::WheelLineHeight
         | Tweak::MiddleClickAutoscroll
         | Tweak::NoAnimationMessageFade
         | Tweak::NoAnimationTypingDots
         | Tweak::RoleColors(_)
         | Tweak::NoUnblockToJump
         | Tweak::CtrlEnterSend
         | Tweak::GifPaste
         | Tweak::ExpandedMessageToolbar
         | Tweak::ActiveAccountBadge
         | Tweak::FolderColumn
         | Tweak::HorizontalServers(_)
         | Tweak::PlainFolderIcons
         | Tweak::Folders(_)
         | Tweak::VoiceMessageSpectrum
         | Tweak::VoiceMessageWave
         | Tweak::YoutubeEmbedUnblock => Err(UiRefusal::NotOnThisPlatform),
      }
   }
}

impl Tweak {
   /// The highest count a plugin may set. libdiscord keeps 42 frecent emojis
   /// before the take.
   pub const MAX_QUICK_REACTIONS: u8 = 20;

   /// Discord goes idle after this many minutes on its own, and a plugin can
   /// only put that off.
   pub const DISCORD_IDLE_MINUTES: u16 = 10;

   pub fn check_desktop(self, (os, arch): (&str, &str)) -> Result<(), UiRefusal> {
      match self {
         Self::WheelLineHeight if os != "linux" || arch != "x86_64" => {
            Err(UiRefusal::NotOnThisPlatform)
         },
         Self::NativeTitlebar if os != "linux" => Err(UiRefusal::NotOnThisPlatform),
         Self::RoleColors(_)
            if !matches!(
               (os, arch),
               ("windows" | "linux", "x86_64") | ("macos", "aarch64")
            ) =>
         {
            Err(UiRefusal::NotOnThisPlatform)
         },
         Self::VoiceMessageSpectrum
         | Self::VoiceMessageWave
         | Self::YoutubeEmbedAds
         | Self::YoutubeEmbedUnblock
            if arch != "x86_64" || !matches!(os, "windows" | "linux") =>
         {
            Err(UiRefusal::NotOnThisPlatform)
         },
         Self::ExpandedMessageToolbar
         | Self::ActiveAccountBadge
         | Self::SilenceAlert(_)
         | Self::NoUnblockToJump
         | Self::NoAnimationTypingDots
            if (os, arch) != ("windows", "x86_64") =>
         {
            Err(UiRefusal::NotOnThisPlatform)
         },
         Self::NoAnimationMessageFade if arch != "x86_64" => Err(UiRefusal::NotOnThisPlatform),
         Self::MiddleClickAutoscroll | Self::CtrlEnterSend if arch != "x86_64" && os != "macos" => {
            Err(UiRefusal::NotOnThisPlatform)
         },
         Self::NoHaptics => Err(UiRefusal::NotOnThisPlatform),
         Self::QuickReactions(count) if !(1..=Self::MAX_QUICK_REACTIONS).contains(&count) => {
            Err(UiRefusal::Failed)
         },
         Self::SoundVolume(percent) if percent > 100 => Err(UiRefusal::Failed),
         Self::IdleTimeout(_) if os != "windows" => Err(UiRefusal::NotOnThisPlatform),
         Self::IdleTimeout(minutes) if (1..Self::DISCORD_IDLE_MINUTES).contains(&minutes) => {
            Err(UiRefusal::Failed)
         },
         _ => Ok(()),
      }
   }
}

#[cfg(test)]
mod tests {
   use super::{
      MobileTweak,
      Tweak,
      UiRefusal,
   };

   #[test]
   fn role_colors_require_a_supported_desktop() {
      for name in [
         "role-color-mentions",
         "role-color-member-list",
         "role-color-voice-users",
         "role-color-reactors",
         "role-color-poll-voters",
      ] {
         let tweak = name.parse::<Tweak>().unwrap();
         for os in ["linux", "windows"] {
            assert!(tweak.check_desktop((os, "x86_64")).is_ok());
            assert!(tweak.check_desktop((os, "aarch64")).is_err());
         }
         assert!(tweak.check_desktop(("macos", "aarch64")).is_ok());
         assert!(tweak.check_desktop(("macos", "x86_64")).is_err());
         assert!(MobileTweak::try_from(tweak).is_err());
      }
   }

   #[test]
   fn idle_timeout_is_windows_only_and_cannot_shorten_the_default() {
      let windows = ("windows", "x86_64");
      for minutes in [0, 10, u16::MAX] {
         assert!(Tweak::IdleTimeout(minutes).check_desktop(windows).is_ok());
      }
      for minutes in [1, 9] {
         assert!(matches!(
            Tweak::IdleTimeout(minutes).check_desktop(windows),
            Err(UiRefusal::Failed)
         ));
      }
      for os in ["linux", "macos"] {
         assert!(matches!(
            Tweak::IdleTimeout(30).check_desktop((os, "x86_64")),
            Err(UiRefusal::NotOnThisPlatform)
         ));
      }
      assert!(matches!(
         MobileTweak::try_from(Tweak::IdleTimeout(30)),
         Err(UiRefusal::NotOnThisPlatform)
      ));
   }

   #[test]
   fn only_the_ad_filter_is_available_on_mobile() {
      for name in ["youtube-embed-ads", "youtube-embed-unblock"] {
         let tweak = name.parse::<Tweak>().unwrap();
         for os in ["windows", "linux"] {
            assert!(tweak.check_desktop((os, "x86_64")).is_ok());
            assert!(tweak.check_desktop((os, "aarch64")).is_err());
         }
         for os in ["macos", "android", "ios"] {
            assert!(tweak.check_desktop((os, "x86_64")).is_err());
            assert!(tweak.check_desktop((os, "aarch64")).is_err());
         }
         assert_eq!(MobileTweak::try_from(tweak).is_ok(), name == "youtube-embed-ads");
      }
   }

   #[test]
   fn windows_x64_only_tweaks() {
      for name in [
         "expanded-message-toolbar",
         "active-account-badge",
         "no-animation-typing-dots",
      ] {
         let tweak = name.parse::<Tweak>().unwrap();
         assert!(tweak.check_desktop(("windows", "x86_64")).is_ok());
         assert!(tweak.check_desktop(("windows", "aarch64")).is_err());
         assert!(tweak.check_desktop(("linux", "x86_64")).is_err());
         assert!(MobileTweak::try_from(tweak).is_err());
      }
   }
}
