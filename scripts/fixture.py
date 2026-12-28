#!/usr/bin/env python3
"""A small test app that leaves traces in the real places on this Mac, so removing it with Owl can be tested.

  fixture.py test            create it, uninstall it with Owl, check, undo, check, erase, check, clean up
  fixture.py test --root     the same with files that need an administrator (asks for the password)
  fixture.py test --fda      the same with files that need Full Disk Access (a sandbox container, cookies)
  fixture.py check           only report leftovers, including incomplete earlier runs

Run only on an isolated test Mac. An interrupted test may require manual cleanup.
"""
import errno, hashlib, json, os, plistlib, shlex, shutil, signal, stat, subprocess, sys, tempfile, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
HOME = os.path.expanduser("~")
LIB = HOME + "/Library"
ID = "local.owl.fixture.app"
AGENT = "local.owl.fixture.agent"
DAEMON = "local.owl.fixture.daemon"
APP = "/Applications/OwlFixture.app"

LSREGISTER = "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister"


def out(*a, **k):
    r = subprocess.run(a, capture_output=True, text=True, **k)
    return r.returncode, r.stdout, r.stderr


def owl():
    for p in [ROOT + "/dist/build.noindex/Owl.app/Contents/MacOS/owl", ROOT + "/target/debug-app.noindex/Owl.app/Contents/MacOS/owl"]:
        if os.path.exists(p):
            return os.environ.get("OWL_BIN", p)
    sys.exit("Build Owl first: scripts/package.sh")


def var_folder():
    code, path, error = out("/usr/bin/getconf", "DARWIN_USER_CACHE_DIR")
    if code or not path.startswith("/"):
        raise OSError("Cannot locate the user cache: " + error)
    return os.path.dirname(os.path.realpath(path.strip()))


# Files and folders the fixture leaves for the user. The last ones only carry its name, not its identifier.
def traces():
    v = var_folder()
    return [
        f"{LIB}/Application Support/{ID}",
        f"{LIB}/Caches/{ID}",
        f"{LIB}/HTTPStorages/{ID}",
        f"{LIB}/HTTPStorages/{ID}.binarycookies",
        f"{LIB}/WebKit/{ID}",
        f"{LIB}/Logs/{ID}",
        f"{LIB}/Preferences/{ID}.plist",
        f"{LIB}/Preferences/ByHost/{ID}.00000000-0000-1000-8000-0123456789AB.plist",
        f"{LIB}/Saved Application State/{ID}.savedState",
        f"{LIB}/LaunchAgents/{AGENT}.plist",
        f"/Users/Shared/{ID}",
        f"{v}/C/{ID}",
        f"{v}/T/{ID}",
        f"{LIB}/Application Support/OwlFixture",
        f"{LIB}/Logs/OwlFixture",
        f"{HOME}/.owlfixture",
    ]


# Made as root by `test --root`.
ROOT_TRACES = [
    f"/Library/LaunchDaemons/{DAEMON}.plist",
    f"/Library/PrivilegedHelperTools/{DAEMON}",
    f"/Library/Application Support/{ID}",
    f"/Library/Preferences/{ID}.plist",
]

# Made by `test --fda`.
BOX = "local.owl.fixture.app.box"
FDA_TRACES = [
    f"{LIB}/Containers/{BOX}",
    f"{LIB}/Cookies/{ID}.binarycookies",
    # macOS makes this one together with the container.
    f"{LIB}/Application Scripts/{BOX}",
]
VAULT = "/Library/Application Support/Owl Vault"

SOURCE = r"""
#import <AppKit/AppKit.h>
int main(int argc, char **argv) {
  if (argc > 1) { for (;;) sleep(60); }
  @autoreleasepool {
    NSApplication *a = NSApplication.sharedApplication;
    [a setActivationPolicy:NSApplicationActivationPolicyAccessory];
    [NSUserDefaults.standardUserDefaults registerDefaults:@{@"ApplePersistenceIgnoreState": @YES}];
    [NSUserDefaults.standardUserDefaults setObject:@"yes" forKey:@"Launched"];
    [NSUserDefaults.standardUserDefaults synchronize];
    [a run];
  }
}
"""


def job(label):
    executable = ROOT_TRACES[1] if label == DAEMON else APP + "/Contents/MacOS/OwlFixture"
    return {"Label": label, "ProgramArguments": [executable, "--wait"],
            "AssociatedBundleIdentifiers": [ID], "RunAtLoad": True, "KeepAlive": True}


