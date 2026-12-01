interface VoiceState {
  user_id: string;
  session_id?: string;
  channel_id: string | null;
}

const { gateway } = phoenix;

const panel = phoenix.ui.addUserPanel({ title: "" });
panel.update(null);

const pad = (n: number) => String(n).padStart(2, "0");

const format = (ms: number) => {
  const s = Math.floor(ms / 1000);
  const m = Math.floor(s / 60);
  return `${m >= 60 ? `${Math.floor(m / 60)}:${pad(m % 60)}` : m}:${pad(s % 60)}`;
};

// Both come from READY, so nothing is followed until the next login.
let me: string | undefined;
let session: string | undefined;
let channel: string | null = null;
// Join time of the current call, 0 outside one. A tick loop stops once it no longer matches.
let started = 0;

async function tick(since: number) {
  while (since === started) {
    panel.update({ title: "In call", subtitle: format(Date.now() - since) });
    await phoenix.sleep(1000 - ((Date.now() - since) % 1000));
  }
}

function follow(state: VoiceState) {
  if (state.user_id !== me) return;
  // You have one voice state, so a call taken over by another device ends this one.
  const next = state.session_id && state.session_id !== session ? null : state.channel_id;
  if (next === channel) return;
  channel = next;
  started = channel ? Date.now() : 0;
  if (started) void tick(started);
  else panel.update(null);
}

if (gateway.voiceStateUpdate && gateway.ready) {
  phoenix.on(gateway.ready, (ready) => {
    me = ready.user.id;
    session = ready.session_id;
  });
  phoenix.on(gateway.voiceStateUpdate as Phoenix.Sig<VoiceState>, follow);
} else {
  phoenix.log.warn("this Phoenix build has no voice state or ready event");
}
