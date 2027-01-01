#!/bin/sh
# Installs Sunbird for Desktop Phoenix on macOS: a Sunbird app in
# /Applications (~/Applications for accounts that can't write there) that starts a re-signed copy of Discord Phoenix with the
# loader inserted. Discord's own app stays untouched, so its updates never undo
# Sunbird, and the copy is rebuilt whenever Discord changes.
#
#   curl -fsSL https://assets.sunbird.tools/plugins/sunbird-macos.sh | sh
#   curl -fsSL https://assets.sunbird.tools/plugins/sunbird-macos.sh | sh -s -- "/path/to/Discord Development.app"
#   curl -fsSL https://assets.sunbird.tools/plugins/sunbird-macos.sh | sh -s -- --uninstall
#   curl -fsSL https://assets.sunbird.tools/plugins/sunbird-macos.sh | sh -s -- --channel prerelease
#
# The launcher runs a newer copy of this with --launcher-only, which rewrites
# Sunbird.app where it is and keeps the loader it has.
#
# --channel stable|prerelease (or SUNBIRD_CHANNEL) picks where Sunbird updates
# from and saves it in launcher.conf, where Sunbird's settings switch it too.
# Running this again with --channel stable is how a prerelease that won't
# start goes back.
#
# SUNBIRD_SITE points it at a local server for testing. SUNBIRD_APP names
# the existing Sunbird.app a --launcher-only refresh rewrites, for when
# both install locations exist.
#
# Phoenix is signed with the hardened runtime, which ignores
# DYLD_INSERT_LIBRARIES and refuses libraries Discord did not sign. The copy is
# signed locally without it. Its restricted entitlements (keychain and app
# groups) can't come along, so the copy may ask you to log in once.
set -eu

# Everything runs from the last line, so a download cut short runs nothing.
main() {
site=${SUNBIRD_SITE:-https://assets.sunbird.tools}
home="$HOME/Library/Application Support/Sunbird"
launcher_only=
channel=${SUNBIRD_CHANNEL:-}
while :; do
   case ${1:-} in
      --launcher-only) launcher_only=1 ;;
      --channel=*) channel=${1#--channel=} ;;
      --channel)
         [ $# -ge 2 ] || { echo "--channel needs stable or prerelease." >&2; exit 1; }
         channel=$2
         shift
         ;;
      *) break ;;
   esac
   shift
done
case $channel in
   '' | stable | prerelease) ;;
   *)
      echo "There is no Sunbird channel named '$channel'. Use stable or prerelease." >&2
      exit 1
      ;;
esac
# /Applications is writable by admin accounts only. A refresh keeps Sunbird.app
# where it is, or where SUNBIRD_APP names when both locations exist.
app=
if [ -n "$launcher_only" ] && [ -n "${SUNBIRD_APP:-}" ]; then
   # An explicit destination fails closed: never rewrite a different
   # bundle than the one the caller selected and checked.
   case $SUNBIRD_APP in
      /Applications/Sunbird.app | "$HOME"/Applications/Sunbird.app)
         if [ -d "$SUNBIRD_APP" ]; then
            app=$SUNBIRD_APP
         else
            echo "Sunbird.app is gone from $SUNBIRD_APP; not refreshing another bundle." >&2
            exit 1
         fi
         ;;
      *)
         echo "SUNBIRD_APP must name /Applications/Sunbird.app or ~/Applications/Sunbird.app, not $SUNBIRD_APP" >&2
         exit 1
         ;;
   esac
fi
if [ -z "$app" ]; then
   if [ -n "$launcher_only" ] && [ -d /Applications/Sunbird.app ]; then
      app=/Applications/Sunbird.app
   elif [ -n "$launcher_only" ] && [ -d "$HOME/Applications/Sunbird.app" ]; then
      app="$HOME/Applications/Sunbird.app"
   elif [ -w /Applications ]; then
      app=/Applications/Sunbird.app
   else
      app="$HOME/Applications/Sunbird.app"
   fi
fi

# --keychain alone doesn't let codesign find the key on Sonoma. Read the
# list again on removal: another program may have added a keychain meanwhile.
search_list() {
   entries=$(/usr/bin/security list-keychains -d user) || return 1
   set -- "$1"
   listed=
   while read -r entry; do
      [ -n "$entry" ] || continue
      case $entry in
         \"*\") entry=${entry#\"}; entry=${entry%\"} ;;
         *) return 1 ;;
      esac
      if [ "$entry" = "$keychain" ]; then listed=1; else set -- "$@" "$entry"; fi
   done <<LIST
$entries
LIST
   if [ "$1" = add ]; then
      [ -z "$listed" ] || return 0
      set -- "$@" "$keychain"
   else
      [ -n "$listed" ] || return 0
   fi
   shift
   /usr/bin/security list-keychains -d user -s "$@"
}

if [ "${1:-}" = --uninstall ]; then
   # A hard kill while signing may have left this keychain in the search list.
   keychain="$home/signing.keychain-db"
   search_list remove || { echo "Couldn't restore the keychain search list." >&2; exit 1; }
   if [ -f "$keychain" ]; then
      /usr/bin/security delete-keychain "$keychain" 2>/dev/null || :
   fi
   # The login item Sunbird's settings add (`crates/ui-desktop/src/macos.rs`).
   agent="$HOME/Library/LaunchAgents/tools.sunbird.launcher.plist"
   [ ! -f "$agent" ] || /bin/launchctl bootout "gui/$(id -u)" "$agent" 2>/dev/null || true
   left=
   for item in "$home" /Applications/Sunbird.app "$HOME/Applications/Sunbird.app" "$agent"; do
      rm -rf "$item" 2>/dev/null || true
      if [ -e "$item" ] || [ -L "$item" ]; then
         echo "Couldn't remove $item. An admin account may have installed it." >&2
         left=1
      fi
   done
   [ -z "$left" ] || exit 1
   echo "Sunbird is uninstalled. Discord itself was not changed."
   exit 0