def parent_fd(path):
    """Open each component independently. Neither a link nor a missing parent is a cleanup target."""
    flags = os.O_DIRECTORY | os.O_RDONLY | os.O_NOFOLLOW
    fd = os.open("/", flags)
    try:
        for name in os.path.dirname(path).split("/"):
            if name:
                nxt = os.open(name, flags, dir_fd=fd)
                os.close(fd)
                fd = nxt
        return fd
    except BaseException:
        os.close(fd)
        raise


class Owned:
    """Only complete, unchanged outputs of this process may be removed. Never recursively delete."""
    def __init__(self):
        self.files = {}
        self.apps = []

    @staticmethod
    def stamp(st):
        return st.st_dev, st.st_ino, st.st_birthtime, st.st_size, st.st_mtime_ns, st.st_mode

    def remember_copy(self, path, source):
        # Enumerate the private source, never assume that everything at the destination is ours.
        self.files[path] = self.stamp(os.lstat(path))
        if stat.S_ISDIR(os.lstat(source).st_mode):
            for name in os.listdir(source):
                self.remember_copy(os.path.join(path, name), os.path.join(source, name))

    def remember_sample(self, path):
        for suffix in ["", "/data.bin", "/deep", "/deep/er", "/deep/er/ünï cødé.txt", "/link"]:
            self.files[path + suffix] = self.stamp(os.lstat(path + suffix))

    def write(self, path, data):
        fd = parent_fd(path)
        try:
            file = os.open(os.path.basename(path), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600, dir_fd=fd)
            with os.fdopen(file, "wb") as f:
                f.write(data)
                f.flush()
                self.files[path] = self.stamp(os.fstat(file))
        finally:
            os.close(fd)

    def clean(self):
        kept = []
        for path, stamp in sorted(self.files.items(), key=lambda pair: pair[0].count("/"), reverse=True):
            try:
                fd = parent_fd(path)
                try:
                    name = os.path.basename(path)
                    st = os.stat(name, dir_fd=fd, follow_symlinks=False)
                    # Removing the children just changed their parent's timestamps.
                    n = 3 if stat.S_ISDIR(st.st_mode) else len(stamp)
                    if self.stamp(st)[:n] != stamp[:n]:
                        kept.append("Changed, kept " + path)
                        continue
                    remove = os.rmdir if stat.S_ISDIR(st.st_mode) else os.unlink
                    remove(name, dir_fd=fd)
                finally:
                    os.close(fd)
            except FileNotFoundError:
                pass
            except OSError as e:
                kept.append(f"Kept {path}: {e}")
        return kept


def forget_old_records():
    """Launch Services may still list a fixture from an earlier run. Only records of files that are gone."""
    for path in stale_records():
        out(LSREGISTER, "-u", path)
    for path in stale_records():
        print("note: still registered: " + path)


def sweep():
    """Moves what a stopped run left, by its exact names, to the Trash. Deletes no file and follows no link."""
    stop_fixture()
    if not out("/usr/bin/defaults", "read", ID)[0]:
        out("/usr/bin/defaults", "delete", ID)
    left = [p for p in [APP, *traces(), *FDA_TRACES] if os.path.lexists(p)]
    if not left:
        return []
    said = []
    bin_ = f"{HOME}/.Trash/OwlFixture leftovers {time.strftime('%Y-%m-%d %H.%M.%S')}"
    try:
        os.mkdir(bin_, 0o700)
    except OSError as e:
        return [f"Could not use the Trash: {e}"]
    for n, p in enumerate(left):
        try:
            os.rename(p, f"{bin_}/{n} {os.path.basename(p)}")
            said.append("Moved to the Trash: " + p)
        except OSError as e:
            said.append(f"Kept {p}: {e}")
    return said


