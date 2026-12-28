#!/usr/bin/env bash
# Puts together the site this fork's Sunbird updates from, laid out like
# upstream's, and the page people get it from (web/patcher), out of the
# `latest` release's files in <assets> and this checkout. Also writes
# web/version.json, which the release carries too.
#
#   bash scripts/fork-site.sh <assets> <dist>
#
# Writes no <dist> while the release still lacks a file, since the plugin and
# loader workflows each bring their own and whichever ends last has them all.
# Needs node and esbuild (ESBUILD).
set -euo pipefail

assets=$(cd "$1" && pwd)
mkdir -p "$2"
dist=$(cd "$2" && pwd)
rmdir "$dist"
cd "$(dirname "$0")/.."

loaders=(
   phoenix-windows-x86_64.dll
   libphoenix-linux-x86_64.so
   libphoenix-android-arm64.so
   libphoenix-android-armv7.so
)
# can be from an earlier build, when GitHub had no Mac for this one
iphone=libphoenix-ios.dylib
probes=(libshadowhook_nothing-arm64.so libshadowhook_nothing-armv7.so)
launcher=sunbird-windows-x86_64.exe
for name in "${loaders[@]}" "$iphone" "${probes[@]}" "$launcher" plugins.tar.gz patcher.tar.gz; do
   if [ ! -f "$assets/$name" ]; then
      echo "The latest release has no $name yet, so there is no site to put together."
      exit 0
   fi
done

# version.json names one version for every loader.
versions=$(cd "$assets" && grep -aohE 'phoenix-version:[A-Za-z0-9_.-]+;' "${loaders[@]}" | sort -u)
if [ "$(wc -l <<< "$versions")" != 1 ]; then
   echo "The loaders come from different builds: ${versions//$'\n'/ }" >&2
   exit 1
fi

packed=$(mktemp -d)
trap 'rm -rf "$packed"' EXIT
tar xzf "$assets/plugins.tar.gz" -C "$packed"
for name in "${loaders[@]}" "$iphone" "${probes[@]}" "$launcher"; do
   cp "$assets/$name" web/plugins/
done
cp "$packed"/*.wasm scripts/sunbird-linux.sh scripts/install-discord.sh web/plugins/
# only the Discord builds this fork was tested with
cp web/fork-discord.json web/discord.json
node web/tools/bundle-plugins.ts --packed "$packed/manifests.jsonl"

mkdir -p "$dist/plugins"
touch "$dist/.nojekyll"
cp web/version.json web/discord.json "$dist/"
cp -R web/plugins/. "$dist/plugins/"
# The launcher only comes from the release, as upstream's site was flagged for
# serving it unsigned. The frida files are for debugging.
rm -f "$dist/plugins/$launcher" "$dist"/plugins/frida-*

# the plugin repository people add by its address
repo=(account-switcher-pings lift-account-limit spacebar)
node web/tools/bundle-plugins.ts --out "$dist" "${repo[@]}"
node web/tools/fork-index.ts "$dist" "${repo[@]}"

# the page, with the patcher beside its scripts
mkdir "$dist/patcher"
cp web/patcher/index.html "$dist/"
cp web/patcher/*.js "$dist/patcher/"
tar xzf "$assets/patcher.tar.gz" -C "$dist/patcher"

versions=${versions#phoenix-version:}
echo "Put together ${versions%;} in $dist ($(du -sm "$dist" | cut -f1) MB)"
