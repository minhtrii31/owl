<div align="center">

<img src="docs/images/icon.png" width="128" height="128" alt="Owl">

# Owl

**Uninstall Mac apps completely. Clean up. See what takes up space and what slows your Mac down.**<br>A native app and a command line tool in one, written in Rust.

[![CI](https://github.com/minhtrii31/owl/actions/workflows/ci.yml/badge.svg)](https://github.com/minhtrii31/owl/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/minhtrii31/owl?color=2f7bf6)](https://github.com/minhtrii31/owl/releases/latest)
[![macOS 27+](https://img.shields.io/badge/macOS-27%2B-black?logo=apple)](#install)
[![Rust](https://img.shields.io/badge/Rust-2024-b7410e?logo=rust&logoColor=white)](docs/development.md)
[![GPL 3.0](https://img.shields.io/badge/license-GPL--3.0-green)](LICENSE)

**English** · [Tiếng Việt](README.vi.md)

[Download](https://github.com/minhtrii31/owl/releases/latest/download/Owl.dmg) · [Command line](docs/cli.md) · [Safety](docs/safety.md) · [Changelog](CHANGELOG.md)

</div>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/uninstaller-dark.png">
  <img src="docs/images/uninstaller.png" alt="Owl showing everything that belongs to an app">
</picture>

## Why Owl

- **It shows its evidence.** Every file Owl finds for an app says why it belongs there. What only shares the name is listed, but never selected for you.
- **It checks its own work.** After an uninstall, Owl searches again from scratch and reports what is left.
- **You can go back.** Removed files go to the Trash, and History puts them back with their dates, owner and permissions.
- **It leaves you alone.** No telemetry, no accounts, no "RAM booster". Owl goes online only to look for new versions: of your apps when you ask, and of itself as often as you allow.

## Features

| | |
| --- | --- |
| **Uninstaller** | Finds and removes everything that belongs to an app. Resets apps, handles several at once, accepts an app dropped on the window. |
| **Leftovers** | Data of apps that are no longer installed. |
| **Install Trace** | Records what an installation creates, so removing it later needs no guessing. |
| **Updates** | Looks for newer versions when you ask: of apps from Homebrew, the App Store and GitHub, of apps with their own feed, and of apps you installed by hand. Says which servers that contacts and what they learn. Versions and apps can be skipped. |
| **Clean** | Caches, logs, old installers, developer leftovers and the Trash. Each group explains what happens if you remove it. Can also run every day or week, for what is certain. |
| **Disk** | A map and a list of any folder, large and old files, duplicates, purgeable space and snapshots. |
| **Projects** | Build output that can be made again. |
| **Overview** | CPU, GPU, memory, disk, network, temperatures, power and battery. A click on a card opens the details, down to every core and sensor. Alerts are optional. |
| **Menu bar** | The figures you choose, small or with symbols, in one color or several. Each opens a panel with graphs of the last five minutes, every core, every temperature sensor, the fan, and what uses the most. **Keep Awake** is at the bottom of every panel. |
| **Processes** | What each app uses now, today and over 7 days: on average, at its peak, in the background, with the display off or on battery. |
| **Optimize** | Says whether processor, memory, heat, disk and battery are normal, or what is wrong and what helps. Lists what is running, and suggests settings that save energy. It changes nothing by itself. |
| **Touch Bar** | For MacBook Pro with Touch Bar: keeps the bar at a brightness you choose instead of dimming it, and helps when it is black or stuck. |
| **Startup, Maintenance, History** | Login and background items, maintenance that still has an effect, and everything Owl did, with undo. |

<table>
  <tr>
    <td width="50%"><img src="docs/images/overview.png" alt="Overview with CPU, memory, GPU and disk"></td>
    <td width="50%"><img src="docs/images/disk.png" alt="Map of a folder on the Disk page"></td>
  </tr>
  <tr>
    <td align="center"><b>Overview</b><br>What the Mac is doing right now</td>
    <td align="center"><b>Disk</b><br>What takes up space, as a map and a list</td>
  </tr>
</table>

<div align="center">

<img src="docs/images/panel.png" width="360" alt="Panel in the menu bar with graphs of CPU, GPU, memory, temperature, network and power">
<img src="docs/images/panel-cpu.png" width="360" alt="CPU panel with every core and every temperature sensor">

</div>

<img src="docs/images/clean.png" alt="Clean with groups of files and an explanation of each">

## Install

Owl needs **macOS 27 or later** and a Mac with **Apple silicon**.

1. Download [**Owl.dmg**](https://github.com/minhtrii31/owl/releases/latest/download/Owl.dmg), open it and drag Owl to Applications.
2. Open Owl. macOS says it could not check the app, because Owl is not notarized by Apple. Click **Done**.
3. Open **System Settings > Privacy & Security**, scroll down to the message about Owl and click **Open Anyway**.

From version 1.1.0 on, Owl can update itself. Under **Settings > Owl** you choose how often it looks, and whether it installs new versions without asking. It installs only releases signed by their author.

> [!TIP]
> Owl works without any permission, but macOS then hides some places from it. Allow **Full Disk Access** to let it check everything. From version 1.1.2 on, it stays allowed after updates. When you update from an older version, remove Owl from the list and add it again once.

## Command line

```console
$ alias owl="/Applications/Owl.app/Contents/MacOS/owl"
$ owl uninstall "Pixel Forge"          # shows what would be removed
$ owl uninstall "Pixel Forge" --yes    # does it
$ owl undo                             # puts it back
$ owl optimize                         # is this Mac all right, and what is running
```

Nothing is removed without `--yes`, and nothing is deleted for good without `--erase`. Add `--json` for scripts. See the [command line guide](docs/cli.md).

## Safety

Every removal passes one gate that allows known kinds of places and refuses everything else: macOS, other users, passwords, cloud folders, photo libraries and Git data. Owl writes each step down before taking it, so an interrupted operation can be undone or finished. Nothing that runs as root is ever installed.

[How Owl keeps your files safe](docs/safety.md) describes this in detail. Found a hole in it? Please [report it privately](SECURITY.md).

## Build it yourself

You need only the Command Line Tools (`xcode-select --install`), not Xcode.

```sh
git clone https://github.com/minhtrii31/owl.git
cd owl
scripts/package.sh         # makes dist/build.noindex/Owl.app
```

The first run downloads Rust into the project folder and changes nothing outside it. [Development](docs/development.md) has the details.

## Contributing

Bug reports, ideas, translations and pull requests are welcome. **Help > Report a Problem…** in Owl fills in the form for you and shows you what is in it first. [CONTRIBUTING.md](CONTRIBUTING.md) says how to start.

## Thanks

[Mole](https://github.com/tw93/Mole), [Stats](https://github.com/exelban/stats) and [Pearcleaner](https://github.com/alienator88/Pearcleaner) were the inspiration for what an app like this has to handle. Owl's code was written from scratch and contains none of theirs.

## License

Copyright © 2026 minhtrii31. Owl is free software under the [GNU General Public License](LICENSE), version 3 or later: you may use, change and share it, and whoever passes on a changed version has to share its source code under the same license. Versions up to 1.3.0 were released under the MIT License.