fi

if [ "$(uname -s)" != Darwin ]; then
   echo "This installer is for macOS." >&2
   exit 1
fi

# What the site serves is loaded into Discord, so only https, or plain http to
# this machine for testing.
case $site in
   https://*) proto='=https' ;;
   http://127.0.0.1 | http://127.0.0.1[:/]* | http://localhost | http://localhost[:/]*) proto='=http' ;;
   *)
      echo "SUNBIRD_SITE must be https:// or a localhost server, not $site" >&2
      exit 1
      ;;
esac

# DYLD_INSERT_LIBRARIES splits on colons, and the launcher quotes the rest.
case $home in
   *[:\"\$\`\\\']*)
      echo "Sunbird can't be installed under $home: it has a colon or quote." >&2
      exit 1
      ;;
esac

# Builds up to 0.1.0.2498 are com.discord.DesktopGpui. Package 2.0.2 took
# Electron Discord's ids (com.hnc.DiscordDevelopment and its siblings), as
# does Discord's bootstrap-only installer app.
is_phoenix() {
   [ -f "$1/Contents/Info.plist" ] || return 1
   [ -d "$1/Contents/Frameworks/Electron Framework.framework" ] && return 1
   [ -f "$1/Contents/Helpers/updater_bootstrap" ] && return 1
   case $(/usr/bin/plutil -extract CFBundleIdentifier raw "$1/Contents/Info.plist" 2>/dev/null) in
      com.discord.DesktopGpui | com.hnc.Discord*) return 0 ;;
   esac
   return 1
}

script="curl -fsSL $site/plugins/sunbird-macos.sh | sh -s --"
discord=${1:-}
if [ -n "$discord" ] && ! is_phoenix "$discord"; then
   echo "$discord is not Discord Phoenix. Pass the path of Discord Phoenix's app:" >&2
   echo "  $script \"/Applications/Discord Development.app\"" >&2
   exit 1
