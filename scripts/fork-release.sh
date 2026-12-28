#!/usr/bin/env bash
# Puts files on the fork's `latest` release and rewrites its notes from what it
# holds then, so the plugin and loader workflows can each refresh it without
# the other's links going missing.
#
#   bash scripts/fork-release.sh <file>...
#
# The Windows launcher downloads from releases/latest, so this release has to
# stay GitHub's latest one.
set -euo pipefail

title="Sunbird plugins and loaders"
if gh release view latest > /dev/null; then
   gh release upload latest "$@" --clobber
else
   gh release create latest "$@" --target "$GITHUB_SHA" --title "$title" --notes ""
fi

base="$GITHUB_SERVER_URL/$GH_REPO/releases/download/latest"
site=https://estrogencat.github.io/sunbird-changeendpoint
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

notes=$(mktemp)
trap 'rm -f "$notes"' EXIT
{
   echo "## Sunbird with this fork's changes"
   echo
   echo "The easiest way is $site, which has it for every device. Installing it this way keeps it up to date, and works over a Sunbird you already have:"
   echo
   echo "- Windows: download and open [sunbird-windows-x86_64.exe]($base/sunbird-windows-x86_64.exe)"
   echo "- Linux: run \`curl -fsSL $site/plugins/sunbird-linux.sh | sh\`"
   echo "- Android and iPhone: open $site on your phone"
   echo
   echo "If you turned off \"Auto-update Sunbird on launch\" for this fork before, you can turn it back on after that."
   echo
   echo "## Plugins"
   echo
   echo "Add $site/index.json (or estrogencat/sunbird-changeendpoint) as a plugin repository in Sunbird, or paste a link to install or reinstall a plugin."
   echo
   for name in "${assets[@]}"; do
      case $name in *.js) link "$name" ;; esac
   done
   echo
   echo "## Loaders"
   echo
   echo "Only needed to swap the file by hand:"
   echo
   for name in "${assets[@]}"; do
      case $name in *.dll | libphoenix-*) link "$name" ;; esac
   done
} > "$notes"
gh release edit latest --title "$title" --notes-file "$notes" --latest