def create(work, owned, fda=False, root=False):
    for line in sweep():
        print("from an earlier run: " + line)
    if root and any(os.path.lexists(p) for p in ROOT_TRACES):
        for line in as_root("unroot", json.dumps(as_root("stamps"))):
            print("from an earlier run: " + line)
    forget_old_records()
    left = check(quiet=True)
    if left:
        sys.exit("Existing items or incomplete checks. Inspect these first:\n" + "\n".join(left))
    stage = work + "/OwlFixture.app/Contents"
    os.makedirs(stage + "/MacOS")
    open(work + "/main.m", "w").write(SOURCE)
    subprocess.run(["clang", "-fobjc-arc", "-framework", "AppKit", work + "/main.m", "-o", stage + "/MacOS/OwlFixture"], check=True)
    info = {"CFBundleIdentifier": ID, "CFBundleName": "OwlFixture", "CFBundleExecutable": "OwlFixture", "CFBundlePackageType": "APPL",
            "CFBundleShortVersionString": "1.0", "LSUIElement": True}
    plistlib.dump(info, open(stage + "/Info.plist", "wb"))
    if fda:
        # A sandboxed helper. macOS makes its container when it first runs.
        box = stage + "/Library/LoginItems/OwlFixtureBox.app/Contents"
        os.makedirs(box + "/MacOS")
        open(work + "/box.m", "w").write("#import <Foundation/Foundation.h>\nint main(void) { @autoreleasepool { return ![@\"x\" writeToFile:[NSHomeDirectory() stringByAppendingString:@\"/Documents/note.txt\"] atomically:YES encoding:NSUTF8StringEncoding error:nil]; } }\n")
        subprocess.run(["clang", "-fobjc-arc", "-framework", "Foundation", work + "/box.m", "-o", box + "/MacOS/OwlFixtureBox"], check=True)
        plistlib.dump({"CFBundleIdentifier": BOX, "CFBundleName": "OwlFixtureBox", "CFBundleExecutable": "OwlFixtureBox", "CFBundlePackageType": "APPL", "LSUIElement": True}, open(box + "/Info.plist", "wb"))
        plistlib.dump({"com.apple.security.app-sandbox": True}, open(work + "/box.entitlements", "wb"))
        subprocess.run(["codesign", "--force", "--sign", "-", "--entitlements", work + "/box.entitlements", os.path.dirname(box)], check=True, capture_output=True)
    subprocess.run(["codesign", "--force", "--sign", "-", work + "/OwlFixture.app"], check=True, capture_output=True)
    shutil.copytree(work + "/OwlFixture.app", APP, symlinks=True)
    owned.remember_copy(APP, work + "/OwlFixture.app")
    owned.apps.append(APP)
    # Remove the staging copy so Spotlight does not index it as another installed copy of the fixture.
    shutil.rmtree(work + "/OwlFixture.app")
    for n, p in enumerate(traces()):
        os.makedirs(os.path.dirname(p), exist_ok=True)
        if p.endswith("LaunchAgents/" + AGENT + ".plist"):
            owned.write(p, plistlib.dumps(job(AGENT)))
        elif p.endswith(".plist"):
            owned.write(p, plistlib.dumps({"Made": "by the Owl fixture", "Number": n}))
        elif p.endswith("binarycookies"):
            owned.write(p, b"cook\0\0\0\0")
        else:
            os.mkdir(p)
            os.makedirs(p + "/deep/er")
            open(p + "/data.bin", "xb").write(bytes(range(256)) * (16 + n))
            open(p + "/deep/er/ünï cødé.txt", "x").write("text\n")
            os.symlink("/etc/hosts", p + "/link")
            owned.remember_sample(p)
    if fda:
        subprocess.run([APP + "/Contents/Library/LoginItems/OwlFixtureBox.app/Contents/MacOS/OwlFixtureBox"], check=True)
        os.makedirs(LIB + "/Cookies", exist_ok=True)
        owned.write(FDA_TRACES[1], b"cook\0\0\0\0")
        for _ in range(40):
            if os.path.lexists(FDA_TRACES[2]):
                break
            time.sleep(0.25)
    # Metadata an undo has to bring back.
    s = f"{LIB}/Application Support/{ID}"
    os.chmod(s + "/data.bin", 0o640)
    subprocess.run(["xattr", "-w", "local.owl.fixture.note", "hello", s + "/data.bin"], check=True)
    subprocess.run(["chmod", "+a", "everyone allow read", s + "/deep"], check=True)
    os.utime(s + "/data.bin", (1_600_000_000, 1_600_000_000))
    os.chflags(s + "/deep/er/ünï cødé.txt", stat.UF_HIDDEN)
    owned.remember_sample(s)
    subprocess.run(["defaults", "read", ID], capture_output=True)
    subprocess.run(["launchctl", "bootstrap", f"gui/{os.getuid()}", f"{LIB}/LaunchAgents/{AGENT}.plist"], check=True)
    subprocess.run(["open", "-g", APP], check=True)
    for _ in range(40):
        if running():
            break
        time.sleep(0.25)
    # macOS writes the app's preferences a little later. Wait, so that the state to compare with is final.
    pref = f"{LIB}/Preferences/{ID}.plist"
    for _ in range(80):
        if "Launched" in plistlib.load(open(pref, "rb")):
            break
        time.sleep(0.25)
    else:
        print("note: macOS did not write the fixture's preferences")
    time.sleep(1)


