# Changelog

All notable changes to Owl. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org).

## [Unreleased]

### Added
- For MacBook Pro with Touch Bar: Maintenance > Touch Bar keeps the bar at a brightness you choose. It is then lit or off, and never dimmed. You choose after how many seconds it switches off, and how. This is off until you switch it on.
- The same panel lights a Touch Bar that is black or stuck, and can restart the parts of macOS that run it.
- Processes and `owl usage` say when nothing was recorded, and why.
- When Owl ended unexpectedly, it says so the next time you open it, with what is known about it.

## [1.2.0] - 2026-12-28

### Added
- Owl records what every app uses: processor, graphics, memory, energy and disk, on average and at its peak. Processes shows it for now, today and the last 7 days, the most demanding apps first.
- A page for each app says what it uses in front, in the background, with the display off, on battery or while the Mac is hot, and whether a new version uses more than the one before.
- Optimize points out apps that keep working in the background or while the display is off.
- `owl usage` gives the same in Terminal, also as JSON.
- Settings > Usage switches recording off, sets how long it is kept, and deletes it. Nothing leaves the Mac.

### Fixed
- Install Trace no longer keeps a processor core busy for a long time when many files change at once.
- Files that were there long before an app arrived are no longer listed under it.

## [1.1.3] - 2026-12-28

### Changed
- Small cleanups inside the app. Everything works as before.

## 1.1.2 - 2026-12-28

### Fixed
- Owl keeps Full Disk Access after an update. It is now signed with a certificate that stays the same, so macOS knows it again. Because the signature changes with this version, you have to remove Owl from the list and add it again one last time.

## 1.1.1 - 2026-12-28

### Changed
- The panels in the menu bar are real Liquid Glass: what lies behind them shines through, instead of a flat white or black background.
- Symbols in these panels have the colour of the text, so they stay visible over any wallpaper.

## 1.1.0 - 2026-12-28

### Added
- Owl finds and installs its own new versions. You choose how often it looks, at which hour, and whether it installs them without asking. Only releases signed by their author are accepted.
- `owl self-update` does the same in Terminal.
- Optimize names what slows the Mac down or makes it unstable, with evidence and what helps. Also as `owl optimize`.
- Menu bar readings stand together in one item, or each on its own with its own panel.

### Changed
- The Disk page reads volumes in the background and no longer stalls.

### Fixed
- Uninstalling an app that is running removes the files it writes while it quits.
- A locked item that cannot be unlocked stops an erase before anything is changed.
- Owl no longer quits while files are being removed.

## 1.0.6 - 2026-12-27

### Added
- Uninstalling also takes the installer Homebrew downloaded, the downloads of an app's updater, and macOS's crash records.
- `--keychain` deletes the app's keychain items.

### Fixed
- Clean checks every open file, and again right before removing.
- Projects, Large Files and Duplicates name the places they could not read.

## 1.0.5 - 2026-12-27

### Fixed
- Places that macOS closes to every app no longer count as a failure.

## 1.0.4 - 2026-12-27

### Fixed
- The recoverable copy in the Trash is no longer reported as a leftover.

## 1.0.3 - 2026-12-27

### Security
- The administrator helper reads every file again and refuses anything that changed since you approved it.

## 1.0.2 - 2026-12-27

### Fixed
- Stricter checks of paths, exclusions, history and selections.

## 1.0.1 - 2026-12-27

### Fixed
- Detection of Full Disk Access, protection of iCloud folders, and power readings.

## 1.0.0 - 2026-12-27

First version.

[1.2.0]: https://github.com/minhtrii31/owl/releases/tag/v1.2.0
[1.1.3]: https://github.com/minhtrii31/owl/releases/tag/v1.1.3
