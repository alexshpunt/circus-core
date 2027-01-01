import importlib.util
from pathlib import Path
import unittest

SCRIPT = Path(__file__).with_name("fork-rename.py")
spec = importlib.util.spec_from_file_location("fork_rename", SCRIPT)
fork_rename = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fork_rename)


class ForkRename(unittest.TestCase):
    def test_renames_the_command(self):
        for old, new in {
            "Run `hc ls`, then hc.": "Run `circus ls`, then circus.",
            "an hc and an `hc`": "a circus and a `circus`",
            r'"\nhc read"': r'"\ncircus read"',
            r"inst\hc.exe and $d/hc": r"inst\circus.exe and $d/circus",
            "[machine](commands.md#hc-machine), [all](hc-reference.md)":
                "[machine](circus-commands.md#circus-machine), [all](circus-reference.md)",
        }.items():
            with self.subTest(old):
                self.assertEqual(fork_rename.rename(old, "page.md"), new)
                self.assertEqual(fork_rename.rename(new, "page.md"), new)

    def test_keeps_the_texts_of_herdr_core(self):
        for path in fork_rename.UPSTREAM_TEXTS:
            with self.subTest(path):
                self.assertEqual(fork_rename.rename("Run `hc ls`.", path), "Run `hc ls`.")

    def test_renames_the_tag_of_messages(self):
        for old, new in {
            '<hc from="t7">done</hc>': '<circus from="t7">done</circus>',
            "<hc>done</hc>": "<circus>done</circus>",
            'strip_prefix("<hc")': 'strip_prefix("<circus")',
        }.items():
            with self.subTest(old):
                self.assertEqual(fork_rename.rename(old, "a.rs"), new)
                self.assertEqual(fork_rename.rename(new, "a.rs"), new)

    def test_keeps_what_other_versions_read(self):
        for line in ["schema/hc.openrpc.json", '"hc.run"', "--hc-launchd",
                     "s.hc(&args)", "fn hc(s: &Session)", "HC_SESSION", '"hc "  // fork-rename: keep']:
            with self.subTest(line):
                self.assertEqual(fork_rename.rename(line, "a.rs"), line)


if __name__ == "__main__":
    unittest.main()