def create_root(work):
    d = work + "/root"
    os.makedirs(d)
    plistlib.dump(job(DAEMON), open(d + "/daemon.plist", "wb"))
    plistlib.dump({"Made": "by the Owl fixture"}, open(d + "/pref.plist", "wb"))
    # No overwrites, including dangling symlinks. Leave partial privileged output for inspection.
    script = f"""set -eC
umask 077
cat {shlex.quote(d + "/daemon.plist")} > '{ROOT_TRACES[0]}'
chmod 644 '{ROOT_TRACES[0]}'
mkdir -p /Library/PrivilegedHelperTools
cat '{APP}/Contents/MacOS/OwlFixture' > '{ROOT_TRACES[1]}'
chmod 544 '{ROOT_TRACES[1]}'
mkdir -m 750 '{ROOT_TRACES[2]}'
echo secret > '{ROOT_TRACES[2]}/root.txt'
cat {shlex.quote(d + "/pref.plist")} > '{ROOT_TRACES[3]}'
chmod 644 '{ROOT_TRACES[3]}'
launchctl bootstrap system '{ROOT_TRACES[0]}'
"""
    subprocess.run(["sudo", "/bin/sh", "-c", script], check=True)


def root_files():
    """Exactly what create_root makes, with the one file inside its folder."""
    return [ROOT_TRACES[0], ROOT_TRACES[1], ROOT_TRACES[2], ROOT_TRACES[2] + "/root.txt", ROOT_TRACES[3]]


def root_stamps():
    """Runs as root: which files these are, so that only the same ones are ever deleted."""
    return {p: Owned.stamp(os.lstat(p)) for p in root_files() if os.path.lexists(p)}


def unroot(stamps):
    """Runs as root: deletes the fixture's own root files, one by one, if they are still the same files."""
    if not set(stamps) <= set(root_files()):
        return ["Unknown path, kept everything"]
    out("/bin/launchctl", "bootout", "system/" + DAEMON)
    owned = Owned()
    owned.files = {p: tuple(s) for p, s in stamps.items()}
    return owned.clean()


def as_root(*a):
    code, o, e = out("sudo", "/usr/bin/python3", "-B", os.path.abspath(__file__), *a)
    try:
        return json.loads(o)
    except ValueError:
        raise OSError(f"{a[0]} failed ({code}): {e.strip()[:300]}")


def helper_refuses(keep):
    """Asks the helper directly for a version that was never approved. It must not touch the file."""
    path = ROOT_TRACES[2]
    st = os.lstat(path)
    ask = {"Remove": {"batch": 1, "keep": keep, "jobs": [], "items": [
        {"n": 0, "path": path, "id": {"dev": st.st_dev, "ino": st.st_ino}, "scope": "Uninstall", "version": "0" * 64}]}}
    helper = os.path.join(os.path.dirname(os.path.dirname(owl())), "Helpers/owl-helper")
    code, o, e = out("sudo", helper, input=json.dumps(ask) + "\n")
    answers = [json.loads(l) for l in o.splitlines()]
    items = [a["Item"] for a in answers if "Item" in a]
    refused = code == 0 and len(items) == 1 and not items[0]["ok"] and "changed" in items[0]["why"]
    return refused, f"{o.strip()[:400]} {e.strip()[:200]}"


def running():
    code, output, err = out("/usr/bin/pgrep", "-f", APP + "/Contents/MacOS/OwlFixture")
    if code not in (0, 1):
        raise OSError("Could not list processes: " + err)
    return output.split()


def stop_fixture():
    """After a failed run its app and background item may still run. create() made sure none ran before."""
    out("/bin/launchctl", "bootout", f"gui/{os.getuid()}/{AGENT}")
    for pid in running():
        try:
            os.kill(int(pid), signal.SIGTERM)
        except ProcessLookupError:
            pass
    for _ in range(20):
        if not running():
            break
        time.sleep(0.25)