fi
if [ -z "$discord" ]; then
   # Discord's in-app installer puts its versioned bundles in Application
   # Support, where discovery must also work without a Spotlight index.
   found=$(
      {
         for dir in /Applications "$HOME/Applications" "$HOME/Applications/Discord Phoenix"; do
            for name in "Discord Phoenix" Discord "Discord PTB" "Discord Canary" "Discord Development"; do
               echo "$dir/$name.app"
            done
         done
         for root in "${DISCORD_USER_DATA_DIR:-}" "$HOME/Library/Application Support"; do
            [ -n "$root" ] || continue
            for channel_dir in discord discordcanary discordptb discorddevelopment; do
               # Patterns inside $( ) open with a paren: macOS's sh is bash 3.2,
               # which ends the substitution at a bare one.
               for build in "$root/$channel_dir"/phoenix-[0-9]*.[0-9]*.[0-9]*; do
                  case ${build##*/phoenix-} in (*[!0-9.]* | *.*.*.*) continue ;; esac
                  printf '%s\n' "$build"/*.app
               done
            done
         done
         /usr/bin/mdfind "kMDItemCFBundleIdentifier == 'com.discord.DesktopGpui' || kMDItemCFBundleIdentifier == 'com.hnc.Discord*'"
      } 2>/dev/null | while IFS= read -r path; do
         # Not Sunbird's own copy.
         [ "${path#"$home"/}" = "$path" ] || continue
         if is_phoenix "$path"; then
            (cd "$path" && pwd -P)
         fi
      done | awk '!seen[$0]++'
   )
   count=$(printf '%s' "$found" | grep -c '' || true)
   pick=1
   # stdin is this script under `curl | sh`, so keys come from the terminal,
   # as in install-discord.sh's menu. Without one, the first is taken.
   if [ "$count" -gt 1 ] && true 2>/dev/null 3<>/dev/tty; then
      exec 3<>/dev/tty
      echo "Found $count Discord Phoenix installs (arrows to move, Enter to use one):"
      labels=$(printf '%s\n' "$found" | while IFS= read -r path; do
         version=$(/usr/bin/plutil -extract CFBundleShortVersionString raw "$path/Contents/Info.plist" 2>/dev/null || true)
         echo "${version:+$version  }$path"
      done)
      tty_mode=$(stty -g <&3)
      # Keys typed meanwhile are dropped instead of landing on the prompt.
      restore() {
         stty min 0 time 0 <&3
         dd bs=4096 count=1 <&3 >/dev/null 2>&1
         stty "$tty_mode" <&3
         printf '\033[?25h' >&3
      }
      trap restore EXIT
      trap 'exit 130' INT TERM
      stty -icanon -echo min 1 <&3
      esc=$(printf '\033')
      printf '\033[?25l' >&3
      while :; do
         printf '%s\n' "$labels" | awk -v c="$pick" '{
            printf (NR == c ? "\033[1;36m> %s\033[0m" : "  %s"), $0; printf "\033[K\n"
         }' >&3
         key=$(dd bs=1 count=1 <&3 2>/dev/null)
         case $key in
            "$esc") key=$(dd bs=1 count=2 <&3 2>/dev/null) ;;
         esac
         case $key in
            '') break ;;
            '[A' | OA | k) [ "$pick" -gt 1 ] && pick=$((pick - 1)) || : ;;
            '[B' | OB | j) [ "$pick" -lt "$count" ] && pick=$((pick + 1)) || : ;;
            q) exit 1 ;;
         esac
         printf '\033[%dA' "$count" >&3
      done
      restore
      trap - EXIT INT TERM
      exec 3<&-
   fi
   discord=$(printf '%s\n' "$found" | sed -n "${pick}p")
fi
if [ -z "$discord" ]; then
   cat >&2 <<EOF
Couldn't find Discord Phoenix in /Applications, ~/Applications, Discord's data folders or Spotlight.

Install Discord Phoenix, then run this again, with its path if it lives
somewhere else:
  $script "/path/to/Discord Development.app"
EOF
   exit 1
fi
discord=$(cd "$discord" && pwd -P)
echo "Using Discord Phoenix at $discord"

# Single-quotes a value for the generated launcher.
q() { printf "'%s'" "$(printf %s "$1" | sed "s/'/'\\\\''/g")"; }

# An earlier install may have used the other folder.
for other in /Applications/Sunbird.app "$HOME/Applications/Sunbird.app"; do
   if [ -z "$launcher_only" ] && [ "$other" != "$app" ] && [ -e "$other" ]; then
      rm -rf "$other" 2>/dev/null || echo "Couldn't remove the older $other; leaving it." >&2
   fi
done
mkdir -p "$home" "$app/Contents/MacOS" "$app/Contents/Resources"

# The launcher brings the loader up to the site's version and the copy up to
# Discord's before each start, and keeps what it has when offline. Each run
# downloads and copies to its own name, so two starts at once never use a
# half-written file. It is written beside and renamed into place, since a
# running launcher may be what rewrites it.
cat >"$app/Contents/MacOS/sunbird.new" <<EOF
#!/bin/sh
home=$(q "$home")
site=$(q "$site")
discord=$(q "$discord")
app=$(q "$app")
copy="\$home/Sunbird.app"
data=
# Discord's own installer adds a phoenix-<version> folder for each build and
# deletes old ones, so a saved build there gives way to the newest one.
case \$discord in
   */phoenix-[0-9]*/*)
      builds=\${discord%/phoenix-[0-9]*/*}
      rest=\${discord#"\$builds"/phoenix-*/}
      newest=\$(for dir in "\$builds"/phoenix-[0-9]*.[0-9]*.[0-9]*; do
         case \${dir##*/phoenix-} in (*[!0-9.]* | *.*.*.*) continue ;; esac
         [ -e "\$dir/\$rest" ] && printf '%s\\n' "\${dir##*/phoenix-}"
      done | sort -t. -k1,1n -k2,2n -k3,3n | tail -n 1)
      [ -n "\$newest" ] && discord=\$builds/phoenix-\$newest/\$rest
      # Phoenix keeps such an install's data in <root>/phoenix only while it
      # runs from there, and the copy runs from Sunbird's home.
      if [ -e "\$builds/installer.db" ] || [ -e "\$builds/install-state" ]; then
         data=\$builds/phoenix
      fi
      ;;
esac
# Package 2.0.2 renamed the executable to "Discord Development".
exe=\$(/usr/bin/plutil -extract CFBundleExecutable raw "\$discord/Contents/Info.plist" 2>/dev/null || echo Discord)
# Intel Macs, and Apple silicon running Discord's Intel build under Rosetta,
# load the x86_64 loader. Launch Services runs this script under Rosetta when
# it is installed, where uname says x86_64, so ask the hardware.
arch=arm64
case \$(/usr/bin/file -b "\$discord/Contents/MacOS/\$exe" 2>/dev/null) in
   *arm64*) ;;
   *x86_64*) arch=x86_64 ;;
esac
[ "\$(/usr/sbin/sysctl -n hw.optional.arm64 2>/dev/null)" = 1 ] || arch=x86_64
loader_fits() { /usr/bin/file -b "\$home/libphoenix.dylib" 2>/dev/null | grep -q "\$arch"; }
# Bumped when the copy's branding or signature changes, so existing copies are
# rebuilt.
brand=6
fetch() { /usr/bin/curl -fsSL --connect-timeout 3 --proto $proto --proto-redir =https "\$@" 2>/dev/null; }
# CRC-32 as version.json lists it: gzip's trailer holds it, little-endian.
crc32() { gzip -c <"\$1" | tail -c8 | od -An -N4 -tu4 | tr -d ' \\n'; }
# "<release> <version> <crc>" of the loader version.json's discord_loaders
# keeps for Discord build \$1 on platform \$2, the last release that ran on a
# build the newest no longer does. The map comes last in version.json and
# pretty-printed (web/tools/bundle-plugins.ts), one key per line.
mapped() {
   printf '%s\n' "\$manifest" | /usr/bin/awk -v build="\"\$1\":" -v key="\"\$2\":" '
      { line = \$0; gsub(/[ \t\r]/, "", line) }
      !map { if (line == "\"discord_loaders\":{") { map = 1; depth = 1 }; next }
      {
         if (depth == 1 && index(line, build) == 1) entry = 1
         if (entry && depth == 2 && index(line, "\"release\":\"") == 1) { release = substr(line, 12); sub(/".*/, "", release) }
         if (entry && depth == 2 && index(line, "\"version\":\"") == 1) { version = substr(line, 12); sub(/".*/, "", version) }
         if (entry && depth == 3 && index(line, key) == 1) { crc = substr(line, length(key) + 1); sub(/[^0-9].*/, "", crc) }
         depth += gsub(/[{]/, "", line) - gsub(/[}]/, "", line)
         if ((entry && depth == 1) || depth <= 0) exit
      }
      END { if (release != "" && version != "" && crc != "") print release, version, crc }'
}
# A bundle's build as Sunbird's runtime reads it: the release and build
# number, or the build alone once it carries the release (2.0.100825).
bundle_build() {
   short=\$(/usr/bin/plutil -extract CFBundleShortVersionString raw "\$1/Contents/Info.plist" 2>/dev/null) &&
      number=\$(/usr/bin/plutil -extract CFBundleVersion raw "\$1/Contents/Info.plist" 2>/dev/null) || return 0
   case \$number in
      *.*) echo "\$number" ;;
      *) echo "\$short.\$number" ;;
   esac
}
version_gt() {
   [ -n "\$1" ] && [ -n "\$2" ] && /usr/bin/awk -v a="\$1" -v b="\$2" 'BEGIN {
      na = split(a, pa, "."); nb = split(b, pb, ".");
      n = (na > nb) ? na : nb;
      for (i = 1; i <= n; i++) {
         va = pa[i] + 0; vb = pb[i] + 0;
         if (va != vb) exit (va > vb) ? 0 : 1;
      }
      exit 1;
   }'
}
fail() {
   /usr/bin/osascript -e 'on run argv' -e 'display alert "Sunbird" message (item 1 of argv)' \\
      -e 'end run' -- "\$1" >/dev/null 2>&1
   echo "\$1" >&2
   exit 1
}

# Sunbird's settings write this into the runtime's home; a loader that is
# already here is kept when they turn updates off. --update always checks.
conf="\${data:-\${LIBDISCORD_DATA_DIR:-\$HOME/Library/Application Support/libdiscord}}/sunbird/launcher.conf"
auto_update=\$(sed -nE 's/^[[:space:]]*auto_update[[:space:]]*=[[:space:]]*(true|false)[[:space:]]*\$/\1/p' "\$conf" 2>/dev/null | tail -n 1)
# The update channel is launcher.conf's, or SUNBIRD_CHANNEL's (the installer's
# --channel), which is saved there for Sunbird's settings and later starts. It
# is unset after, so a restart follows a switch made in the settings since.
channel=\$(sed -n 's/^ *channel *= *//p' "\$conf" 2>/dev/null | tail -n 1 | tr -d ' \\r')
[ "\$channel" = prerelease ] || channel=stable
case \${SUNBIRD_CHANNEL:-} in
   '') ;;
   stable | prerelease)
      if [ "\$SUNBIRD_CHANNEL" != "\$channel" ]; then
         mkdir -p "\${conf%/*}" &&
            { grep -v '^ *channel *=' "\$conf" 2>/dev/null; echo "channel=\$SUNBIRD_CHANNEL"; } >"\$conf.\$\$" &&
            mv -f "\$conf.\$\$" "\$conf"
      fi
      channel=\$SUNBIRD_CHANNEL
      ;;
   *) echo "Ignoring SUNBIRD_CHANNEL=\$SUNBIRD_CHANNEL, which is neither stable nor prerelease." >&2 ;;
