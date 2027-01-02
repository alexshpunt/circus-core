#!/bin/sh
# Installs Circus Core (circus) on Linux x86_64 and macOS, or updates it:
#
#   curl -fsSL https://github.com/alexshpunt/circus-core/releases/latest/download/fork-install.sh | sh
#
# It goes into ~/.local/bin/circus-core, with `circus` beside it only if no `circus`
# exists. A core that is already there is updated with `update --from`, so
# running terminals keep running. A core from before this name keeps the file
# herdr-core until it runs no terminal. An original Herdr Core stays as it is. HC_INSTALL_DIR sets another folder.
# HC_FORK_RELEASE_BASE names another release or a mirror (tests).
set -eu

base=${HC_FORK_RELEASE_BASE:-https://github.com/alexshpunt/circus-core/releases/latest/download}
bin=${HC_INSTALL_DIR:-$HOME/.local/bin}

say() { printf '%s\n' "$*"; }
fail() { say "circus: $*" >&2; exit 1; }
for tool in curl tar; do
  command -v "$tool" >/dev/null 2>&1 || fail "needs $tool"
done
# An older macOS has only shasum.
if command -v sha256sum >/dev/null 2>&1; then checksum() { sha256sum "$1"; }
elif command -v shasum >/dev/null 2>&1; then checksum() { shasum -a 256 "$1"; }
else fail "needs sha256sum or shasum"
fi

case "$(uname -s)-$(uname -m)" in
  Linux-x86_64 | Linux-amd64) target=linux-x86_64 needs="glibc 2.35 or later" ;;
  Darwin-arm64) target=macos-aarch64 needs="macOS 13 or later" ;;
  Darwin-x86_64)
    target=macos-x86_64 needs="macOS 13 or later"
    # A terminal that runs in Rosetta names an Apple processor so.
    if [ "$(sysctl -n sysctl.proc_translated 2>/dev/null)" = 1 ]; then target=macos-aarch64; fi
    ;;
  *) fail "no build for $(uname -s) $(uname -m): build it from source" ;;
esac

tmp=$(mktemp -d)
trap 'rm -rf "$tmp" "$bin/.circus-core.staged"' EXIT

curl -fsSL "$base/manifest.json" -o "$tmp/manifest.json" || fail "cannot reach $base/manifest.json"
# Read without jq: the manifest is flat enough for sed once spaces are gone.
flat=$(tr -d '\n ' < "$tmp/manifest.json")
entry=$(printf '%s' "$flat" | sed -n "s/.*\"$target\":{\([^}]*\)}.*/\1/p")
url=$(printf '%s' "$entry" | sed -n 's/.*"url":"\([^"]*\)".*/\1/p')
want=$(printf '%s' "$entry" | sed -n 's/.*"sha256":"\([^"]*\)".*/\1/p')
version=$(printf '%s' "$flat" | sed -n 's/^{"version":"\([^"]*\)".*/\1/p')
[ -n "$url" ] && [ -n "$want" ] && [ -n "$version" ] || fail "no build for $target in $base/manifest.json"

curl -fsSL "$url" -o "$tmp/circus.tar.gz" || fail "download failed: $url"
[ "$(checksum "$tmp/circus.tar.gz" | cut -d' ' -f1)" = "$want" ] || fail "the download is damaged (checksum mismatch), try again"
tar -xzf "$tmp/circus.tar.gz" -C "$tmp"

# Staged beside its final place: the folder for temporary files can forbid programs.
mkdir -p "$bin"
# A core from before the command circus takes only a program that answers as it did: this file name makes it so.
staged=$bin/.circus-core.staged
program=$tmp/circus-core
[ -e "$program" ] || program=$tmp/herdr-core
cp "$program" "$staged" && chmod 755 "$staged" || fail "cannot write to $bin"
"$staged" --version >/dev/null 2>&1 || fail "the downloaded circus does not run here (it needs $needs)"

# Herdr Core and the former Circus Core have the same file. Only Circus Core answers the question or has a version of the fork.
is_ours() {
  [ -x "$1" ] && { "$1" __is-circus-core >/dev/null 2>&1 || "$1" --version 2>/dev/null | grep -q -e '-fork\.'; }
}
name=circus-core
if [ ! -e "$bin/$name" ] && is_ours "$bin/herdr-core"; then name=herdr-core; fi
if [ -x "$bin/$name" ]; then
  "$bin/$name" update --from "$staged" >/dev/null || fail "updating $bin/$name failed (see above)"
  say "circus updated to $version."
else
  mv -f "$staged" "$bin/$name"
  say "circus $version installed into $bin/$name."
fi
if ! command -v circus >/dev/null 2>&1 && [ ! -e "$bin/circus" ]; then
  # The update can have moved the core to its new file.
  [ -e "$bin/$name" ] || name=circus-core
  ln -s "$name" "$bin/circus"
fi

case ":$PATH:" in
  *":$bin:"*) ;;
  *) say "Add $bin to your PATH to use circus." ;;
esac
say "The manual, for you and your agents: circus --skill"