def loaded(label, domain):
    code, output, err = out("/bin/launchctl", "print", f"{domain}/{label}")
    if code and "could not find service" not in (output + err).lower():
        raise OSError(f"Could not check {label}: {err}")
    return not code


def ours(name):
    n = name.lower()
    return "local.owl.fixture" in n or "owlfixture" in n


# Places macOS closes to a terminal without Full Disk Access. The fixture writes there only with --fda.
CLOSED = set()


def scan_place(path, optional=False, fda=True):
    try:
        return [f"{path}/{name}" for name in os.listdir(path) if ours(name)]
    except FileNotFoundError:
        return []
    except OSError as e:
        if optional and not fda and e.errno == errno.EPERM:
            CLOSED.add(path)
            return []
        if optional and isinstance(e, PermissionError):
            st = os.lstat(path)
            if st.st_uid == 0 and not st.st_mode & 0o044:
                print(f"Not checked (root only, outside fixture locations): {path}")
                return []
        return [f"Not checked: {path}: {e}"]


def registrations(roots):
    code, listing, err = out(LSREGISTER, "-dump", "Bundle")
    if code or not any(line.strip().startswith("path:") for line in listing.splitlines()):
        raise OSError("Could not list Launch Services records: " + err)
    result = []
    for line in listing.splitlines():
        key, _, path = line.partition(":")
        path = path.strip().rsplit(" (0x", 1)[0]
        if key.strip() == "path" and path.endswith(".app") and any(
                path == root or path.startswith(root + "/Contents/") for root in roots):
            result.append(path)
    return result


def stale_records():
    """Launch Services records of anything of the fixture that is not there any more."""
    code, listing, err = out(LSREGISTER, "-dump", "Bundle")
    if code:
        raise OSError("Could not list Launch Services records: " + err)
    paths = [l.partition(":")[2].strip().rsplit(" (0x", 1)[0] for l in listing.splitlines() if l.startswith("path:")]
    return sorted({p for p in paths if any(ours(part) for part in p.split("/")) and not os.path.lexists(p)})


def unregister(roots):
    if not roots:
        return []
    try:
        for _ in range(4):
            records = registrations(roots)
            if not records:
                return []
            for path in sorted(set(records), key=len, reverse=True):
                code, _, err = out(LSREGISTER, "-u", path)
                if code:
                    return [f"Could not unregister {path}: {err}"]
        return ["Still registered: " + path for path in registrations(roots)]
    except OSError as e:
        return [str(e)]


def no_such_domain(text):
    """macOS 27 says "Domain '…' not found", earlier versions "Domain … does not exist"."""
    return "does not exist" in text or f"Domain '{ID}' not found" in text


def check(quiet=False, apps=()):
    """Independent check. A failed probe cannot establish that a location is empty."""
    left = []
    v = var_folder()
    places = [HOME, HOME + "/Applications", LIB, "/Applications", "/Users/Shared", "/Library", v + "/C", v + "/T", "/private/tmp", "/private/etc",
              "/private/var/db/receipts", "/usr/local/bin", "/usr/local", "/opt"]
    for base in [LIB, "/Library"]:
        try:
            with os.scandir(base) as entries:
                places.extend(d.path for d in entries if d.is_dir(follow_symlinks=False))
        except OSError as e:
            left.append(f"Not checked: {base}: {e}")
    places += [LIB + "/Preferences/ByHost", LIB + "/Logs/DiagnosticReports", "/Library/Logs/DiagnosticReports", LIB + "/Application Support/CrashReporter"]
    fda = has_fda()
    required = {os.path.dirname(path) for path in [APP, *traces(), *ROOT_TRACES, *(FDA_TRACES if fda else [])]}
    for d in set(places) | required | {os.path.dirname(path) for path in FDA_TRACES}:
        left += scan_place(d, optional=d not in required, fda=fda)
    left += [f"process {p}" for p in running()]
    if loaded(AGENT, f"gui/{os.getuid()}"):
        left.append("background item " + AGENT)
    if loaded(DAEMON, "system"):
        left.append("system service " + DAEMON)
    code, values, err = out("/usr/bin/defaults", "read", ID)
    if code and not no_such_domain(values + err):
        left.append("Not checked: preferences for " + ID + ": " + err)
    if not code and values.strip() not in ("", "{\n}"):
        left.append("preferences still answered by macOS for " + ID)
    # A copy that still lies in the Trash is listed by macOS itself, and undo needs it there.
    left.extend("Launch Services record of " + path for path in registrations([APP, *apps])
                if not (path.startswith(HOME + "/.Trash/") and os.path.lexists(path)))
    left = sorted(set(left))
    if not quiet:
        print("No leftovers found in checked locations." if not left else "Left or unchecked:\n  " + "\n  ".join(left))
        say_closed()
    return left