esac
unset SUNBIRD_CHANNEL
# The icon Sunbird's settings chose: an image they drew beside the config as
# icon-<crc>.icns, Discord's own, or Sunbird's mark.
icon=\$(sed -n 's/^ *icon *= *//p' "\$conf" 2>/dev/null | tail -n 1 | tr -d ' \\r')
icns=
case \$icon in
   custom)
      for found in "\${conf%/*}"/icon-*.icns; do
         [ -f "\$found" ] && icns=\$found
      done
      [ -n "\$icns" ] || icon=
      ;;
   discord) ;;
   *) icon= ;;
esac
# Empty for Sunbird's mark, so copies from before the setting need no rebuild.
icon_stamp=\$icon\${icns:+ \${icns##*/}}
base=\$site
[ "\$channel" = prerelease ] && base=\$site/prerelease
# Prerelease loaders carry -pre. in their version, so a loader from the other
# channel is replaced even with updates off.
case \$(cat "\$home/version" 2>/dev/null) in
   *-pre.*) have=prerelease ;;
   *) have=stable ;;
esac
manifest= version= updated=
if [ "\${1:-}" = --update ] || ! loader_fits || [ "\$have" != "\$channel" ] ||
   [ "\$auto_update" != false ]; then
   manifest=\$(fetch --max-time 5 "\$base/version.json")
   version=\$(printf '%s\\n' "\$manifest" | sed -n 's/.*"loader": *"\([^"]*\)".*/\1/p')
fi
# A changed installer on the site rewrites this launcher, and the new one
# carries on with this start. Any failure keeps this one.
crc=\$(printf '%s\\n' "\$manifest" | sed -n 's/.*"sunbird-macos.sh": *\([0-9]*\).*/\1/p')
if [ -n "\$crc" ] && [ "\${1:-}" != --update ] && [ -z "\${SUNBIRD_SELF_UPDATED:-}" ] &&
   [ "\$auto_update" != false ] &&
   [ -w "\$app/Contents" ] && [ -w "\$app/Contents/MacOS" ] &&
   [ "\$crc" != "\$(cat "\$home/installer.crc" 2>/dev/null)" ]; then
   tmp=\$(mktemp "\$home/installer.XXXXXX")
   if fetch --max-time 30 -o "\$tmp" "\$base/plugins/sunbird-macos.sh" &&
      [ "\$(head -c 9 "\$tmp")" = '#!/bin/sh' ] && [ "\$(crc32 "\$tmp")" = "\$crc" ] &&
      SUNBIRD_SITE=\$site SUNBIRD_APP=\$app sh "\$tmp" --launcher-only "\$discord" >/dev/null 2>&1; then
      rm -f "\$tmp"
      exec env SUNBIRD_SELF_UPDATED=1 "\$app/Contents/MacOS/sunbird" "\$@"
   fi
   rm -f "\$tmp"
