#!/usr/bin/env python3
"""Rename the command `hc` of Herdr Core and its tag `<hc from="...">` to `circus`.

Herdr Core keeps its name for both, so each of its updates brings the old one back. fork-sync.py renames both
sides of Herdr Core before it compares them with ours. Then a renamed line is no conflict.

  fork-rename.py             rename in all files of the repository
  fork-rename.py --check     fail if a file has the old name
  fork-rename.py --merge <base> <ours> <theirs> <marker size> <path>     the merge driver of Git

A line that needs the old name has the words "fork-rename: keep".
"""
import argparse
from pathlib import Path
import re
import subprocess
import sys

KEEP = "fork-rename: keep"
# The manual and the reference of Herdr Core. The fork has its own in docs/manual.md and docs/circus-commands.md and
# does not use these, but keeps them unchanged, so that a change in Herdr Core is no conflict.
UPSTREAM_TEXTS = ["crates/herdr-core/src/SKILL.md", "crates/herdr-core/src/help.txt", "docs/commands.md"]
# Also the history, the released API and the two programs that know both names.
UNTOUCHED = {*UPSTREAM_TEXTS, "CHANGELOG.md", "schema/released.openrpc.json", "scripts/fork-rename.py",
             "scripts/test_fork_rename.py"}

# These stay, because other versions read them: labels such as hc.run, hidden arguments such as --hc-launchd and the
# name of the schema file. Methods and functions with the name hc stay as in Herdr Core.
COMMAND = re.compile(r"(?:(?<=\\[nt])|(?<![\w.#<-])(?<!</))hc(?![\w(-])(?!\.(?:openrpc|run)\b)")
TAG = re.compile(r"(?:(?<=<)|(?<=</))hc(?![\w(])")
ARTICLE = re.compile(r"\b([Aa])n (`?)(?=hc(?![\w(-]))")
PAGES = re.compile(r"\bhc-(?=(?:reference|extensions)\b)")
REFERENCE = re.compile(r"(?<![\w-])commands\.md\b")
ANCHOR = re.compile(r"(?<=#)hc(?=-[a-z])")


def rename_line(line, markdown):
    if KEEP in line:
        return line
    line = REFERENCE.sub("circus-commands.md", TAG.sub("circus", PAGES.sub("circus-", line)))
    if markdown:
        line = ANCHOR.sub("circus", line)
    return COMMAND.sub("circus", ARTICLE.sub(r"\1 \2", line))


def rename(text, path):
    if path in UNTOUCHED:
        return text
    return "".join(rename_line(line, path.endswith(".md")) for line in text.splitlines(keepends=True))


def rustfmt(text):
    """The new name is longer, so a line can need a break. Code that does not parse stays as it is."""
    command = ["rustfmt", "--edition", "2024", "--emit", "stdout", "--config-path", str(Path(__file__).parent.parent)]
    result = subprocess.run(command, input=text, text=True, capture_output=True, encoding="utf-8")
    return text if result.returncode else result.stdout


def renamed_file(file, path):
    """The new text of a file, or None if it is no text or has nothing to rename."""
    try:
        old = file.read_bytes().decode("utf-8")
    except UnicodeDecodeError:
        return None
    new = rename(old, path)
    if new == old:
        return None
    return rustfmt(new) if path.endswith(".rs") else new


def tracked_files():
    listed = subprocess.run(["git", "ls-files", "-z"], check=True, capture_output=True, text=True).stdout
    return [path for path in listed.split("\0") if path and Path(path).is_file() and not Path(path).is_symlink()]


def staged(number, path):
    content = subprocess.run(["git", "show", f":{number}:{path}"], check=True, capture_output=True).stdout
    text = rename(content.decode("utf-8", "surrogateescape"), path)
    return rustfmt(text) if path.endswith(".rs") else text


def accept_deletions():
    """Delete what Herdr Core deleted and we only renamed. Git reports it as a conflict."""
    listed = subprocess.run(["git", "ls-files", "--unmerged", "-z"], check=True, capture_output=True, text=True).stdout
    stages = {}
    for entry in filter(None, listed.split("\0")):
        about, path = entry.split("\t", 1)
        stages.setdefault(path, set()).add(about.split()[2])
    for path, numbers in stages.items():
        if numbers == {"1", "2"} and staged(1, path) == staged(2, path):
            subprocess.run(["git", "rm", "--quiet", "--force", "--", path], check=True)


def rename_all():
    for path in tracked_files():
        new = renamed_file(Path(path), path)
        if new is not None:
            Path(path).write_bytes(new.encode("utf-8"))


def check():
    old_names = [path for path in tracked_files() if renamed_file(Path(path), path) is not None]
    if old_names:
        print("The command is circus. These files call it hc:", *old_names, sep="\n  ", file=sys.stderr)
        print("Run python3 scripts/fork-rename.py", file=sys.stderr)
    return 1 if old_names else 0


def merge(base, ours, theirs, marker_size, path):
    for side in (base, ours, theirs):
        new = renamed_file(Path(side), path)
        if new is not None:
            Path(side).write_bytes(new.encode("utf-8"))
    labels = ["-L", "ours", "-L", "base", "-L", "theirs"]
    return subprocess.run(["git", "merge-file", "--marker-size", marker_size, *labels, ours, base, theirs]).returncode


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--merge", nargs=5, metavar=("BASE", "OURS", "THEIRS", "MARKER_SIZE", "PATH"))
    args = parser.parse_args()
    if args.merge:
        return merge(*args.merge)
    if args.check:
        return check()
    accept_deletions()
    rename_all()
    return 0


if __name__ == "__main__":
    sys.exit(main())
