"""Development cleanup. External traces are evidence to report, never removal targets."""
import argparse
import os
import plistlib
import pwd
import re
import stat
import subprocess
from contextlib import contextmanager
from pathlib import Path

LSREGISTER = "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister"
UUID = r"[0-9A-Fa-f]{8}(?:-[0-9A-Fa-f]{4}){3}-[0-9A-Fa-f]{12}"
DIRECTORY = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW


def run(*args):
    return subprocess.run(args, capture_output=True, text=True, timeout=30, check=True).stdout


def exists(path):
    try:
        path.lstat()
        return True
    except FileNotFoundError:
        return False


@contextmanager
def directory(path):
    fd = os.open("/", DIRECTORY)
    try:
        for name in path.relative_to("/").parts:
            if name == "..":
                raise OSError("Invalid directory")
            child = os.open(name, DIRECTORY, dir_fd=fd)
            os.close(fd)
            fd = child
        yield fd
    finally:
        os.close(fd)


def version(info):
    return info.st_dev, info.st_ino, info.st_mode, info.st_size, info.st_mtime_ns


def snapshot(path, device):
    def visit(parent, name):
        info = os.stat(name, dir_fd=parent, follow_symlinks=False)
        if info.st_dev != device or info.st_uid != os.getuid():
            raise OSError(f"Different owner or disk at {name!r}")
        if stat.S_ISREG(info.st_mode) or stat.S_ISLNK(info.st_mode):
            return version(info), None
        fd = os.open(name, DIRECTORY, dir_fd=parent)
        try:
            if version(os.fstat(fd)) != version(info):
                raise OSError(f"Changed while scanning {name!r}")
            return version(info), {n: visit(fd, n) for n in os.listdir(fd)}
        finally:
            os.close(fd)

    with directory(path.parent) as fd:
        return visit(fd, path.name)


def remove(path, tree):
    def visit(parent, name, entry):
        expected, children = entry
        if version(os.stat(name, dir_fd=parent, follow_symlinks=False)) != expected:
            raise OSError(f"Changed since preview at {name!r}")
        if children is None:
            os.unlink(name, dir_fd=parent)
            return
        fd = os.open(name, DIRECTORY, dir_fd=parent)
        try:
            if version(os.fstat(fd)) != expected or set(os.listdir(fd)) != children.keys():
                raise OSError(f"Folder changed at {name!r}")
            for n, child in children.items():
                visit(fd, n, child)
            actual = os.stat(name, dir_fd=parent, follow_symlinks=False)
            if not os.path.samestat(os.fstat(fd), actual):
                raise OSError(f"Folder replaced at {name!r}")
            os.rmdir(name, dir_fd=parent)
        finally:
            os.close(fd)

    with directory(path.parent) as fd:
        visit(fd, path.name, tree)


