// makes the app: gets discord's files, checks them and lets the patcher add sunbird
const TRACKER = 'https://phoenix-apk-proxy.mantikafasi.workers.dev/tracker/download'
const DAMAGED = "Discord's download got damaged on the way. Try again."
// the decrypted 358.0 the iphone patches were tested on
const IPA = '3dc2d33a680757bc30d83033e97cc63b828155b755d892bf9a209b7e441a2cf8'

/** a problem with a message for the visitor. */
class Oops extends Error {}

const sha256 = async bytes =>
  [...new Uint8Array(await crypto.subtle.digest('SHA-256', bytes))].map(byte => byte.toString(16).padStart(2, '0')).join('')

// fetch throws a TypeError without a connection, so a missing file counts as the same
async function get(url, options) {
  const response = await fetch(url, options)
  if (!response.ok) throw new TypeError(`${url}: ${response.status}`)
  return response
}
const text = async url => (await get(url, { cache: 'no-cache' })).text()
const bytes = async url => new Uint8Array(await (await get(url, { cache: 'no-cache' })).arrayBuffer())

// one file after the other, so a phone never holds two of them in memory
async function discord({ versionCode, splits }, names, cache) {
  const total = names.reduce((sum, name) => sum + splits[name].size, 0)
  const files = []
  let before = 0
  for (const name of names) {
    const { size, sha256: wanted } = splits[name]
    const file = new Uint8Array(size)
    const reader = (await get(`${TRACKER}/${versionCode}/${name}`, { cache })).body.getReader()
    let at = 0
    for (;;) {
      const { done, value } = await reader.read()
      if (done) break
      if (at + value.length > size) throw new Oops(DAMAGED)
      file.set(value, at)
      at += value.length
      postMessage({ pct: ((before + at) / total) * 100 })
    }
    // it comes through someone else's server, so nothing but the tested file goes in
    if (at !== size || (await sha256(file)) !== wanted) throw new Oops(DAMAGED)
    files.push(new Blob([file]))
    before += size
  }
  return files
}

async function android(patcher, { both, old, pins, again }) {
  const [abi, arch] = old ? ['armeabi_v7a', 'armv7'] : ['arm64_v8a', 'arm64']
  const [loader, probe, spacebar, files] = await Promise.all([
    bytes(`../plugins/libphoenix-android-${arch}.so`),
    bytes(`../plugins/libshadowhook_nothing-${arch}.so`),
    text('../spacebar.js'),
    discord(pins, ['base', `config.${abi}`, 'config.xxhdpi', 'config.en'], again ? 'reload' : 'default'),
  ])
  postMessage({ adding: true })
  const build = new patcher.Build()
  for (const file of files) build.addApkBlob(file)
  build.addLibrary('libplm.so', loader)
  build.addLibrary('libshadowhook_nothing.so', probe)
  build.addPlugin('spacebar', spacebar)
  // the same name as every app handed out before the site, so it installs over those
  return build.mergeBlobs(both ? 'com.discord.phoenix' : undefined, both ? 'Sunbird' : undefined, () => {})
}

async function iphone(patcher, { file }) {
  postMessage({ adding: true })
  if ((await sha256(await file.arrayBuffer())) !== IPA) throw new Oops("That's not the right file. Choose the one you downloaded here.")
  const build = new patcher.IpaBuild()
  build.setLoader(await bytes('../plugins/libphoenix-ios.dylib'))
  build.addPlugin('spacebar', await text('../spacebar.js'))
  return build.patch(file)
}

function explain(error) {
  if (error instanceof Oops) return error.message
  if (error instanceof TypeError) return "Couldn't download everything. Check your internet and try again."
  if (error instanceof RangeError || error instanceof WebAssembly.RuntimeError) return 'Not enough memory. Close some other apps or tabs and try again.'
  return "Something went wrong. Try again, and if it keeps happening try another browser."
}

onmessage = async ({ data: job }) => {
  try {
    // named after the version, so a cached half never meets a new one
    const patcher = await import(`./pkg/patcher_web.js?${job.version}`)
    await patcher.default({ module_or_path: `pkg/patcher_web_bg.wasm?${job.version}` })
    postMessage({ app: await (job.file ? iphone : android)(patcher, job) })
  } catch (error) {
    console.error(error)
    postMessage({ error: explain(error) })
  }
}