fi
unset SUNBIRD_SELF_UPDATED
# An explicit build choice in install-discord.sh takes precedence over
# an update in the copy until the chosen app has been copied successfully.
discord_build=\$(bundle_build "\$discord")
newer_copy() {
   [ -d "\$copy" ] && ! grep -qx reinstall "\$home/stamp" 2>/dev/null &&
      version_gt "\$(bundle_build "\$copy")" "\$discord_build"
}
# The Discord build this start runs: the copy, when Discord's updater left a
# newer build in it than Discord Phoenix has (the rebuild below keeps it), else
# Discord Phoenix's. One the newest loader no longer runs on gets the last
# loader that did, which the site keeps at its root for every channel.
build=\$discord_build
if newer_copy; then
   build=\$(bundle_build "\$copy")
fi
case \$build in *[!0-9.]* | .* | *.) build= ;; esac
from=\$base/plugins/libphoenix-macos-\$arch.dylib
want=\$(printf '%s\\n' "\$manifest" | sed -n "s/.*\"libphoenix-macos-\$arch.dylib\": *\([0-9]*\).*/\1/p")
old=
[ -n "\$build" ] && [ -n "\$version" ] && old=\$(mapped "\$build" "macos-\$arch")
case \$old in
   v[0-9]*' '*' '[0-9]*)
      release=\${old%% *} rest=\${old#* }
      case \$release\${rest%% *} in
         *[!A-Za-z0-9.-]*) ;;
         *)
            version=\${rest%% *} want=\${rest#* }
            from=\$site/loaders/\$release/libphoenix-macos-\$arch.dylib
            ;;
      esac
      ;;
esac
if [ -n "\$version" ] && { [ "\$1" = --update ] || ! loader_fits || [ "\$version" != "\$(cat "\$home/version" 2>/dev/null)" ]; }; then
   # dyld refuses to start Discord when the inserted library isn't one, so a
   # captive portal's page must never replace it.
   tmp=\$(mktemp "\$home/libphoenix.dylib.XXXXXX")
   if [ -n "\$tmp" ] && fetch --max-time 60 -o "\$tmp" "\$from" &&
      [ -n "\$want" ] && [ "\$(crc32 "\$tmp")" = "\$want" ] &&
      echo "\$version" >"\$tmp.version" && mv -f "\$tmp" "\$home/libphoenix.dylib"; then
      updated=1
      mv -f "\$tmp.version" "\$home/version" || {
         rm -f "\$home/version"
         echo "Loader installed but its version could not be recorded." >&2
      }
   fi
   [ -z "\$tmp" ] || rm -f "\$tmp" "\$tmp.version"
fi
if [ "\$1" = --update ]; then
   [ -n "\$updated" ]
   exit \$?
fi
[ -d "\$discord" ] || fail "Discord Phoenix is gone from \$discord. Run the Sunbird installer again."

# A different signer needs a fresh permission, not a reset of the old one.
# Give a replacement key a new id too, so it won't meet the old grant.
keychain="\$home/signing.keychain-db"
identity() {
   [ -f "\$keychain" ] && /usr/bin/security unlock-keychain -p '' "\$keychain" >/dev/null 2>&1 || return 1
   # A local certificate isn't trusted by macOS, so don't ask for valid identities only.
   identities=\$(/usr/bin/security find-identity -p codesigning "\$keychain" 2>/dev/null) ||
      fail "Couldn't read Sunbird's signing identity. Try opening Sunbird again."
   leaf=\$(printf '%s\\n' "\$identities" | awk '/"Sunbird Local"/ && length(\$2) == 40 && \$2 ~ /^[0-9A-Fa-f]+\$/ { print \$2; exit }')
   [ -n "\$leaf" ] || return 1
   id=tools.sunbird.client.\$leaf
   requirement="identifier \\"\$id\\" and certificate leaf = H\\"\$leaf\\""
}

# The uninstaller and launcher remove the same entry. macOS sh is Bash 3.2.
$(typeset -f search_list)

make_identity() (
   umask 077
   # Only the encrypted transfer file reaches disk. Import a non-exportable
   # key with codesign as its only preauthorized application.
   pass=\$(/usr/bin/openssl rand -hex 32) || exit 1
   trap 'rm -f "\$lock/import.p12"' EXIT
   printf '%s\\n' '[req]' 'distinguished_name=dn' 'x509_extensions=ext' '[dn]' '[ext]' \\
      'basicConstraints=critical,CA:FALSE' 'keyUsage=critical,digitalSignature' \\
      'extendedKeyUsage=critical,codeSigning' >"\$lock/cert.conf" || exit 1
   /usr/bin/openssl req -new -x509 -nodes -newkey rsa:2048 -days 7300 -subj '/CN=Sunbird Local' \\
      -config "\$lock/cert.conf" -keyout /dev/stdout 2>/dev/null |
      /usr/bin/openssl pkcs12 -export -name 'Sunbird Local' -passout fd:3 3<<PASS -out "\$lock/import.p12" || exit 1
\$pass
PASS
   if [ -e "\$keychain" ]; then
      mv "\$keychain" "\$pending" || exit 1
   fi
   /usr/bin/security create-keychain -p '' "\$keychain" &&
      /usr/bin/security unlock-keychain -p '' "\$keychain" &&
      /usr/bin/security import "\$lock/import.p12" -f pkcs12 -P "\$pass" -x -T /usr/bin/codesign -k "\$keychain" >/dev/null
)

needs_rebuild() {
   [ "\$stamp" != "\$(cat "\$home/stamp" 2>/dev/null)" ] || ! identity ||
      ! /usr/bin/codesign -d -r- "\$copy" 2>&1 | grep -iqxF "designated => \$requirement" ||
      ! /usr/bin/codesign --verify -R "=\$requirement" "\$copy" >/dev/null 2>&1
}
# Discord's updater may have put a build in the copy whose executable has
# another name than Discord Phoenix's.
copy_exe() { /usr/bin/plutil -extract CFBundleExecutable raw "\$copy/Contents/Info.plist" 2>/dev/null || echo "\$exe"; }
has_sunbird() { /usr/sbin/lsof -nP -p "\$1" 2>/dev/null | grep -q libphoenix; }
pids_of() {
   /bin/ps -axo pid=,comm= | /usr/bin/awk -v phoenix="\$1" -v copy="\$2" \
      '{ pid = \$1; sub(/^ *[0-9]+ /, ""); if (\$0 == phoenix || \$0 == copy) print pid }'
}
# The copy is running with Sunbird: replacing it now would pull its files out
# from under it, so the rebuild waits for the next start.
copy_live() {
   path="\$copy/Contents/MacOS/\$(copy_exe)"
   for pid in \$(pids_of "\$path" "\$path"); do has_sunbird "\$pid" && return 0; done
   return 1
}
# A new icon alone waits for Discord to quit: it runs from the copy, which a
# rebuild replaces, and Sunbird shows the icon in the Dock meanwhile.
needs_icon() {
   [ "\$icon_stamp" != "\$(cat "\$home/icon.stamp" 2>/dev/null)" ] &&
      ! /bin/ps -axo comm= | grep -qxF "\$copy/Contents/MacOS/\$(copy_exe)"
}
stamp="\$(/usr/bin/stat -f '%m %z' "\$discord/Contents/MacOS/\$exe") brand \$brand data \$data"
lock="\$home/rebuild.lock"
pending="\$home/signing.pending"
# A rebuild that was killed leaves its lock, and maybe our keychain listed.
if [ -d "\$lock" ] || { { needs_rebuild || needs_icon; } && ! copy_live; }; then
   locked=
   tmp=
   # An interrupted import must not overwrite the last usable keychain on retry.
   restore_key() {
      [ ! -f "\$pending" ] || mv -f "\$pending" "\$keychain"
   }
   cleanup() {
      if [ -n "\$tmp" ]; then
         if [ -d "\$tmp/old.app" ] && [ ! -e "\$copy" ]; then
            mv "\$tmp/old.app" "\$copy" || echo "Previous copy kept in \$tmp/old.app" >&2
         fi
         [ -d "\$tmp/old.app" ] || rm -rf "\$tmp"
      fi
      # The lock stays if this fails, so the next start tries it again.
      search_list remove && restore_key || return 1
      rm -rf "\$lock"
   }
   # After a restart another program can have the owner's number, but not its start.
   started() { LC_ALL=C TZ=UTC /bin/ps -o lstart= -p "\$1" 2>/dev/null; }
   for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
      if mkdir -m 700 "\$lock" 2>/dev/null; then
         trap cleanup EXIT
         trap 'exit 130' INT TERM HUP
         echo "\$\$ \$(started \$\$)" >"\$lock/pid" || fail "Couldn't record the rebuild lock."
         locked=1
         break
      fi
      [ -d "\$lock" ] || break
      owner=\$(cat "\$lock/pid" 2>/dev/null)
      case \$owner in
         [1-9]*' '*) [ "\$owner" = "\${owner%% *} \$(started "\${owner%% *}")" ] && { sleep 0.5; continue; } ;;
         *) [ -n "\$(/usr/bin/find "\$lock" -maxdepth 0 -mmin +5 2>/dev/null)" ] || { sleep 0.5; continue; } ;;
      esac
      # Only one waiter may reclaim a dead owner's lock, which takes it no time.
      # One that was killed over it doesn't keep the others from it for good.
      [ -z "\$(/usr/bin/find "\$lock/recover" -maxdepth 0 -mmin +1 2>/dev/null)" ] || rmdir "\$lock/recover" 2>/dev/null || :
      if mkdir "\$lock/recover" 2>/dev/null && [ "\$owner" = "\$(cat "\$lock/pid" 2>/dev/null)" ]; then
         rm -rf "\$lock"
      fi
   done
   if [ -n "\$locked" ]; then
      # A hard kill skips the exit trap, but leaves the lock behind.
      search_list remove && restore_key || fail "Couldn't restore Sunbird's signing keychain."
   elif { needs_rebuild || needs_icon; } && ! copy_live; then
      [ -d "\$lock" ] && fail "Another start is rebuilding Sunbird. Open it again in a moment."
      # Without write access an old icon is no reason to stay closed.
      needs_rebuild && fail "Couldn't rebuild Sunbird. Check that its folder is writable and try again."
   fi
   if [ -n "\$locked" ] && { needs_rebuild || needs_icon; } && ! copy_live; then
      identity || { make_identity && identity; } || fail "Couldn't create Sunbird's local signing identity."
      source=\$discord
      if newer_copy; then
         source=\$copy
      fi
      tmp=\$(mktemp -d "\$home/Sunbird.XXXXXX") || fail "Couldn't create the staging folder."
      new="\$tmp/Sunbird.app"
      # A clone on APFS, so the copy takes no space until Discord updates.
      if ! /bin/cp -cR "\$source" "\$new" 2>/dev/null; then
         rm -rf "\$new"
         /usr/bin/ditto "\$source" "\$new" || fail "Couldn't copy Discord Phoenix."
      fi
      /usr/bin/xattr -cr "\$new"
      # Named and drawn as Sunbird in the Dock, the app switcher and the menu
      # bar. The asset catalog's icon outranks CFBundleIconFile, so its name goes.
      plist="\$new/Contents/Info.plist"
      /usr/bin/plutil -replace CFBundleIdentifier -string "\$id" "\$plist" &&
         /usr/bin/plutil -replace CFBundleName -string Sunbird "\$plist" &&
         /usr/bin/plutil -replace CFBundleDisplayName -string Sunbird "\$plist" &&
         { /usr/bin/plutil -extract LSEnvironment xml1 -o - "\$plist" >/dev/null 2>&1 ||
            /usr/bin/plutil -insert LSEnvironment -xml '<dict/>' "\$plist"; } &&
         /usr/bin/plutil -replace LSEnvironment.DYLD_INSERT_LIBRARIES -string "\$home/libphoenix.dylib" "\$plist" &&
         /usr/bin/plutil -replace LSEnvironment.SUNBIRD -string $(q "$app") "\$plist" &&
         if [ -n "\$data" ]; then
            /usr/bin/plutil -replace LSEnvironment.LIBDISCORD_DATA_DIR -string "\$data" "\$plist"
         else
            /usr/bin/plutil -remove LSEnvironment.LIBDISCORD_DATA_DIR "\$plist" 2>/dev/null || :
         fi ||
         fail "Couldn't configure Sunbird's Info.plist."
      # Sunbird's settings tell the three apart by these names. Discord's own
      # icon is put back by name, since a copy rebuilt from itself lost them.
      case \$icon in
         custom) drawn=Custom from=\$icns ;;
         discord)
            drawn= from=
            for key in CFBundleIconName CFBundleIconFile; do
               value=\$(/usr/bin/plutil -extract \$key raw "\$discord/Contents/Info.plist" 2>/dev/null) &&
                  /usr/bin/plutil -replace \$key -string "\$value" "\$plist"
            done
            ;;
         *) drawn=Sunbird from=\$home/Sunbird.icns ;;
      esac
      if [ -n "\$drawn" ] && [ -f "\$from" ]; then
         cp "\$from" "\$new/Contents/Resources/\$drawn.icns"
         /usr/bin/plutil -remove CFBundleIconName "\$plist" 2>/dev/null || true
         /usr/bin/plutil -replace CFBundleIconFile -string "\$drawn" "\$plist"
      fi
      # Helpers keep Discord's own signatures. Pin both the copy's id and the
      # local certificate, without trusting that certificate system-wide.
      search_list add || fail "Couldn't make Sunbird's signing key available."
      /usr/bin/codesign --force --keychain "\$keychain" --sign "\$leaf" --timestamp=none \\
         --requirements "=designated => \$requirement" "\$new" >/dev/null 2>&1
      signed=\$?
      search_list remove || fail "Couldn't restore the keychain search list."
      if [ "\$signed" != 0 ] || ! /usr/bin/codesign --verify --strict -R "=\$requirement" "\$new" 2>/dev/null; then
         fail "Couldn't sign the copy of Discord Phoenix."
      fi
      if [ -f "\$pending" ]; then
         mv -f "\$pending" "\$home/signing.previous" || fail "Couldn't keep the previous signing keychain."
      fi
      # Signing can take long enough for a running copy to appear.
      if copy_live; then
         cleanup || fail "Couldn't restore the keychain search list."
         trap - EXIT INT TERM HUP
         exec /usr/bin/open -a "\$copy" --args "\$@"
      fi
      # The old copy steps aside and comes back if the new one can't take over.
      if [ -d "\$copy" ]; then
         mv "\$copy" "\$tmp/old.app" || fail "Couldn't replace the copy of Discord Phoenix."
      fi
      mv "\$new" "\$copy" || fail "Couldn't replace the copy of Discord Phoenix."
      rm -rf "\$tmp" "\$home/Discord.app"
      echo "\$stamp" >"\$home/stamp"
      echo "\$icon_stamp" >"\$home/icon.stamp"
      # The Dock and Finder cache icons by path until told the bundle changed.
      /System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "\$copy" 2>/dev/null || true
   fi
   if [ -n "\$locked" ]; then
      cleanup || fail "Couldn't restore the keychain search list."
      trap - EXIT INT TERM HUP
   fi
