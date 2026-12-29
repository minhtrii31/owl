#!/bin/bash
# Builds dist/build.noindex/Owl.app. With --debug: target/debug-app.noindex/Owl.app, for testing.
set -euo pipefail
cd "$(dirname "$0")/.."
. ./env.sh

TOP=$(mktemp -d "${TMPDIR:-/tmp}/owl-pkg.XXXXXX")
cleanup() {
  rm -rf "$TOP"
}
trap cleanup EXIT
WORK="$TOP/work.noindex"
mkdir "$WORK"

if [ ! -x "$CARGO_HOME/bin/cargo" ]; then
  echo "Installing Rust into .toolchain (about 600 MB, nothing outside this folder)…"
  mkdir -p .toolchain
  curl --proto '=https' --tlsv1.2 -fsSL https://static.rust-lang.org/rustup/dist/aarch64-apple-darwin/rustup-init -o "$WORK/rustup-init"
  chmod +x "$WORK/rustup-init"
  "$WORK/rustup-init" -y --no-modify-path --profile minimal -c clippy -c rustfmt --default-toolchain stable
fi

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
if [ "${1:-}" = --debug ]; then
  cargo build
  BUILD=target/debug DEST_APP=target/debug-app.noindex/Owl.app
else
  # The program should not name folders of the Mac it was built on.
  CARGO_ENCODED_RUSTFLAGS=$(printf -- '--remap-path-prefix=%s=.\037--remap-path-prefix=%s=deps' "$PWD" "$CARGO_HOME/registry/src") \
    cargo build --release
  BUILD=target/release DEST_APP=dist/build.noindex/Owl.app
fi

APP="$WORK/Owl.app"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Helpers" "$APP/Contents/Resources"
cp "$BUILD/owl" "$APP/Contents/MacOS/owl"
cp "$BUILD/owl-helper" "$APP/Contents/Helpers/owl-helper"
cp "$BUILD/owl-guard" "$APP/Contents/Helpers/owl-guard"
cp LICENSE "$APP/Contents/Resources/LICENSE"
ICONS="$WORK/owl.iconset"
"$BUILD/owl" make-icon "$ICONS"
iconutil -c icns "$ICONS" -o "$APP/Contents/Resources/owl.icns"
cat > "$APP/Contents/Info.plist" <<P
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>local.owl.app</string>
<key>CFBundleName</key><string>Owl</string>
<key>CFBundleDisplayName</key><string>Owl</string>
<key>CFBundleExecutable</key><string>owl</string>
<key>CFBundleIconFile</key><string>owl</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>$VERSION</string>
<key>CFBundleVersion</key><string>$VERSION</string>
<key>CFBundleDevelopmentRegion</key><string>en</string>
<key>CFBundleLocalizations</key><array><string>en</string><string>vi</string></array>
<key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
<key>LSEnvironment</key><dict><key>MallocSpaceEfficient</key><string>1</string></dict>
<key>LSApplicationCategoryType</key><string>public.app-category.utilities</string>
<key>LSMinimumSystemVersion</key><string>27.0</string>
<key>LSArchitecturePriority</key><array><string>arm64</string></array>
<key>NSHighResolutionCapable</key><true/>
<key>NSPrincipalClass</key><string>NSApplication</string>
<key>NSHumanReadableCopyright</key><string>Copyright © 2026 minhtrii31. GNU General Public License, version 3 or later.</string>
<key>CFBundleDocumentTypes</key><array><dict>
  <key>CFBundleTypeName</key><string>Application</string>
  <key>CFBundleTypeRole</key><string>Viewer</string>
  <key>LSHandlerRank</key><string>None</string>
  <key>LSItemContentTypes</key><array><string>com.apple.application-bundle</string></array>
</dict></array>
<key>NSDesktopFolderUsageDescription</key><string>Owl looks for large files, projects and leftovers here when you ask it to.</string>
<key>NSDocumentsFolderUsageDescription</key><string>Owl looks for large files, projects and leftovers here when you ask it to.</string>
<key>NSDownloadsFolderUsageDescription</key><string>Owl looks for large files, projects and leftovers here when you ask it to.</string>
<key>NSRemovableVolumesUsageDescription</key><string>Owl shows what takes up space on this disk when you ask it to.</string>
<key>NSNetworkVolumesUsageDescription</key><string>Owl shows what takes up space on this disk when you ask it to.</string>
<key>NSAppleEventsUsageDescription</key><string>Owl uses this only when you ask it to do something in another app.</string>
</dict></plist>
P
# What macOS shows when it asks for access, in the languages Owl speaks.
mkdir -p "$APP/Contents/Resources/en.lproj" "$APP/Contents/Resources/vi.lproj"
echo '"CFBundleDisplayName" = "Owl";' > "$APP/Contents/Resources/en.lproj/InfoPlist.strings"
cat > "$APP/Contents/Resources/vi.lproj/InfoPlist.strings" <<P
"CFBundleDisplayName" = "Owl";
"NSDesktopFolderUsageDescription" = "Owl tìm tệp lớn, dự án và tệp còn sót ở đây khi bạn yêu cầu.";
"NSDocumentsFolderUsageDescription" = "Owl tìm tệp lớn, dự án và tệp còn sót ở đây khi bạn yêu cầu.";
"NSDownloadsFolderUsageDescription" = "Owl tìm tệp lớn, dự án và tệp còn sót ở đây khi bạn yêu cầu.";
"NSRemovableVolumesUsageDescription" = "Owl cho biết những gì chiếm dung lượng trên ổ đĩa này khi bạn yêu cầu.";
"NSNetworkVolumesUsageDescription" = "Owl cho biết những gì chiếm dung lượng trên ổ đĩa này khi bạn yêu cầu.";
"NSAppleEventsUsageDescription" = "Owl chỉ dùng quyền này khi bạn yêu cầu thao tác trong ứng dụng khác.";
P
plutil -lint -s "$APP"/Contents/Resources/*.lproj/InfoPlist.strings
codesign --force --sign - --identifier local.owl.helper "$APP/Contents/Helpers/owl-helper"
codesign --force --sign - --identifier local.owl.guard "$APP/Contents/Helpers/owl-guard"
codesign --force --sign - "$APP"
codesign --verify --strict "$APP"

mkdir -p "$(dirname "$DEST_APP")"
swap_path() {
  local src="$1"
  local dst="$2"
  local bak="$WORK/$(basename "$dst").bak.$$"
  if [ -e "$dst" ]; then
    mv "$dst" "$bak"
  fi
  if mv "$src" "$dst"; then
    rm -rf "$bak"
  else
    [ -e "$bak" ] && mv "$bak" "$dst"
    return 1
  fi
}

swap_path "$APP" "$DEST_APP"
echo "Built $PWD/$DEST_APP"
