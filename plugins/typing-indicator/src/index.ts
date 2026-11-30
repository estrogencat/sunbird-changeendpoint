// Discord shows typing for 10 seconds after each TYPING_START, which typing clients resend about every 8.
const TYPING_MS = 10_000;
const COLOR = 0xffdbdee1;
// Three dots, each growing and brightening in turn like Discord's typing indicator: a 1.44 s loop in
// 24 frames, every dot a half sine over the first 40% of its turn, 160 ms behind the one before.
const FRAMES = 24;
const FRAME_MS = 60;
const DOTS = Array.from({ length: FRAMES }, (_, frame) => {
  const circles = [4, 12, 20].map((cx, i) => {
    const at = (((frame * FRAME_MS - i * 160) % 1440) + 1440) % 1440;
    const pulse = at < 576 ? Math.sin((at / 576) * Math.PI) : 0;
    return `<circle cx="${cx}" cy="12" r="${(2.6 + pulse).toFixed(2)}" opacity="${(0.4 + 0.6 * pulse).toFixed(2)}"/>`;
  });
  return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">${circles.join("")}</svg>`;
});

type Typing = { channel_id?: string; user_id?: string };

// Channel id to who is typing there and until when.
const typing = new Map<string, Map<string, number>>();
let selfId: string | undefined;
phoenix.discord.me().then((me) => (selfId = me?.id)).catch(() => {});

const decoration = phoenix.ui.addChannelDecoration?.({
  side: "end",
  render: ({ channelId }) => typing.has(channelId) && { text: "...", icons: [{ frames: DOTS, frameMs: FRAME_MS, color: COLOR }] },
});

// Drops whoever stopped typing in `channelId`, redrawing it once nobody is left.
function prune(channelId: string, userId?: string) {
  const users = typing.get(channelId);
  if (!users) return;
  const now = Date.now();
  for (const [user, until] of users) if (user === userId || until <= now) users.delete(user);
  if (users.size) return;
  typing.delete(channelId);
  decoration?.update?.(channelId);
}

if (decoration) {
  const { typingStart, messageCreate } = phoenix.gateway;
  if (typingStart) {
    phoenix.on(typingStart, (p) => {
      const { channel_id: channelId, user_id: userId } = (p ?? {}) as Typing;
      if (!channelId || !userId || userId === selfId) return;
      const users = typing.get(channelId) ?? new Map<string, number>();
      users.set(userId, Date.now() + TYPING_MS);
      if (!typing.has(channelId)) {
        typing.set(channelId, users);
        decoration.update?.(channelId);
      }
      void phoenix.sleep(TYPING_MS).then(() => prune(channelId));
    });
  }
  // Sending a message ends its author's typing.
  phoenix.on(messageCreate, (m) => m.author && prune(m.channel_id, m.author.id));
}
