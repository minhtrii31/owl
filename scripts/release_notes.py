#!/usr/bin/env python3
"""Checks that dist belongs to a tag, and prints the notes for its release: release_notes.py v1.1.0"""
import hashlib
import json
import pathlib
import re
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent


def signed(manifest):
    """Does the signature fit the key that is built into Owl?"""
    # A public P-256 key in DER is this header and the point.
    der = bytes.fromhex("3059301306072a8648ce3d020106082a8648ce3d030107034200"
                        + (ROOT / "src/update-key.txt").read_text().strip())
    with tempfile.TemporaryDirectory() as t:
        t = pathlib.Path(t)
        (t / "key.der").write_bytes(der)
        (t / "sig").write_bytes(bytes.fromhex(manifest["signature"]))
        subprocess.run(["openssl", "pkey", "-pubin", "-inform", "DER", "-in", t / "key.der", "-out", t / "key.pem"],
                       check=True)
        return subprocess.run(["openssl", "dgst", "-sha256", "-verify", t / "key.pem", "-signature", t / "sig"],
                              input=manifest["release"].encode(), stdout=subprocess.DEVNULL).returncode == 0


def main(tag):
    version = re.sub("^v", "", tag)
    cargo = re.search(r'^version = "(.*)"', (ROOT / "Cargo.toml").read_text(), re.M).group(1)
    manifest = json.loads((ROOT / "dist/update.json").read_text())
    release = json.loads(manifest["release"])
    digest = hashlib.sha256((ROOT / "dist/Owl.dmg").read_bytes()).hexdigest()
    if not version == cargo == release["version"]:
        sys.exit(f"{tag} is not {cargo} in Cargo.toml or {release['version']} in dist/update.json")
    if digest != release["sha256"]:
        sys.exit("dist/Owl.dmg is not the disk image that dist/update.json describes")
    if not signed(manifest):
        sys.exit("dist/update.json is not signed with the key in src/update-key.txt")
    log = (ROOT / "CHANGELOG.md").read_text()
    notes = re.search(rf"^## \[{re.escape(version)}\].*?\n(.*?)(?=^## |^\[)", log, re.S | re.M)
    if not notes:
        sys.exit(f"CHANGELOG.md says nothing about {version}")
    print(notes.group(1).strip())
    macos = re.sub(r"\.0$", "", release["min_macos"])
    print(f"\n---\n\nNeeds macOS {macos} or later and Apple silicon. "
          "[How to install](https://github.com/minhtrii31/owl#install)\n")
    print(f"SHA-256 of `Owl.dmg`: `{digest}`")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    main(sys.argv[1])
