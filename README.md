<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/assets/sunbird-dark.svg">
  <img src=".github/assets/sunbird-light.svg" width="88" alt="">
</picture>

# Sunbird

A client modification and plugin platform for Discord Phoenix.

[sunbird.tools](https://sunbird.tools/) · [Discord](https://discord.gg/HuJbSbZctZ) · [Plugin API](crates/runtime/phoenix.d.ts) · [License](LICENSE)

</div>

Sunbird adds plugins and themes to Discord's new app. This is a fork that also lets you log in to servers that work like Discord, such as [Spacebar](https://spacebar.chat) and [Fluxer](https://fluxer.app), next to your normal Discord accounts.

**[Get Sunbird](https://estrogencat.github.io/sunbird-changeendpoint/)** · [Build it yourself](#build-it-yourself) · [Credits](#credits)

## Get Sunbird

Open **[the download page](https://estrogencat.github.io/sunbird-changeendpoint/)** on your device and follow the steps. It has Sunbird for Android, iPhone, Windows and Linux.

- **Updates:** Windows and Linux update by themselves, and Android tells you when there's a new version. On iPhone, make the app again on the download page.
- **Plugins and themes:** you'll find them in Discord's settings, under Sunbird.
- **Other servers:** pick one when you log in, or add your own under Sunbird → Servers.
- **Writing a plugin:** the [guide from the original Sunbird](https://github.com/sunbird-tools/sunbird#writing-a-plugin) works here too.

If something doesn't work in this version, please don't report it to Discord or the Sunbird team. They didn't make the changes in it.

## Build it yourself

You only need this if you want to change something. Pick what you want to build:

**[Windows](#windows)** · **[Linux](#linux)** · **[Mac](#mac)** · **[Android](#android)** · **[iPhone](#iphone)** · **[Download page](#download-page)** · **[Plugins](#plugins)**

Everything needs [Git](https://git-scm.com) and [Rust](https://rustup.rs). Get the code first, and run all the commands below in its folder:

```sh
git clone https://github.com/estrogencat/sunbird-changeendpoint
cd sunbird-changeendpoint
```

### Windows

Install [Visual Studio Build Tools](https://visualstudio.microsoft.com/downloads/) with "Desktop development with C++", and [LLVM](https://github.com/llvm/llvm-project/releases) (let its setup add it to PATH). Then open the "x64 Native Tools Command Prompt" from the Start menu:

```bat
cargo build --release -p phoenix-loader -p phoenix-inject
```

You get `phoenix.dll` and `phoenix-inject.exe` (the program that starts Discord with Sunbird) in `target\release`. To try yours, close Discord, copy `phoenix.dll` to `%LOCALAPPDATA%\Sunbird` and start Sunbird again.

### Linux

Install `clang` and your system's basic build tools (`build-essential` on Ubuntu and Debian, `base-devel` on Arch).

```sh
cargo build --release -p phoenix-loader
```

You get `target/release/libphoenix.so`. To try yours, close Discord, copy it to `~/.local/share/sunbird` and start Sunbird again.

> [!TIP]
> On Windows and Linux, the next update replaces your own build. Turn off "Auto-update Sunbird on launch" in Sunbird's settings to keep it.

### Mac

There's no ready-made download of this fork for Mac, and nobody has tried it there yet. The original Sunbird does run on Mac, so this is where to start:

```sh
xcode-select --install
cargo build --release -p phoenix-loader
```

You get `target/release/libphoenix.dylib`. For an Intel Mac, run `rustup target add x86_64-apple-darwin` once and add `--target x86_64-apple-darwin`.

### Android

This works on Linux. You need the [Android NDK](https://developer.android.com/ndk/downloads) in version 28, and these once:

```sh
rustup target add aarch64-linux-android armv7-linux-androideabi
cargo install cargo-ndk --locked --version 4.1.2
```

**1. Build Sunbird.** Change the first line to where your NDK is:

```sh
export ANDROID_NDK_ROOT=~/android-ndk-r28c
env "BINDGEN_EXTRA_CLANG_ARGS_aarch64-linux-android=--target=aarch64-linux-android28 --sysroot=$ANDROID_NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64/sysroot" \
  cargo ndk -t arm64-v8a -P 28 --link-builtins build --release -p phoenix-loader
cargo build --release -p patcher
```

**2. Get Discord.** The version this fork is tested with is in [`web/fork-discord.json`](web/fork-discord.json):

```sh
for part in base config.arm64_v8a config.xxhdpi config.en; do
  curl -L -o $part.apk https://tracker.vendetta.rocks/tracker/download/359211/$part
done
curl -O https://estrogencat.github.io/sunbird-changeendpoint/spacebar.js
```

**3. Put them together:**

```sh
target/release/patcher --merge --out sunbird.apk \
  --package com.discord.phoenix --label Sunbird \
  --loader target/aarch64-linux-android/release/libphoenix.so \
  --lib target/aarch64-linux-android/release/libshadowhook_nothing.so \
  --plugin spacebar.js \
  base.apk config.arm64_v8a.apk config.xxhdpi.apk config.en.apk
```

Copy `sunbird.apk` to your phone and open it. It installs next to your normal Discord.

For an older 32-bit phone, use `armeabi-v7a` in place of `arm64-v8a`, `armv7-linux-androideabi` in place of `aarch64-linux-android`, and `config.armeabi_v7a` in place of `config.arm64_v8a`.

### iPhone

You need a Mac with [Xcode](https://developer.apple.com/xcode/).

```sh
rustup target add aarch64-apple-ios
IPHONEOS_DEPLOYMENT_TARGET=16.0 cargo build --release --target aarch64-apple-ios -p phoenix-loader
```

You get `target/aarch64-apple-ios/release/libphoenix.dylib`. The download page puts it into the app, so run your own copy of that next.

### Download page

You need [Node.js](https://nodejs.org) 24, Python and the [GitHub CLI](https://cli.github.com). This gets the finished files of the latest version:

```sh
npm install -g esbuild
gh release download latest -R estrogencat/sunbird-changeendpoint --dir assets
```

To use your own iPhone build, put it in their place:

```sh
cp target/aarch64-apple-ios/release/libphoenix.dylib assets/libphoenix-ios.dylib
```

Then put the page together and open <http://localhost:8000>:

```sh
bash scripts/fork-site.sh assets site
python3 -m http.server --directory site
```

Putting it together changes `web/discord.json`. `git checkout web/discord.json` puts it back.

The page itself is in [`web/patcher`](web/patcher). If you changed the part that makes the apps, build that too, before you put the page together:

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --locked --version 0.2.130
cargo build --profile wasm --target wasm32-unknown-unknown -p patcher-web
wasm-bindgen --target web --no-typescript --out-dir pkg target/wasm32-unknown-unknown/wasm/patcher_web.wasm
tar czf assets/patcher.tar.gz pkg
```

### Plugins

You need [Node.js](https://nodejs.org) 24.

```sh
npm install -g esbuild binaryen
node web/tools/bundle-plugins.ts
```

You get all the plugins in `web/plugins`. Install one with **Install from File** in Sunbird's plugin settings.

### More details

[AGENTS.md](AGENTS.md) explains how the code is laid out, how to test changes and what to watch out for.

## Credits

This is a fork of [Sunbird](https://github.com/sunbird-tools/sunbird), and most of it is the work of the people who made that. Thank you!

<a href="https://github.com/sunbird-tools/sunbird/graphs/contributors">
  <img src="https://contrib.rocks/image?repo=sunbird-tools/sunbird" alt="Contributors" />
</a>

<sub>Licensed under [EUPL-1.2](LICENSE). Not affiliated with Discord.</sub>
