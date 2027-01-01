#!/bin/sh
# Installs Circus Core (circus) on Linux x86_64, or updates it:
#
#   curl -fsSL https://github.com/alexshpunt/circus-core/releases/latest/download/fork-install.sh | sh
#
# It goes into ~/.local/bin/herdr-core, with `circus` beside it only if no `circus`
# exists. A core that is already there is updated with `update --from`, so
# running terminals keep running. HC_INSTALL_DIR sets another folder.
# HC_FORK_RELEASE_BASE names another release or a mirror (tests).
set -eu

base=${HC_FORK_RELEASE_BASE:-https://github.com/alexshpunt/circus-core/releases/latest/download}
bin=${HC_INSTALL_DIR:-$HOME/.local/bin}

say() { printf '%s\n' "$*"; }
fail() { say "circus: $*" >&2; exit 1; }
for tool in curl tar sha256sum; do
  command -v "$tool" >/dev/null 2>&1 || fail "needs $tool"
done

case "$(uname -s)-$(uname -m)" in
  Linux-x86_64 | Linux-amd64) target=linux-x86_64 ;;
  *) fail "no build for $(uname -s) $(uname -m): build it from source" ;;
esac

tmp=$(mktemp -d)
trap 'rm -rf "$tmp" "$bin/herdr-core.staged"' EXIT

curl -fsSL "$base/manifest.json" -o "$tmp/manifest.json" || fail "cannot reach $base/manifest.json"
# Read without jq: the manifest is flat enough for sed once spaces are gone.
flat=$(tr -d '\n ' < "$tmp/manifest.json")
entry=$(printf '%s' "$flat" | sed -n "s/.*\"$target\":{\([^}]*\)}.*/\1/p")
url=$(printf '%s' "$entry" | sed -n 's/.*"url":"\([^"]*\)".*/\1/p')
want=$(printf '%s' "$entry" | sed -n 's/.*"sha256":"\([^"]*\)".*/\1/p')
version=$(printf '%s' "$flat" | sed -n 's/^{"version":"\([^"]*\)".*/\1/p')
[ -n "$url" ] && [ -n "$want" ] && [ -n "$version" ] || fail "no build for $target in $base/manifest.json"

curl -fsSL "$url" -o "$tmp/circus.tar.gz" || fail "download failed: $url"
[ "$(sha256sum "$tmp/circus.tar.gz" | cut -d' ' -f1)" = "$want" ] || fail "the download is damaged (checksum mismatch), try again"
tar -xzf "$tmp/circus.tar.gz" -C "$tmp"

# Staged beside its final place: the folder for temporary files can forbid programs.
mkdir -p "$bin"
staged=$bin/herdr-core.staged
cp "$tmp/herdr-core" "$staged" && chmod 755 "$staged" || fail "cannot write to $bin"
"$staged" --version >/dev/null 2>&1 || fail "the downloaded circus does not run here (it needs glibc 2.35 or later)"

if [ -x "$bin/herdr-core" ]; then
  "$bin/herdr-core" update --from "$staged" >/dev/null || fail "updating $bin/herdr-core failed (see above)"
  say "circus updated to $version."
else
  mv -f "$staged" "$bin/herdr-core"
  say "circus $version installed into $bin/herdr-core."
fi
if ! command -v circus >/dev/null 2>&1 && [ ! -e "$bin/circus" ]; then
  ln -s herdr-core "$bin/circus"
fi

case ":$PATH:" in
  *":$bin:"*) ;;
  *) say "Add $bin to your PATH to use circus." ;;
esac
say "The manual, for you and your agents: circus --skill"
