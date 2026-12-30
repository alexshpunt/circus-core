#!/usr/bin/env bash
# Cargo builds a crate again when its files are newer than the last build, and a checkout makes all of them new.
# "save" records the content of the sources next to the build. "restore" makes each file old again whose content
# is the same as in that record. A changed file keeps its new time, so it builds again.
set -euo pipefail
# Not in target: the cache of Rust keeps no files of ours there.
record=.source-times/hashes

hashes() {
  git ls-tree -r -t HEAD | awk -F'\t' '{split($1, a, " "); print a[3] "\t" $2}'
  git -C vendor/ghostty ls-tree -r -t HEAD | awk -F'\t' '{split($1, a, " "); print a[3] "\tvendor/ghostty/" $2}'
}

case "$1" in
  save) mkdir -p .source-times; hashes | LC_ALL=C sort > "$record" ;;
  restore)
    [ -f "$record" ] || { echo "no record of an earlier build"; exit 0; }
    hashes | LC_ALL=C sort | LC_ALL=C comm -12 "$record" - | cut -f2- > "$record.same"
    wc -l < "$record.same"
    tr '\n' '\0' < "$record.same" | xargs -0 touch -h -c -d 2020-01-01T00:00:00Z
    rm "$record.same"
    ;;
esac
