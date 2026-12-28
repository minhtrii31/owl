"""Pure fixture logic only. Never import or run the integration script."""
import ast
import errno
import hashlib
import os
import stat
from pathlib import Path
import tempfile
import time
import unittest
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[1]
TREE = ast.parse((ROOT / "scripts/fixture.py").read_text())


class FixtureLogic(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(dir=ROOT / "target/tmp")
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name)
        self.api = dict(os=os, errno=errno, CLOSED=set(), stat=stat, hashlib=hashlib, APP=str(self.home / "OwlFixture.app"), ID="local.owl.fixture.app",
                        AGENT="local.owl.fixture.agent", DAEMON="local.owl.fixture.daemon",
                        ROOT_TRACES=["daemon", "/Library/PrivilegedHelperTools/local.owl.fixture.daemon"],
                        LSREGISTER="fake-lsregister", out=Mock())
        # Top-level statements, integration commands and real service implementations are excluded.
        names = {"job", "registrations", "unregister", "owned_id", "Owned", "scan_place",
                 "ours", "finish", "root_files", "root_stamps", "unroot", "forget_old_records", "no_such_domain", "sweep", "stale_records", "parent_fd", "outside_run", "state", "checked_output"}
        nodes = [n for n in TREE.body if isinstance(n, (ast.FunctionDef, ast.ClassDef)) and n.name in names]
        exec(compile(ast.Module(body=nodes, type_ignores=[]), "<fixture logic>", "exec"), self.api)

    def test_daemon_uses_installed_helper(self):
        a = self.api
        job = a["job"](a["DAEMON"])
        self.assertEqual(job["ProgramArguments"][0], a["ROOT_TRACES"][1])
        self.assertEqual(job["AssociatedBundleIdentifiers"], [a["ID"]])
        self.assertTrue(a["job"](a["AGENT"])["ProgramArguments"][0].startswith(a["APP"] + "/"))

    def test_partial_create_keeps_collisions_and_new_contents(self):
        a = self.api
        own = a["Owned"]()
        old = self.home / "old"
        old.write_text("not mine")
        path = self.home / "mine"
        own.write(str(path), b"mine")
        with self.assertRaises(FileExistsError):
            own.write(str(old), b"collision")
        changed = self.home / "changed"
        own.write(str(changed), b"original")
        changed.write_text("modified")
        link = self.home / "link"
        link.symlink_to(old)
        with self.assertRaises(FileExistsError):
            own.write(str(link), b"collision")
        self.assertTrue(own.clean())
        self.assertEqual(old.read_text(), "not mine")
        self.assertEqual(changed.read_text(), "modified")
        self.assertFalse(path.exists())
        self.assertTrue(link.is_symlink())

    def test_temporary_tree_ignores_added_data(self):
        a = self.api
        own = a["Owned"]()
        path = self.home / "installed"
        src = self.home / "source"
        for root in (src, path):
            root.mkdir()
            (root / "file").write_text("copied")
        stranger = path / "local.owl.fixture.extra"
        stranger.write_text("unrelated")
        own.remember_copy(str(path), str(src))
        plan = {"plans": [{"items": [{"selected": True, "blocked": None, "path": str(stranger)}]}]}
        self.assertTrue(a["outside_run"](plan, [str(path)]))
        self.assertTrue(own.clean())
        self.assertFalse((path / "file").exists())
        self.assertEqual(stranger.read_text(), "unrelated")

    def test_history_is_bound_to_report_and_bundle(self):
        a = self.api
        history = [{"id": n, "app": {"app": {"path": p}}} for n, p in [(41, a["APP"]), (42, "foreign")]]
        self.assertEqual(a["owned_id"]({"report": {"ids": [41]}}, history), 41)
        for ids in ([], [42], [41, 42], [43]):
            with self.assertRaises(ValueError):
                a["owned_id"]({"report": {"ids": ids}}, history)

    def test_removed_child_and_trash_records_even_when_missing(self):
        a = self.api
        roots = [a["APP"], str(self.home / ".Trash/OwlFixture 2.app")]
        paths = roots + [p + "/Contents/Library/LoginItems/OwlFixtureBox.app" for p in roots]
        listing = "".join(f"path:   {p} (0x231AF)\n" for p in paths + [roots[0] + "2/Other.app"])
        a["out"].side_effect = [(0, listing, "")] + [(0, "", "")] * 4 + [(0, "path: /Other.app", "")]
        self.assertEqual(a["unregister"](roots), [])
        removed = [c.args[2] for c in a["out"].call_args_list if c.args[1] == "-u"]
        self.assertCountEqual(removed, paths)
        a["out"].side_effect = [(1, "", "read failed")]
        self.assertTrue(a["unregister"](roots))

    def test_root_cleanup_deletes_only_the_same_files(self):
        a = self.api
        folder = self.home / "folder"
        folder.mkdir()
        a["ROOT_TRACES"][:] = [str(self.home / "daemon"), str(self.home / "tool"), str(folder), str(self.home / "pref")]
        paths = [Path(p) for p in a["root_files"]()]
        for p in paths:
            if p != folder:
                p.write_text("fixture")
        stamps = {p: list(s) for p, s in a["root_stamps"]().items()}
        self.assertEqual(len(stamps), 5)
        # Someone replaced one file and put another one into the folder.
        paths[0].unlink()
        paths[0].write_text("not mine")
        (folder / "other").write_text("not mine")
        self.assertEqual(len(a["unroot"](stamps)), 2)
        self.assertEqual(sorted(p.name for p in self.home.rglob("*")), ["daemon", "folder", "other"])
        self.assertTrue(a["unroot"]({"/etc/hosts": stamps[str(folder)]}))
        a["out"].assert_called_once()

    def test_old_records_go_only_when_the_files_are_gone(self):
        a = self.api
        there = self.home / "OwlFixture.app"
        there.mkdir()
        gone = [str(self.home / "local.owl.fixture 2.app"), str(self.home / "OwlFixture 3.app/Contents/Box.app")]
        listing = "".join(f"path:    {p} (0x4a)\n" for p in [str(there), "/Applications/Gone.app", *gone])
        a["out"].return_value = (0, listing, "")
        self.assertEqual(a["stale_records"](), sorted(gone))
        a["forget_old_records"]()
        self.assertCountEqual([c.args[2] for c in a["out"].call_args_list if c.args[1] == "-u"], gone)

    def test_leftovers_go_to_the_trash_by_exact_name(self):
        a = self.api
        lib = self.home / "Library"
        for d in (lib, self.home / ".Trash"):
            d.mkdir()
        box, link, near = lib / "local.owl.fixture.app.box", lib / "local.owl.fixture.app", lib / "local.owl.fixture.app.other"
        box.mkdir()
        (box / "note.txt").write_text("kept")
        near.write_text("not mine")
        target = self.home / "precious"
        target.write_text("precious")
        link.symlink_to(target)
        a["out"].return_value = (1, "", "not found")
        a.update(HOME=str(self.home), time=time, stop_fixture=Mock(), FDA_TRACES=[str(box)],
                 traces=lambda: [str(link), str(lib / "missing")])
        self.assertEqual(len(a["sweep"]()), 2)
        self.assertEqual([p.name for p in lib.iterdir()], [near.name])
        self.assertEqual(target.read_text(), "precious")
        self.assertEqual([p.read_text() for p in self.home.glob(".Trash/*/*/note.txt")], ["kept"])
        self.assertEqual(a["sweep"](), [])
        a["stop_fixture"].assert_called_with()

    def test_understands_that_preferences_are_gone(self):
        gone = self.api["no_such_domain"]
        self.assertTrue(gone("Error: Domain 'local.owl.fixture.app' not found.\n"))
        self.assertTrue(gone("The domain/default pair of (local.owl.fixture.app) does not exist"))
        for other in ("", "Could not connect", "Domain 'another.app' not found", "command not found"):
            self.assertFalse(gone(other))

    def test_state_cannot_silently_ignore_failed_probes(self):
        path = self.home / "data"
        path.write_text("payload")
        for skip in (0, 1):
            self.api["out"].side_effect = [(0, "", "")] * skip + [(1, "", "denied"), (0, "", "")]
            with self.assertRaises(OSError):
                self.api["state"]([str(path)])
        self.assertEqual(path.read_text(), "payload")

    def test_only_foreign_places_may_be_closed_without_full_disk_access(self):
        a = self.api
        place = str(self.home)
        for code, optional, fda, skipped in [
                (errno.EPERM, True, False, True),
                # A place of the fixture, a terminal that has the permission, and any other failure still count.
                (errno.EPERM, False, False, False),
                (errno.EPERM, True, True, False),
                (errno.EACCES, True, False, False),
                (errno.EIO, True, False, False)]:
            a["CLOSED"].clear()
            with patch("os.listdir", side_effect=OSError(code, "closed")):
                left = a["scan_place"](place, optional=optional, fda=fda)
            self.assertEqual((not left, place in a["CLOSED"]), (skipped, skipped))

    def test_final_check_fails_on_reappearance_or_unreadable(self):
        a = self.api
        old = self.home / "local.owl.fixture.z"
        old.write_text("existing")
        self.assertIn(str(old), a["scan_place"](str(self.home)))
        self.assertTrue(a["scan_place"](str(old)))
        a["check"] = Mock(return_value=[str(old)])
        self.assertTrue(a["finish"](a["Owned"](), []))
        self.assertEqual(old.read_text(), "existing")


if __name__ == "__main__":
    unittest.main()