class Cleanup:
    def __init__(self, root, home, system, tool):
        self.root, self.home, self.system, self.tool = root, home, system, tool
        self.dist = root / "dist/build.noindex/Owl.app"
        self.debug = root / "target/debug-app.noindex/Owl.app"

    def outputs(self, include_dist):
        # Never recurse into the whole project, target/tmp, reference or external trees.
        for rel, checks in [
            (".toolchain", ("cargo/bin/rustup", "rustup/settings.toml")),
            ("target/debug", (".cargo-lock", "owl")),
            ("target/release", (".cargo-lock", "owl")),
        ]:
            path = self.root / rel
            if exists(path):
                for marker in checks:
                    f = path / marker
                    if f.resolve(strict=True) != f or not f.is_file():
                        raise OSError(f"Unverified build marker {f}")
                yield path
        for app in [self.debug] + ([self.dist] if include_dist else []):
            if not exists(app):
                continue
            info = app / "Contents/Info.plist"
            binary = app / "Contents/MacOS/owl"
            if info.resolve(strict=True) != info or binary.resolve(strict=True) != binary or not binary.is_file():
                raise OSError(f"Unverified bundle {app}")
            data = plistlib.loads(info.read_bytes())
            if (not isinstance(data, dict) or data.get("CFBundleIdentifier") != "local.owl.app"
                    or data.get("CFBundleExecutable") != "owl"):
                raise OSError(f"Not an Owl build at {app}")
            yield app

    def traces(self):
        lib = self.home / "Library"
        cache = Path(self.tool("/usr/bin/getconf", "DARWIN_USER_CACHE_DIR").strip())
        if not cache.is_absolute() or cache.name != "C":
            raise OSError("Could not identify the user cache directory")
        dirs = [self.home, self.system / "Applications", self.system / "Users/Shared",
                cache.resolve(), cache.resolve().parent / "T"] + [lib / d for d in (
                    "Application Support", "Caches", "HTTPStorages", "WebKit", "Logs", "Preferences",
                    "Preferences/ByHost", "Saved Application State", "LaunchAgents", "Containers",
                    "Application Scripts", "Cookies", "Logs/DiagnosticReports", "Logs/DiagnosticReports/Retired",
                    "Application Support/CrashReporter")]
        for relative in ("Library/LaunchDaemons/local.owl.fixture.daemon.plist",
                         "Library/PrivilegedHelperTools/local.owl.fixture.daemon",
                         "Library/Application Support/local.owl.fixture.app",
                         "Library/Preferences/local.owl.fixture.app.plist"):
            path = self.system / relative
            if exists(path):
                yield path
        for folder in dirs:
            if not exists(folder):
                continue
            with directory(folder) as fd:
                names = os.listdir(fd)
            for name in names:
                if re.fullmatch(
                    rf"local\.owl\.(?:fixture\.(?:z|app(?:\.box)?|agent)|app)"
                    rf"(?:\.{UUID}\.plist|\.plist|\.savedState|\.binarycookies)?"
                    rf"|OwlFixture(?:\.app)?|\.owlfixture|owl_{UUID}\.plist|owl\.(?:plist|savedState)"
                    r"|(?:Owl|owl)-[^/]+\.(?:ips|diag|crash)", name):
                    yield folder / name

    def registrations(self, include_dist):
        # Never use text from a dump as an argument to a removal command.
        dump = self.tool(LSREGISTER, "-dump", "Bundle")
        records = re.findall(r"^path:[ \t]*(/[^\n]+) \(0x[0-9a-fA-F]+\)$", dump, re.M)
        if not records or len(records) != sum(s.startswith("path:") for s in dump.splitlines()):
            raise OSError("Unreadable Launch Services list")
        scope = [str(self.root / "target")] + ([str(self.dist)] if include_dist else [])
        return [p for p in records if any(p == base or p.startswith(base + "/") for base in scope)
                or "OwlFixture.app" in Path(p).parts or p.endswith("/OwlFixtureBox.app")]

    def check_services(self):
        if exists(self.system / "Library/Application Support/Owl Vault"):
            raise OSError("Kept the vault and distribution. Review undo copies in Owl first.")
        login = self.tool("/usr/bin/sfltool", "dumpbtm")
        if (not re.search(rf"Records for UID\s+{os.getuid()}\b", login)
                or "local.owl.app" in login or str(self.dist) in login):
            raise OSError("Owl's login item is present or unverified. Kept the distribution if present.")

    def clean(self, include_dist, apply):
        try:
            if (self.root in (Path("/"), self.home) or self.root in self.home.parents
                    or not (self.root / ".owl-root").is_file() or not (self.root / "src/safety.rs").is_file()):
                raise OSError("Could not verify the Owl project")
            processes = self.tool("/bin/ps", "-axo", "pid=,comm=")
            if not processes.strip() or str(self.root) + "/" in processes:
                raise OSError("Project processes are running or unverified")
            if include_dist:
                if not exists(self.dist / "Contents/MacOS/owl"):
                    raise OSError("Missing distribution binary. Cannot verify the full cleanup.")
                self.check_services()
            if "\n" in str(self.root) or "\r" in str(self.root):
                raise OSError("Cannot verify Launch Services paths containing line breaks")
            device = self.root.stat().st_dev
            plan = {path: snapshot(path, device) for path in self.outputs(include_dist)}
            if (set(plan) != set(self.outputs(include_dist))
                    or any(t[1] is None or version(p.lstat()) != t[0] for p, t in plan.items())):
                raise OSError("Build output changed during scan")
            registrations = self.registrations(include_dist)
            for path in plan:
                print("Build output", repr(str(path)))
            bundles = {str(p): p for p in plan if p in (self.dist, self.debug)}
            for path in registrations:
                print("Registered", repr(path))
                if path not in bundles:
                    raise OSError("Kept an unverified Launch Services entry")
            for path in self.traces():
                print("Keeping possible external trace", repr(str(path)))
            print("Keeping sources, project data, target/tmp, reference, disk images, permissions and all external files.")
            if not apply:
                print("Preview only. Add --yes to remove the listed build outputs.")
                return True

            while registrations:
                app = bundles[registrations[0]]
                if snapshot(app, device) != plan[app]:
                    raise OSError(f"Changed bundle at {app}")
                self.tool(LSREGISTER, "-u", str(app))
                current = self.registrations(include_dist)
                if len(current) >= len(registrations) or not set(current).issubset(registrations):
                    raise OSError("Launch Services entries remain or changed")
                registrations = current
            for path, tree in plan.items():
                if snapshot(path, device) != tree:
                    raise OSError(f"Changed output at {path}")
                remove(path, tree)
                print("Removed", repr(str(path)))

            # A name seen before deletion is just as significant as a new one.
            remaining = list(self.registrations(include_dist))
            remaining.extend(self.traces())
            remaining.extend(p for p in plan if exists(p))
            for path in remaining:
                print("Still present", repr(str(path)))
            if include_dist:
                self.check_services()
            for path in self.outputs(include_dist):
                if path not in plan:
                    print("New output", repr(str(path)))
                    remaining.append(path)
            return not remaining
        except (OSError, ValueError, plistlib.InvalidFileException, subprocess.SubprocessError) as e:
            print("Cleanup incomplete.", e)
            return False


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--all", action="store_true", help="include the verified dist/build.noindex/Owl.app")
    parser.add_argument("--yes", action="store_true", help="remove verified outputs")
    args = parser.parse_args()
    project = Path(__file__).resolve().parents[1]
    user = Path(pwd.getpwuid(os.getuid()).pw_dir).resolve(strict=True)
    raise SystemExit(0 if Cleanup(project, user, Path("/"), run).clean(args.all, args.yes) else 1)