fi

# This launcher is what Finder, Launchpad and Spotlight list, so it wears the
# same icon. Signing it again is what the installer does on every refresh.
case \$icon in
   custom) from=\$icns ;;
   discord)
      from=\$(/usr/bin/plutil -extract CFBundleIconFile raw "\$discord/Contents/Info.plist" 2>/dev/null)
      from=\$discord/Contents/Resources/\${from%.icns}.icns
      ;;
   *) from=\$home/Sunbird.icns ;;
esac
worn=\$app/Contents/Resources/Sunbird.icns
if [ -f "\$from" ] && [ -w "\$app/Contents/Resources" ] && ! cmp -s "\$from" "\$worn"; then
   cp "\$from" "\$worn.\$\$" && mv -f "\$worn.\$\$" "\$worn" &&
      /usr/bin/codesign --force --sign - "\$app" >/dev/null 2>&1
   /System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "\$app" 2>/dev/null || true
fi

[ -f "\$home/libphoenix.dylib" ] ||
   fail "Sunbird hasn't been downloaded yet. Check your connection and open Sunbird again."

# A second Discord hands off to the running one and exits, so one running
# without Sunbird, Discord Phoenix itself or the copy, is quit first. One that
# has Sunbird is brought forward by open.
pids= sunbird=
for pid in \$(pids_of "\$discord/Contents/MacOS/\$exe" "\$copy/Contents/MacOS/\$(copy_exe)"); do
   pids="\$pids \$pid"
   has_sunbird "\$pid" && sunbird=1
