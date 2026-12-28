"""Only fake homes, projects and commands. No invocation of the cleanup script."""
import os
import plistlib
import tempfile
import unittest
from pathlib import Path

import clean_dev as dev


class Cleanup(unittest.TestCase):
    def setUp(self):
        t = tempfile.TemporaryDirectory(dir=Path(__file__).resolve().parents[1] / "target/tmp")
        self.addCleanup(t.cleanup)
        self.mac = Path(t.name)
        self.home = self.mac / "Users/tester"
        self.root = self.home / "owl"
        self.records = ["/Applications/Other.app"]
        self.calls = []
        self.login = f"Records for UID {os.getuid()}"
        self.file(self.root / ".owl-root")
        self.file(self.root / "src/safety.rs")
        self.file(self.root / "target/debug/.cargo-lock")
        self.binary = self.file(self.root / "target/debug/owl")
        self.dist = self.root / "dist/build.noindex/Owl.app"
        self.plan = dev.Cleanup(self.root, self.home, self.mac, self.tool)

    def file(self, path):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("keep")
        return path

    def tool(self, command, *args):
        self.calls.append((command, *args))
        if command.endswith("/ps"):
            return "100 /Applications/Other.app"
        if command.endswith("/getconf"):
            return str(self.mac / "var/user/C")
        if command.endswith("/sfltool"):
            return self.login
        self.assertEqual(command, dev.LSREGISTER)
        if args[0] == "-u":
            self.records.remove(args[1])
            return ""
        return "".join("path: " + p + " (0xabcd)\n" for p in self.records)

    def add_app(self):
        self.file(self.dist / "Contents/MacOS/owl")
        self.file(self.dist / "Contents/Info.plist").write_bytes(
            plistlib.dumps({"CFBundleIdentifier": "local.owl.app", "CFBundleExecutable": "owl"}))

    def test_keeps_strangers_and_unnamed_test_runs(self):
        files = [self.file(x) for x in [
            self.home / "OwlFixture-not-ours\nsecond path",
            self.home / "Library/Preferences/ByHost/local.owl.app.Other.plist",
            self.mac / "Applications/OwlFixtureWork.app/notes",
            self.mac / "Users/Shared/local.owl.fixtureOther",
            self.root / "target/tmp/prior-run/notes",
        ]]
        (self.binary.parent / "link").symlink_to(self.home)
        self.assertTrue(self.plan.clean(False, True))
        self.assertFalse(self.binary.exists())
        self.assertTrue(all(p.read_text() == "keep" for p in files))

    def test_exact_fixture_name_is_report_only(self):
        trace = self.file(self.home / "Library/Containers/local.owl.fixture.z/note")
        self.assertFalse(self.plan.clean(False, True))
        self.assertEqual(trace.read_text(), "keep")

    def test_refuses_link_and_replaced_tree(self):
        target = self.root / "target"
        old = self.home / "unrelated"
        target.rename(old)
        target.symlink_to(old)
        self.assertFalse(self.plan.clean(False, True))
        self.assertEqual(self.binary.read_text(), "keep")
        target.unlink()
        old.rename(target)
        snap = dev.snapshot(self.binary.parent, self.root.stat().st_dev)
        self.binary.parent.rename(old)
        self.file(self.binary)
        with self.assertRaises(OSError):
            dev.remove(self.binary.parent, snap)
        self.assertEqual(self.binary.read_text(), "keep")
        self.assertEqual((old / "owl").read_text(), "keep")

    def test_unreadable_trace_unverified_record_and_failed_unregister(self):
        directory = self.home / "Library/Logs/DiagnosticReports/Retired"
        directory.mkdir(parents=True)
        directory.chmod(0)
        try:
            self.assertFalse(self.plan.clean(False, True))
        finally:
            directory.chmod(0o700)
        self.records.append("/Applications/OwlFixture.app/Contents/Library/LoginItems/OwlFixtureBox.app")
        self.assertFalse(self.plan.clean(False, True))
        self.assertFalse(any("-u" in call for call in self.calls))
        self.records.pop()
        self.add_app()
        self.records.append(str(self.dist))
        def stuck(command, *args):
            if args[0] == "-u":
                return ""
            return self.tool(command, *args)
        self.plan.tool = stuck
        self.assertFalse(self.plan.clean(True, True))
        self.assertTrue(self.dist.exists())
        self.assertTrue(self.binary.exists())

    def test_dist_rechecked_even_if_record_reappears(self):
        self.add_app()
        image = self.file(self.root / "dist/Owl.dmg")
        self.records.extend([str(self.dist)] * 2)
        self.assertTrue(self.plan.clean(False, False))
        self.assertEqual(len(self.records), 3)
        self.assertTrue(self.plan.clean(True, True))
        self.assertEqual(self.records, ["/Applications/Other.app"])
        self.assertFalse(self.dist.exists())
        self.assertEqual(image.read_text(), "keep")

    def test_reappearing_file_or_record_fails(self):
        self.add_app()
        def tool(command, *args):
            if command == dev.LSREGISTER and not self.dist.exists():
                self.records.append(str(self.dist))
                self.file(self.binary)
            return self.tool(command, *args)
        self.plan.tool = tool
        self.assertFalse(self.plan.clean(True, True))
        self.assertEqual(self.binary.read_text(), "keep")
        self.assertIn(str(self.dist), self.records)

    def test_missing_binary_vault_login_and_failed_command(self):
        self.assertFalse(self.plan.clean(True, True))
        self.add_app()
        vault = self.file(self.mac / "Library/Application Support/Owl Vault/private")
        self.assertFalse(self.plan.clean(True, True))
        self.assertEqual(vault.read_text(), "keep")
        vault.unlink()
        vault.parent.rmdir()
        self.login += "\nIdentifier: local.owl.app"
        self.assertFalse(self.plan.clean(True, True))
        self.login = ""
        self.assertFalse(self.plan.clean(True, True))
        def broken(*args):
            raise OSError("failed to enumerate")
        self.plan.tool = broken
        self.assertFalse(self.plan.clean(True, True))
        self.assertTrue(self.dist.exists())
        self.assertTrue(self.binary.exists())


if __name__ == "__main__":
    unittest.main()
