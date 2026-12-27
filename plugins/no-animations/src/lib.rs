#[derive(sunbird_sdk::Settings)]
#[expect(dead_code, reason = "the host reads these switches itself")]
struct Options {
   #[setting(
      key = "messageFade",
      title = "Message fade",
      description = "Show new and deleted messages immediately instead of fading them in and out",
      default = true,
      tweak = NoAnimationMessageFade
   )]
   message_fade: bool,
   #[setting(
      key = "typingDots",
      title = "Typing dots",
      description = "Keep the dots still while someone types (Windows x64 only)",
      default = false,
      tweak = NoAnimationTypingDots
   )]
   typing_dots:  bool,
}

struct NoAnimations;

#[sunbird_sdk::plugin(
   platform: ["windows-x86_64", "linux-x86_64", "macos-x86_64"],
   settings: Options,
   grants: [],
   description: "Turns off various Discord animations (Desktop)",
   version: "0.2.0",
   min_sunbird: "2026.12.27.0302",
   author: "sin-ack",
)]
impl Plugin for NoAnimations {}