done
if [ -n "\$pids" ] && [ -z "\$sunbird" ]; then
   kill \$pids 2>/dev/null
   for _ in 1 2 3 4 5 6 7 8 9 10; do
      alive=
      for pid in \$pids; do kill -0 "\$pid" 2>/dev/null && alive=1; done
      [ -z "\$alive" ] && break
      sleep 0.5
   done
   [ -z "\$alive" ] || fail "Discord is still running. Quit it, then open Sunbird again."
fi
exec /usr/bin/open -a "\$copy" --args "\$@"
EOF
chmod +x "$app/Contents/MacOS/sunbird.new"
mv -f "$app/Contents/MacOS/sunbird.new" "$app/Contents/MacOS/sunbird"
# The launcher compares this with the site's installer to know when to
# replace itself. A piped install has no file to hash, so its first start
# fetches the installer once.
if [ "${0#*/}" != "$0" ] && [ -f "$0" ]; then
   gzip -c <"$0" | tail -c8 | od -An -N4 -tu4 | tr -d ' \n' >"$home/installer.crc"
else
   rm -f "$home/installer.crc"
fi

# Sunbird's mark, the dashboard's sun, drawn with AppKit so no image ships.
make_icon() {
   work=$(mktemp -d)
   /usr/bin/osascript -l JavaScript - "$work/icon.png" >/dev/null 2>&1 <<'JS' || { rm -rf "$work"; return 1; }
function run(argv) {
   ObjC.import('AppKit');
   const size = 1024, center = size / 2, unit = (size / 32) * 0.86;
   const rep = $.NSBitmapImageRep.alloc.initWithBitmapDataPlanesPixelsWidePixelsHighBitsPerSampleSamplesPerPixelHasAlphaIsPlanarColorSpaceNameBytesPerRowBitsPerPixel(
      null, size, size, 8, 4, true, false, $.NSDeviceRGBColorSpace, 0, 0);
   $.NSGraphicsContext.saveGraphicsState;
   $.NSGraphicsContext.setCurrentContext($.NSGraphicsContext.graphicsContextWithBitmapImageRep(rep));
   [[14, 0x1e1f22], [12, 0xf59e0b], [5, 0xfff3b0]].forEach(([r, rgb]) => {
      $.NSColor.colorWithSRGBRedGreenBlueAlpha((rgb >> 16 & 255) / 255, (rgb >> 8 & 255) / 255, (rgb & 255) / 255, 1).setFill;
      $.NSBezierPath.bezierPathWithOvalInRect($.NSMakeRect(center - r * unit, center - r * unit, 2 * r * unit, 2 * r * unit)).fill;
   });
   $.NSGraphicsContext.restoreGraphicsState;
   rep.representationUsingTypeProperties($.NSBitmapImageFileTypePNG, $()).writeToFileAtomically(argv[0], true);
}
JS
   mkdir "$work/Sunbird.iconset"
   for size in 16 32 128 256 512; do
      /usr/bin/sips -z $size $size "$work/icon.png" --out "$work/Sunbird.iconset/icon_${size}x${size}.png" >/dev/null &&
         /usr/bin/sips -z $((size * 2)) $((size * 2)) "$work/icon.png" \
            --out "$work/Sunbird.iconset/icon_${size}x${size}@2x.png" >/dev/null || { rm -rf "$work"; return 1; }
   done
   /usr/bin/iconutil -c icns "$work/Sunbird.iconset" -o "$1"
   status=$?
   rm -rf "$work"
   return $status
}
# A refresh reuses the icon drawn at install.
if [ -n "$launcher_only" ] && [ -f "$home/Sunbird.icns" ]; then
   cp "$home/Sunbird.icns" "$app/Contents/Resources/Sunbird.icns"