def checked_output(*args):
    status, data, err = out(*args)
    if status:
        raise OSError(f"Could not inspect {args[-1]} with {args[0]}: {err}")
    return data


def state(paths):
    """Everything about these files that an undo has to bring back."""
    v = {}

    def one(p):
        s = os.lstat(p)
        x = {}
        for n in checked_output("/usr/bin/xattr", "-s", p).split("\n"):
            # macOS writes these itself whenever a file is touched.
            if n and n not in ("com.apple.provenance", "com.apple.lastuseddate#PS", "com.apple.macl"):
                x[n] = checked_output("/usr/bin/xattr", "-s", "-p", "-x", n, p)
        acl = [l.strip() for l in checked_output("/bin/ls", "-lde", p).split("\n")[1:] if l.strip()]
        if stat.S_ISREG(s.st_mode):
            with open(p, "rb") as f:
                body = hashlib.sha256(f.read()).hexdigest()
        else:
            body = os.readlink(p) if stat.S_ISLNK(s.st_mode) else sorted(os.listdir(p))
        v[p] = [oct(s.st_mode), s.st_uid, s.st_gid, s.st_flags, s.st_ino, s.st_mtime_ns, s.st_birthtime, x, acl, body]
        if stat.S_ISDIR(s.st_mode):
            for n in os.listdir(p):
                one(f"{p}/{n}")

    for p in paths:
        try:
            os.lstat(p)
        except FileNotFoundError:
            v[p] = "missing"
        else:
            one(p)
    return v


def say_closed():
    if CLOSED:
        print("note: not checked without Full Disk Access, the fixture was not there: " + ", ".join(sorted(CLOSED)))


def has_fda():
    """Whether this terminal has Full Disk Access. Trying these never makes macOS ask."""
    checks = [
        ("/Library/Application Support/com.apple.TCC/TCC.db", False),
        (LIB + "/Safari", True),
        (LIB + "/Mail", True),
        (LIB + "/Application Support/com.apple.TCC/TCC.db", False),
    ]
    for path, is_dir in checks:
        try:
            if is_dir:
                fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
                try:
                    os.listdir(fd)
                finally:
                    os.close(fd)
            else:
                fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
                try:
                    os.read(fd, 1)
                finally:
                    os.close(fd)
            return True
        except OSError as e:
            if e.errno in (errno.ENOENT, errno.ENOTDIR, errno.ELOOP, errno.EPERM, errno.EACCES):
                continue
            continue
    return False


def root_state():
    code, o, e = out("sudo", "/usr/bin/python3", os.path.abspath(__file__), "state", *ROOT_TRACES)
    return json.loads(o) if code == 0 else {"error": e}


def owned_id(result, history):
    ids = result.get("report", {}).get("ids", [])
    if len(ids) != 1 or type(ids[0]) is not int or ids[0] <= 0:
        raise ValueError("Uninstall did not return one operation ID")
    records = [o for o in history if o["id"] == ids[0]]
    if len(records) != 1 or (records[0].get("app") or {}).get("app", {}).get("path") != APP:
        raise ValueError("Cannot confirm the fixture's history entry")
    return ids[0]


def operation(result, owned):
    code, history, error = run_owl("history")
    if code or not isinstance(history, list):
        raise ValueError("History unavailable: " + error)
    op = owned_id(result, history)
    for record in next(o for o in history if o["id"] == op)["records"]:
        move = record["step"].get("Move", {})
        if move.get("from") == APP and record["state"] == "Done":
            dev, ino = owned.files[APP][:2]
            if move["id"] != {"dev": dev, "ino": ino} or os.path.dirname(move["to"]) != HOME + "/.Trash":
                raise ValueError("Unknown fixture move destination")
            owned.apps.append(move["to"])
    return op


