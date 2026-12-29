#!/usr/bin/env python3
"""Takes the pictures in docs/images from a made-up Mac, so that they show nobody's real apps or files.

Needs a debug build first: scripts/package.sh --debug
Takes all pictures, or only those you name: screenshots.py clean disk
Leave the Mac alone meanwhile, because Owl's window has to be the one in use.
"""
import os
import pathlib
import plistlib
import shutil
import subprocess
import sys
import tempfile
import time

ROOT = pathlib.Path(__file__).resolve().parent.parent
OWL = ROOT / "target/debug-app.noindex/Owl.app/Contents/MacOS/owl"
OUT = ROOT / "docs/images"
MB = 1_000_000
DAY = 86_400

# Name, symbol, two colours, size in MB. None of these apps exists.
APPS = [
    ("Pixel Forge", "paintbrush.pointed.fill", "FF8A3D", "E0357A", 412),
    ("Tidepool Notes", "note.text", "FFD34D", "F5A300", 96),
    ("Northwind Mail", "envelope.fill", "4DB5FF", "1C6BE0", 148),
    ("Lumen Player", "play.fill", "8E6BFF", "4A2BD6", 73),
    ("Waypoint", "map.fill", "52D69A", "118F63", 205),
    ("Cobalt Editor", "chevron.left.forwardslash.chevron.right", "3E4C66", "161C2B", 338),
    ("Harbor Sync", "arrow.triangle.2.circlepath", "44D4DE", "0E7FA3", 121),
    ("Papercrane", "bird.fill", "FF9FB8", "E2557F", 54),
    ("Metronome Studio", "metronome.fill", "FF6B5E", "B3202C", 287),
    ("Quarry", "cylinder.split.1x2.fill", "A9B4C4", "5C6B80", 167),
]

ICONS = r"""
import AppKit
func color(_ s: String) -> NSColor {
    let v = Int(s, radix: 16)!
    return NSColor(srgbRed: CGFloat(v >> 16) / 255, green: CGFloat(v >> 8 & 255) / 255, blue: CGFloat(v & 255) / 255, alpha: 1)
}
let a = Array(CommandLine.arguments.dropFirst())
for i in stride(from: 0, to: a.count, by: 4) {
    try! FileManager.default.createDirectory(atPath: a[i], withIntermediateDirectories: true)
    for (name, px) in [("16x16", 16), ("16x16@2x", 32), ("32x32", 32), ("32x32@2x", 64), ("128x128", 128), ("128x128@2x", 256), ("256x256", 256), ("256x256@2x", 512)] {
        let n = CGFloat(px)
        let r = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: px, pixelsHigh: px, bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
        NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: r)
        let box = NSRect(x: n * 0.1, y: n * 0.1, width: n * 0.8, height: n * 0.8)
        let shape = NSBezierPath(roundedRect: box, xRadius: n * 0.18, yRadius: n * 0.18)
        NSGradient(starting: color(a[i + 2]), ending: color(a[i + 3]))!.draw(in: shape, angle: -90)
        let c = NSImage.SymbolConfiguration(pointSize: n * 0.36, weight: .semibold).applying(.init(paletteColors: [.white]))
        let s = NSImage(systemSymbolName: a[i + 1], accessibilityDescription: nil)!.withSymbolConfiguration(c)!
        let k = min(1, n * 0.52 / max(s.size.width, s.size.height))
        let w = s.size.width * k, h = s.size.height * k
        s.draw(in: NSRect(x: (n - w) / 2, y: (n - h) / 2, width: w, height: h))
        try! r.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: "\(a[i])/icon_\(name).png"))
    }
}
"""


def put(path, size=4096, age=0):
    """A file that takes up `size` bytes on the disk without anything being written into it."""
    import fcntl
    import struct
    path.parent.mkdir(parents=True, exist_ok=True)
    with open(path, "wb") as f:
        # F_PREALLOCATE with F_ALLOCATEALL, from the end of the file.
        fcntl.fcntl(f, 42, struct.pack("Iiqqq", 4, 3, 0, int(size), 0))
        f.truncate(int(size))
    if age:
        t = time.time() - age * DAY
        os.utime(path, (t, t))


def ident(name):
    return "app.owldemo." + name.lower().replace(" ", "")


