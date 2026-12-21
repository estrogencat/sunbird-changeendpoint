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
         Self::Message | Self::Channel | Self::Guild => Ok(()),
         Self::User | Self::MessageToolbar => Err(UiRefusal::NotOnThisPlatform),
      }
   }
}

impl MenuSide {
   /// Phones place a row at the top of the message menu or leave it above
   /// Delete.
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
   OpenUnloadedUsers,
   FavoriteMedia,
}

impl TryFrom<Tweak> for MobileTweak {
   type Error = UiRefusal;

   fn try_from(tweak: Tweak) -> Result<Self, UiRefusal> {
      match tweak {
         Tweak::StreamCodecs(options) => Ok(Self::StreamCodecs(options)),
         Tweak::NoHaptics => Ok(Self::NoHaptics),
         Tweak::OpenUnloadedUsers => Ok(Self::OpenUnloadedUsers),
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
         | Tweak::SpotifyKeepPlayingInVoice
         | Tweak::SpotifyKeepActivityWhenIdle
         | Tweak::SpotifyFreeListenAlong
         | Tweak::UnlockStreamQuality
         | Tweak::WheelLineHeight
         | Tweak::NoAnimationMessageFade
         | Tweak::CtrlEnterSend
         | Tweak::GifPaste
         | Tweak::FolderColumn
         | Tweak::HorizontalServers(_)
         | Tweak::PlainFolderIcons
         | Tweak::Folders(_) => Err(UiRefusal::NotOnThisPlatform),
      }
   }
}

impl Tweak {
   /// The highest count a plugin may set. libdiscord keeps 42 frecent emojis
   /// before the take.
   pub const MAX_QUICK_REACTIONS: u8 = 20;

   pub fn check_desktop(self, (os, arch): (&str, &str)) -> Result<(), UiRefusal> {
      match self {
         Self::WheelLineHeight if os != "linux" || arch != "x86_64" => {
            Err(UiRefusal::NotOnThisPlatform)
         },
         Self::NativeTitlebar if os != "linux" => Err(UiRefusal::NotOnThisPlatform),
         Self::NoAnimationMessageFade if arch != "x86_64" => Err(UiRefusal::NotOnThisPlatform),
         Self::CtrlEnterSend if arch != "x86_64" && os != "macos" => {
            Err(UiRefusal::NotOnThisPlatform)
         },
         Self::NoHaptics => Err(UiRefusal::NotOnThisPlatform),
         Self::QuickReactions(count) if !(1..=Self::MAX_QUICK_REACTIONS).contains(&count) => {
            Err(UiRefusal::Failed)
         },
         Self::SoundVolume(percent) if percent > 100 => Err(UiRefusal::Failed),
         _ => Ok(()),
      }
   }
}