def finish(owned, operations):
    failures = []
    # Do not signal processes, delete preference domains, or recursively remove files by name.
    # A failed privileged run needs manual inspection. Keep recovery records on any failure.
    for path in owned.apps:
        try:
            if owned.stamp(os.lstat(path))[:3] != owned.files[APP][:3]:
                return [f"Replaced bundle, kept files and registrations: {path}"]
        except FileNotFoundError:
            continue
    failures.extend(unregister(owned.apps))
    failures.extend(owned.clean())
    failures.extend(check(quiet=True, apps=owned.apps))
    if not failures:
        for op in operations:
            code, _, err = run_owl("history", "forget", str(op), "--yes", "--erase")
            if code:
                failures.append(f"Could not forget {op}: {err}")
    return failures


def run_owl(*a, dialog=False):
    # With OWL_DIALOG the password is asked for in the standard macOS dialog, as in the app.
    env = dict(os.environ, OWL_DIALOG="1") if dialog else None
    code, o, e = out(owl(), *a, "--json", env=env)
    try:
        return code, json.loads(o), e
    except ValueError:
        return code, {"text": o}, e


def outside_run(plan, paths):
    return [i["path"] for i in plan["plans"][0]["items"]
            if i["selected"] and not i["blocked"] and i["path"] not in paths]


def test(root, fda):
    bad = []

    def expect(ok, what):
        print(("ok    " if ok else "FAIL  ") + what)
        if not ok:
            bad.append(what)

    owned = Owned()
    operations = []
    stamps = {}
    op = None
    complete = False
    tmp = tempfile.TemporaryDirectory(prefix="fixture-", dir=ROOT + "/target/tmp")
    try:
        vault = os.path.exists(VAULT)
        create(tmp.name, owned, fda, root)
        if root:
            try:
                create_root(tmp.name)
            finally:
                stamps = as_root("stamps")
            root_before = root_state()
            for keep in (True, False):
                refused, said = helper_refuses(keep)
                expect(refused, "the helper refuses a version nobody approved" + ("" if refused else "\n        " + said))
            expect(root_state() == root_before, "and leaves the files as they were")
            expect(os.path.exists(VAULT) == vault, "and leaves no empty vault")
        mine = [APP] + traces() + (FDA_TRACES if fda else [])
        before = state(mine)
        expect(len(running()) >= 2, "fixture runs, with its background item")
        code, plan, err = run_owl("uninstall", APP, "--all")
        listed = json.dumps(plan)
        expect(code == 0, "preview works and changes nothing")
        for p in mine[1:] + (ROOT_TRACES if root else []):
            expect(p in listed, "found " + p)
        expect(state(mine) == before, "preview left every file as it was")
        odd = strangers(plan) if code == 0 else ["the preview failed"]
        if not odd:
            odd.extend(outside_run(plan, mine + (ROOT_TRACES if root else [])))
        expect(not odd, "Owl would touch only the fixture" + "".join("\n        " + x for x in odd))
        if odd or bad:
            print("Stopped before removing anything.")
            return 1

        code, r, err = run_owl("uninstall", APP, "--all", "--yes")
        print("      owl said:", json.dumps(r.get("report"))[:600], err[:300])
        for name, residue in r.get("residue", []):
            for l in residue["left"]:
                print("      owl still sees:", l["what"], "-", l["why"])
            for l in residue["unchecked"]:
                print("      owl could not check:", l["what"], "-", l["why"], "" if l["root_only"] else "(counts)")
        if fda:
            expect(code == 0, "Owl itself reports nothing left")
        expect(code in (0, 3), f"uninstall finished (exit code {code})")
        op = operation(r, owned)
        left = check(quiet=True, apps=owned.apps)
        expect(not left, "independent check finds nothing" + "".join("\n        " + l for l in left))
        code, r, err = run_owl("undo", str(op))
        expect(code == 0, f"undo finished (exit code {code}) {json.dumps(r)[:300] if code else ''}")
        after = state(mine)
        diff = [p for p in sorted(set(before) | set(after)) if before.get(p) != after.get(p)]
        for p in diff:
            print("        before", before.get(p), "\n        after ", after.get(p))
        expect(not diff, "undo restored every file exactly: content, dates, owner, permissions, flags, attributes" + "".join("\n        " + p for p in diff))
        expect(loaded(AGENT, f"gui/{os.getuid()}"), "background item runs again")
        stale = stale_records()
        expect(not stale, "undo leaves no record of the place in the Trash" + "".join("\n        " + p for p in stale))
        if root:
            root_after = root_state()
            expect("error" not in root_before and root_after == root_before, "files that need an administrator are back exactly as they were")
            if root_after != root_before:
                print("        before", root_before, "\n        after ", root_after)
            expect(loaded(DAEMON, "system"), "system service runs again")

        if bad:
            return 1
        operations.append(op)
        code, plan, err = run_owl("uninstall", APP, "--all", "--erase")
        odd = strangers(plan) if code == 0 else ["the preview failed"]
        if not odd:
            odd.extend(outside_run(plan, mine + (ROOT_TRACES if root else [])))
        expect(not odd, "Owl would erase only the fixture" + "".join("\n        " + x for x in odd))
        if odd or bad:
            print("Stopped before erasing anything.")
            return 1
        code, r, err = run_owl("uninstall", APP, "--all", "--erase", "--yes", dialog=root)
        for name, residue in r.get("residue", []):
            for l in residue["left"]:
                print("      owl still sees:", l["what"], "-", l["why"])
            for l in residue["unchecked"]:
                print("      owl could not check:", l["what"], "-", l["why"], "" if l["root_only"] else "(counts)")
        if fda:
            expect(code == 0, "with Full Disk Access Owl could check every place")
        expect(code in (0, 3), f"erase finished (exit code {code})")
        operations.append(operation(r, owned))
        left = check(quiet=True, apps=owned.apps)
        expect(not left, "independent check finds nothing after erasing" + "".join("\n        " + l for l in left))
        if root:
            expect(os.path.exists(VAULT) == vault, "no empty vault is left behind")
            status, copies, _ = out("sudo", "/usr/bin/find", "/private/var/root", "-maxdepth", "1", "-name", ".owl.*")
            expect(status == 0 and not copies.strip(), "the helper left no copy of itself")
        complete = not bad
    finally:
        tmp.cleanup()
        stop_fixture()
        if stamps:
            try:
                for problem in as_root("unroot", json.dumps(stamps)):
                    print("note: " + problem)
            except OSError as e:
                print("note: " + str(e))
        if bad and op:
            print(f"note: anything still missing is in the Trash or the vault: owl undo {op}")
        if not complete:
            # First what is known to be unchanged, then the rest, which macOS or the app itself wrote to.
            owned.clean()
            for line in sweep():
                print("note: " + line)
            forget_old_records()
        left = finish(owned, operations if complete else [])
        expect(not left, "final cleanup and verification" + "".join("\n        " + l for l in left))
    say_closed()
    print(f"\n{len(bad)} failed" if bad else "\nEverything passed")
    return 1 if bad else 0


