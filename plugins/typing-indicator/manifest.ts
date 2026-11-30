export default {
   description: "Shows a typing icon at the end of a channel's row in the channel list while someone types in it (Desktop Phoenix on Windows)",
   version: "1.0.0",
   author: "mantikafasi",
   // Typing comes from the gateway, and your own id from `phoenix.discord.me`.
   permissions: ["gateway", "discord"],
} satisfies Phoenix.Manifest;
