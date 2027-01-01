#!/bin/sh
# Builds a release binary into ~/.local/bin (replacing any older one), then
# restarts the core the planned way so running terminals pick up the new build
# (never handing this shell's environment to a core it has to start).
set -eu
cd "$(dirname "$0")/.."
nice -n 10 cargo build --locked --release
bin="${HC_INSTALL_DIR:-$HOME/.local/bin}"
mkdir -p "$bin"
name=circus-core
if [ "$(uname -s)" = Darwin ]; then
  app="target/release/Herdr Core.app"
  rm -rf "$app"
  sh scripts/mac-bundle target/release/herdr-core "$app"
  bash scripts/mac-sign "$app"
  "$app/Contents/MacOS/herdr-core" --hc-install-bundle "$app/Contents/MacOS/herdr-core" "$bin/herdr-core"
  name=herdr-core
else
  # An installed core from before this name keeps its file. It moves itself when none of its terminals runs.
  if [ ! -e "$bin/$name" ] && "$bin/herdr-core" --version 2>/dev/null | grep -q -e '-fork\.'; then name=herdr-core; fi
  install -m 755 target/release/herdr-core "$bin/$name.new"
  mv -f "$bin/$name.new" "$bin/$name"
fi
[ -e "$bin/circus" ] || [ -L "$bin/circus" ] || ln -s "$name" "$bin/circus"
sh scripts/restart-core.sh "$bin/$name"