def strangers(plan):
    """What Owl would touch that is not the fixture's. Anything unclear counts, so the test stops before a removal."""
    plans = plan.get("plans") if isinstance(plan, dict) else None
    if not isinstance(plans, list) or len(plans) != 1:
        return ["no readable plan"]
    bad = []
    p = plans[0]
    if p["vendor"]:
        bad.append(f"vendor uninstaller {p['vendor']}")
    bad += [f"running app {n}" for n in p["running"] if not ours(n)]
    chosen = [i for i in p["items"] if i["selected"] and not i["blocked"]]
    if not chosen:
        bad.append("nothing is selected")
    bad += [i["path"] for i in chosen if not ours(i["path"])]
    for r in p["regs"]:
        if not r["selected"]:
            continue
        for kind, v in r["step"].items():
            # Each entry of a list and each line of a file is removed on its own, so each has to be the fixture's.
            parts = [e[1] for e in v.get("entries", v.get("lines", []))] or [json.dumps(v)]
            bad += [f"{kind}: {x[:200]}" for x in parts if not ours(x)]
    return bad


if __name__ == "__main__":
    a = sys.argv[1:]
    if a[:1] == ["test"]:
        sys.exit(test("--root" in a, "--fda" in a))
    elif a[:1] == ["state"]:
        assert all(p in ROOT_TRACES for p in a[1:])
        print(json.dumps(state(a[1:])))
    elif a == ["stamps"]:
        print(json.dumps(root_stamps()))
    elif a[:1] == ["unroot"] and len(a) == 2:
        print(json.dumps(unroot(json.loads(a[1]))))
    elif a == ["fda"]:
        sys.exit(0 if has_fda() else 1)
    elif a == ["check"]:
        sys.exit(1 if check() else 0)
    elif a[:1] in (["clean"], ["create"]):
        sys.exit("Use test for a single owned run. Inspect prior leftovers with check.")
    else:
        print(__doc__)
        sys.exit(2)
