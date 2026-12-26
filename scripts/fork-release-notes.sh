#!/usr/bin/env bash
# Writes the notes of the fork's `latest` release to $1 from the files it holds,
# so the plugin and loader workflows can each refresh it without the other's
# list going missing.
set -euo pipefail

out=$1
base="$GITHUB_SERVER_URL/$GH_REPO/releases/download/latest"
# read on its own, as a request that fails in <( ) goes unnoticed and the notes
# would lose their links.
names=$(gh release view latest --json assets --jq '.assets[].name' | sort)
if [ -z "$names" ]; then
   echo "GitHub lists no files for the latest release, so its notes stay as they are" >&2
   exit 1
fi
mapfile -t assets <<< "$names"

link() {
   echo "- [$1]($base/$1)"
}

{
   echo "Add https://estrogencat.github.io/sunbird-changeendpoint/index.json (or estrogencat/sunbird-changeendpoint) as a plugin repository in Sunbird, or paste a link to install or reinstall a plugin."
   echo
   echo "## Plugins"
   echo
   for name in "${assets[@]}"; do
      case $name in *.js) link "$name" ;; esac
   done
   loaders=()
   for name in "${assets[@]}"; do
      case $name in *.dll | *.so) loaders+=("$name") ;; esac
   done
   if [ ${#loaders[@]} -gt 0 ]; then
      echo
      echo "## Sunbird with this fork's changes"
      echo
      echo "Close Discord, then put the file for your system in place of Sunbird's own and start Sunbird again:"
      echo
      echo "- Windows: \`phoenix-windows-x86_64.dll\` as \`%LOCALAPPDATA%\\Sunbird\\phoenix.dll\`"
      echo "- Linux: \`libphoenix-linux-x86_64.so\` as \`~/.local/share/sunbird/libphoenix.so\`"
      echo
      echo "Turn off Sunbird's automatic updates first, or it puts its own version back."
      echo
      for name in "${loaders[@]}"; do
         link "$name"
      done
   fi
} > "$out"