def make_mac(mac, work):
    home = mac / "Users/tester"
    lib = home / "Library"
    icons = []
    for name, symbol, a, b, _ in APPS:
        icons += [str(work / f"{name}.iconset"), symbol, a, b]
    (work / "icons.swift").write_text(ICONS)
    subprocess.run(["swift", str(work / "icons.swift"), *icons], check=True)
    for n, (name, _, _, _, size) in enumerate(APPS):
        app = mac / "Applications" / f"{name}.app/Contents"
        (app / "MacOS").mkdir(parents=True)
        (app / "Resources").mkdir()
        i = ident(name)
        (app / "Info.plist").write_bytes(plistlib.dumps({
            "CFBundleIdentifier": i, "CFBundleName": name, "CFBundleExecutable": name,
            "CFBundlePackageType": "APPL", "CFBundleIconFile": "icon",
            "CFBundleShortVersionString": f"{n % 4 + 1}.{n * 3 % 7}.{n % 3}", "CFBundleVersion": str(100 + n)}))
        (app / "MacOS" / name).write_text("#!/bin/sh\n")
        (app / "MacOS" / name).chmod(0o755)
        subprocess.run(["iconutil", "-c", "icns", str(work / f"{name}.iconset"), "-o",
                        str(app / "Resources/icon.icns")], check=True)
        put(app / "Frameworks/Engine.framework/Engine", size * MB)
        put(lib / "Preferences" / f"{i}.plist", 6000)
        put(lib / "Caches" / i / "Cache.db", (20 + 37 * n % 90) * MB, 9)
        put(lib / "Application Support" / name / "Library.db", (12 + 53 * n % 160) * MB)
        put(lib / "HTTPStorages" / i / "httpstorages.sqlite", 90_000)
        put(lib / "Saved Application State" / f"{i}.savedState" / "windows.plist", 12_000)
    forge = ident("Pixel Forge")
    put(lib / "Logs/Pixel Forge/render.log", 18 * MB, 3)
    put(lib / "Containers" / f"{forge}.quicklook" / "Data/Library/Caches/previews.db", 31 * MB)
    put(lib / "Application Scripts" / forge / "export.scpt", 9000)
    put(lib / "Application Support/CrashReporter/Pixel Forge_26C61769-88B2-5465-AD2A-38C2F7F12533.plist", 700)
    job = {"Label": f"{forge}.helper", "RunAtLoad": True,
           "ProgramArguments": [str(mac / "Applications/Pixel Forge.app/Contents/MacOS/Pixel Forge")]}
    (lib / "LaunchAgents").mkdir()
    (lib / "LaunchAgents" / f"{forge}.helper.plist").write_bytes(plistlib.dumps(job))
    # What is left of apps that are gone.
    for name, size in [("Slate Board", 164), ("Fathom Chat", 88), ("Orchard", 41)]:
        put(lib / "Application Support" / ident(name) / "Store.db", size * MB, 200)
        put(lib / "Caches" / ident(name) / "Cache.db", size // 3 * MB, 200)
        put(lib / "Preferences" / f"{ident(name)}.plist", 5000, 200)
    # Things people have.
    for p, size, age in [
        ("Movies/Iceland 2025.mov", 2900, 300), ("Movies/Birthday.mov", 1240, 90),
        ("Movies/Drafts/Trailer v3.mov", 860, 30), ("Movies/Drafts/Trailer v2.mov", 640, 45),
        ("Documents/Thesis/Scans.pdf", 420, 60), ("Documents/Thesis/Figures.zip", 310, 61),
        ("Documents/Contracts/Archive.zip", 190, 400), ("Documents/Sketches.key", 260, 20),
        ("Downloads/Workshop.mov", 566, 95), ("Downloads/Lecture 04.mp4", 780, 15),
        ("Music/Field Recordings/Harbour.wav", 540, 210), ("Music/Field Recordings/Forest.wav", 470, 211),
        ("Music/Demos/Night Bus.aiff", 180, 33), ("Desktop/Moodboard.psd", 390, 4),
        ("Developer/atlas/target/debug/deps/libatlas.rlib", 690, 50),
        ("Developer/storefront/node_modules/bundle/index.js", 480, 70),
        ("Library/Developer/Xcode/DerivedData/Atlas-abc/Build/out.o", 910, 25),
        ("Library/Caches/Homebrew/downloads/one.tar.gz", 240, 40),
        ("Library/Logs/Harbor Sync/sync.log", 46, 12), (".Trash/Old backup.zip", 330, 8),
    ]:
        put(home / p, size * MB, age)
    (home / "Developer/atlas/Cargo.toml").write_text('[package]\nname = "atlas"\n')
    (home / "Developer/storefront/package.json").write_text("{}")


SCRIPT = """
resize 1120x720
show
wait 1
{steps}
quit
"""


def drive(mac, shots, look, steps):
    data = mac / "OwlData"
    shutil.rmtree(data, ignore_errors=True)
    data.mkdir(mode=0o700)
    for name, text in [("settings.json", '{"exclusions":[],"welcomed":true,"language":"en","appearance":"%s","menu_items":%s}'
                        % (look, '["owl"]' if "panel" in steps else "[]")),
                       (".settings-initialized", "1")]:
        (data / name).write_text(text)
        (data / name).chmod(0o600)
    script = shots / "script"
    script.write_text(SCRIPT.format(steps=steps.strip()))
    env = dict(os.environ, OWL_SANDBOX=str(mac), OWL_DRIVE=str(script), OWL_SHOTS=str(shots),
               OWL_PLAY="laptop", OWL_TALL="1300")
    out = subprocess.run([str(OWL)], env=env, capture_output=True, text=True, timeout=120).stdout
    bad = [l for l in out.splitlines() if l.startswith("DRIVE FAIL")]
    if bad and "another app is in use" in bad[0]:
        return False
    if bad:
        sys.exit("\n".join(bad))
    return True


def main():
    if not OWL.exists():
        sys.exit("Build it first: scripts/package.sh --debug")
    OUT.mkdir(parents=True, exist_ok=True)
    steps = pathlib.Path(__file__).with_name("screenshots.txt").read_text().split("---\n")
    with tempfile.TemporaryDirectory(prefix="owl-shots.") as t:
        work = pathlib.Path(t).resolve()
        mac, shots = work / "mac", work / "shots"
        mac.mkdir(mode=0o700)
        shots.mkdir()
        make_mac(mac, work)
        for part in steps:
            look, _, rest = part.partition("\n")
            name = rest.split("shot ")[-1].strip()
            if sys.argv[1:] and name not in sys.argv[1:]:
                continue
            if not any(drive(mac, shots, look.strip(), rest) for _ in range(5)):
                sys.exit(f"{name}: another app was in use every time")
        for p in sorted(shots.glob("*.png")):
            shutil.copyfile(p, OUT / p.name)
            # A panel is small enough as it is.
            if not p.name.startswith("panel"):
                subprocess.run(["sips", "-Z", "1600", str(OUT / p.name)], check=True, capture_output=True)
            print(OUT / p.name)


if __name__ == "__main__":
    main()