elif make_icon "$home/Sunbird.icns"; then
   cp "$home/Sunbird.icns" "$app/Contents/Resources/Sunbird.icns"
else
   echo "Couldn't draw Sunbird's icon; it keeps a plain one." >&2
fi
cat >"$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
   <key>CFBundleExecutable</key><string>sunbird</string>
   <key>CFBundleIdentifier</key><string>tools.sunbird.launcher</string>
   <key>CFBundleName</key><string>Sunbird</string>
   <key>CFBundleDisplayName</key><string>Sunbird</string>
   <key>CFBundleIconFile</key><string>Sunbird</string>
   <key>CFBundlePackageType</key><string>APPL</string>
   <key>CFBundleShortVersionString</key><string>1.0</string>
   <key>LSMinimumSystemVersion</key><string>13.0</string>
   <key>LSUIElement</key><true/>
   <key>LSArchitecturePriority</key><array><string>arm64</string><string>x86_64</string></array>
</dict>
</plist>
EOF
/usr/bin/codesign --force --sign - "$app" >/dev/null 2>&1 || true
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$app" 2>/dev/null || true

if [ -n "$launcher_only" ] && [ -f "$home/libphoenix.dylib" ]; then
   echo "Sunbird's launcher is refreshed."
   exit 0
fi
# First download now, so a missing network shows up here rather than as a
# Discord without Sunbird.
echo "Downloading Sunbird${channel:+ ($channel)}..."
if [ -n "${SUNBIRD_SELECTED_BUILD:-}" ]; then
   echo reinstall >"$home/stamp"
fi
if SUNBIRD_CHANNEL=$channel "$app/Contents/MacOS/sunbird" --update; then
   echo "Sunbird is installed at $app. Quit Discord, then open Sunbird from there or Spotlight."
elif [ -f "$home/libphoenix.dylib" ]; then
   echo "Download failed. Sunbird kept the existing loader and will retry when you open it." >&2
else
   echo "Installed, but downloading Sunbird failed. It will retry each time you open it." >&2
fi
echo "It runs a copy of Discord Phoenix from $discord: if you move that app, run this again."
}
main "$@"
