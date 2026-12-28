// the page people get sunbird from. the phone apps are made in the visitor's own browser (worker.js)
const root = document.documentElement
const all = selector => document.querySelectorAll(selector)
const agent = navigator.userAgent
const onAndroid = /Android/.test(agent)

const steps = {
  android: [
    onAndroid ? 'Open the file you saved.' : 'Send the file to your phone and open it there.',
    onAndroid ? 'If your phone asks, let your browser install apps.' : 'If your phone asks, allow it to install apps.',
    "Open the app and log in. It'll tell you when there's an update.",
  ],
  iphone: [
    'Open the file in Feather, AltStore or Sideloadly and install it.',
    'Open Discord and switch to the new app, then close it and open it again.',
    "When there's an update, come back here and do this again.",
  ],
  windows: [
    'Open the file you downloaded.',
    'If Windows warns you, click More info, then Run anyway.',
    'If it asks to install Discord, say yes.',
    'Open Sunbird from your desktop. It keeps itself up to date.',
  ],
  linux: ['Open a terminal and paste the command.', 'Pick the recommended version.', 'Open Sunbird from your app menu. It keeps itself up to date.'],
}
const linked = () => (Object.hasOwn(steps, location.hash.slice(1)) ? location.hash.slice(1) : null)
const guess = () => (onAndroid ? 'android' : /iPhone|iPad|Mac/.test(agent) ? 'iphone' : /Windows/.test(agent) ? 'windows' : 'linux')

// phase is idle, work, done or oops
const state = { device: linked() ?? guess(), phase: 'idle', adding: false, pct: 0, both: true, old: false, file: null, wrong: false, pins: null, error: '' }
let worker, app, lock
// after a failure, so a damaged file doesn't come back out of the browser's cache
let again = false

function set(change) {
  Object.assign(state, change)
  const { device, phase, adding, pct, old, file, pins, error } = state
  // data-for: devices, data-on: phases, data-if: a state that has to be on, or off with a !
  for (const e of all('[data-for],[data-on],[data-if]')) {
    const { for: devices = device, on: phases = phase, if: flag } = e.dataset
    const flagged = !flag || (flag[0] === '!' ? !state[flag.slice(1)] : !!state[flag])
    e.hidden = !(devices.split(' ').includes(device) && phases.split(' ').includes(phase) && flagged)
  }
  const text = { pct: `${Math.floor(pct)}%`, stage: adding ? 'Adding Sunbird' : 'Getting Discord', file: file?.name ?? '', choose: file ? 'Change' : 'Choose', error }
  if (pins) {
    const size = ['base', old ? 'config.armeabi_v7a' : 'config.arm64_v8a', 'config.xxhdpi', 'config.en'].reduce((sum, name) => sum + pins.splits[name].size, 0)
    text.size = `${Math.round(size / 1e7) * 10} MB`
  }
  for (const e of all('[data-text]')) {
    const now = text[e.dataset.text]
    if (now !== undefined && e.textContent !== now) e.textContent = now
  }
  for (const e of all('[data-steps]')) {
    if (e.dataset.steps === device) continue
    e.dataset.steps = device
    e.replaceChildren(...steps[device].map(step => Object.assign(document.createElement('li'), { textContent: step })))
  }
  for (const e of all('input[name=device]')) e.checked = e.value === device
  document.getElementById('get-iphone').disabled = !file
  const bar = document.getElementById('bar')
  bar.classList.toggle('busy', adding)
  bar.style.setProperty('--done', `${pct}%`)
  if (adding) bar.removeAttribute('aria-valuenow')
  else bar.setAttribute('aria-valuenow', Math.floor(pct))
}

function stop(change) {
  worker?.terminate()
  worker = null
  lock?.release()
  lock = null
  set(change)
}

const act = {
  async start() {
    const { device, both, old, file } = state
    set({ phase: 'work', adding: false, pct: 0 })
    const mine = (worker = new Worker('patcher/worker.js', { type: 'module' }))
    // a phone that goes to sleep stops downloading
    navigator.wakeLock?.request('screen').then(got => (worker === mine ? (lock = got) : got.release()), () => {})
    mine.onmessage = ({ data }) => {
      if (data.app) {
        if (app) URL.revokeObjectURL(app)
        app = URL.createObjectURL(data.app)
        Object.assign(document.getElementById('save'), { href: app, download: device === 'iphone' ? 'sunbird.ipa' : 'sunbird.apk' })
        stop({ phase: 'done' })
      } else if (data.error) {
        again = true
        stop({ phase: 'oops', error: data.error })
      } else set(data)
    }
    mine.onerror = event => {
      console.error(event)
      stop({ phase: 'oops', error: "This browser can't do it. Update it or try another one." })
    }
    try {
      const [version, pins] = await site
      mine.postMessage({ version, pins, both, old, again, file: device === 'iphone' ? file : null })
    } catch {
      site = load()
      if (worker === mine) stop({ phase: 'oops', error: "Couldn't download everything. Check your internet and try again." })
    }
  },
  cancel: () => stop({ phase: 'idle' }),
  async copy(button) {
    await navigator.clipboard.writeText(document.getElementById('command').textContent)
    const label = button.querySelector('span')
    label.textContent = 'Copied'
    setTimeout(() => (label.textContent = 'Copy'), 1500)
  },
}

addEventListener('click', event => {
  const button = event.target.closest('[data-act]')
  if (button) act[button.dataset.act](button)
})
addEventListener('change', ({ target }) => {
  if (target.name === 'device') {
    history.replaceState(null, '', `#${target.value}`)
    stop({ device: target.value, phase: 'idle' })
  } else if (target.type === 'file') {
    const file = target.files[0]
    if (!file) return
    const wrong = file.size !== 113438221
    set({ file: wrong ? null : file, wrong })
  } else if (target.dataset.option) set({ [target.dataset.option]: target.checked })
})
addEventListener('hashchange', () => linked() && linked() !== state.device && stop({ device: linked(), phase: 'idle' }))
addEventListener('beforeunload', event => state.phase === 'work' && event.preventDefault())

// this version, and the discord files it was tested with
const load = () => {
  const both = Promise.all(['version.json', 'discord.json'].map(async name => (await fetch(name, { cache: 'no-cache' })).json())).then(([version, builds]) => [version.loader, builds.android])
  both.then(([, pins]) => set({ pins }), () => {})
  return both
}
let site = load()
// a page that comes back on reload keeps the switches as they were
for (const e of all('[data-option]')) state[e.dataset.option] = e.checked
set({})
root.classList.add('ready')
