# Changelog

All notable changes to Owl. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org).

## [1.4.3] - 2026-12-31

### Added
- Keep Awake goes on when Owl updates itself, for the time that was left.

### Changed
- Open Owl is in the bottom row of every panel in the menu bar. Settings moved into the menu at the top right.
- A warning in the panel says where its button leads: See What Is Busy opens Processes. Where Clean or Optimize below it is the answer, there is no second button for it.
- What the menu of Keep Awake says about the lid and other apps now looks like text, not like buttons that do not work.

### Fixed
- Owl quit unexpectedly when you chose Keep the Display On Too in the menu of Keep Awake.
- The title of a warning in the panel was cut off, and its symbol could shrink to a dot.
- Settings kept showing the old choice while it was open and you changed Keep Awake in a panel.
- Keep Awake that ran out while the Mac slept ends as soon as the Mac wakes.

## [1.4.2] - 2026-12-30

### Fixed
- `owl usage --since … --all` shows what the whole Mac did in that time. It said 0 for the processor and nothing about graphics and temperature.
- `owl usage --since` no longer gives a mean as the highest use, or 0 for what is not known.
- The last run of Owl itself ends when Owl quits. It was shown as still going on, and was missing from its list of runs later.

## [1.4.1] - 2026-12-30

### Added
- The uninstaller also shows sounds in `~/Library/Sounds` that carry the name of the app or of its program, and a hidden folder in your home folder with exactly the name of the program. Both are only shown and never selected, as another program may use them.

### Changed
- Duplicates reads files that share their storage only once, reads fewer files at the same time, and shows how much it has compared.
- Clean, Large Files, Duplicates and Projects keep their lists, and what you selected in them, while they look again. They renew themselves when you come back to them or to Owl; Duplicates then only leaves out what is gone.
- Disk stays in the folder you are in while it looks again, and can be used meanwhile. Choosing the same disk or folder once more shows it at once.
- After a removal or an undo in Clean, Large Files or Projects the list is there at once, without what was removed.
- Duplicates does not read files again that did not change since it compared them. Before one is removed, it is still read again.
- A scan in Clean, Disk, Large Files, Duplicates or Projects goes on for 20 seconds when you open another page, and then ends. It starts again when you come back. Closing the window ends it at once.
- After an uninstall the result is there as soon as everything is removed, with Undo. Owl checks for what is left meanwhile, and you can go on with another app.
- An app you choose in the Uninstaller appears at once. One you looked at before is there with all it had, and is checked again while you read it.
- The Uninstaller, Leftovers and Updates renew themselves when you come back to them or to Owl, and keep showing their lists while they look again.
- Updates can be used while it asks for new versions, and says which apps came or changed after the check.
- After duplicates were removed, the list shows what is left at once instead of comparing everything again.
- Optimize shows the state of the Mac and its settings at once, and what is running a few seconds later. It goes on measuring while you look at another page. Its last result is there when you come back or open the window again, and is renewed while you read it.
- Optimize shows how busy the processor is, and says the same about it as the menu bar.
- Optimize names the part of macOS that works the hardest, also when the Mac is hot.
- Processes shows what each app uses half a second after you open it. When you come back, the list you left is there until then.
- Processes follows the Mac without holding up the window, keeps your place in the list, and uses less of the processor itself.
- Quit in Processes says that the app is quitting. Force Quit stays available meanwhile.
- Startup and History renew themselves when you come back to them or to Owl.
- Maintenance says how long a task has been running. A task still shows as running after you closed the window and opened it again, and Owl can quit during a disk check.

### Fixed
- A panel in the menu bar stayed open when you clicked its item again. It closes now, and a click on another figure turns the panel to that one.
- Optimize could leave out an app without a window that kept the processor busy, and say that nothing works hard.
- Optimize counted tools you run yourself, such as Python or a compiler, as work of macOS.
- Optimize called an app unused that you had used a moment ago, that was loading or saving something, or about which nothing was recorded.
- Optimize spoke of undoing the removal of a login item that it does not remove, and did not try again when the state of the battery could not be read.
- The check after an uninstall took very long for an app that contains many others.
- An app that was removed could stay in the list of the Uninstaller and in Updates, and choosing it showed an error.
- What you had selected or deselected for an app was lost when you chose another app, looked again, or changed something elsewhere. This also holds for Leftovers.
- Looking again threw away the result of an uninstall with its Undo, and what Updates had found.
- Apps installed or removed outside of Owl did not appear or disappear until you looked again.
- The Uninstaller left out what macOS remembers about an app when it said how many items there are, so the button could name more.
- Leftovers could go on saying that there are none after an app was removed.
- A removal on one page made Clean, Large Files, Duplicates and Projects forget their lists and what you had selected.
- Disk forgot which disk or folder to look at when you left it during the first scan, and missed files that changed while it was reading.
- Looking again in Duplicates forgot which copy you had chosen to keep.
- A duplicate is only removed when it and the copy that stays were both compared in the scan you see.
- Processes showed 0% for every app at first, and system processes only seconds later.
- Search in Processes was forgotten when you changed between Now, Today and 7 Days, and Today and 7 Days had no button to look again.
- Choosing Processes in the sidebar did not lead back from the page of an app.
- The top of Processes moved when you changed between Now, Today and 7 Days.
- Maintenance kept showing the last result of a task while it ran again.

## [1.4.0] - 2026-12-30

### Added
- Keep Awake, in the bottom row of every panel in the menu bar. One press keeps the Mac awake for as long as the last time; the arrow beside it chooses 30 minutes, one or two hours, or until you switch it off, and whether the display stays on. The button shows the time that is left. A cup in the menu bar shows that it is on. It ends by itself when the time is up or the battery is low.
- The panels show what was missing: the use of every single core and what every temperature sensor says, by the part of the Mac it is in, whether the fan turns and how fast, the use and temperature of the GPU, what the adapter gives, the health and temperature of the battery, reading and writing of each disk, the apps that use the GPU, the network and the most power, and connected devices. A disk can be ejected from its panel.
- Choose which groups a panel shows and drag them into your order.
- The figures in the menu bar can take half the room: with a small name above, without symbols, or as small levels. The temperature can stand beside the use of its chip. You drag them into your order.
- Choose between one colour, as everything else in the menu bar, and colors, which also show when the battery is low or memory is short.
- New figures: power, fan, battery time left, temperature of GPU and battery, reading and writing, battery of accessories, and connected devices.
- Updates looks for newer versions of more apps: those from the App Store, those built with Electron, and those you installed by hand, which are compared with Homebrew's list by name and bundle id. Owl opens the App Store or the website for them and replaces nothing. Apps that cannot be checked are listed with the reason.
- Skip one version of an app, or never check it.
- Clean lists older downloads of Homebrew on their own and selects them. The newest one of every package stays, and so does every package whose versions cannot be compared.
- When an open app keeps something from being cleaned, Clean offers to quit it and says how much more that frees. The app is asked to quit as from its own menu. If it stays open, everything else can still be cleaned and Owl does not offer it again.
- Clean regularly: every day or every week, while Owl is open, it moves what Clean selects by itself to the Trash. Off until you choose it, under Settings > General. Lists that need a look are never touched, no app is quit, and every time is in History, where it can be undone.
- An alert for the moment macOS runs short of memory, which is told again when it becomes critical, and one for a battery that is too hot.
- Report a Problem, in the Help menu, under Settings > Owl and wherever Owl itself failed. It opens the form on GitHub with the versions and the last messages of Owl filled in. You see all of it first and send it yourself; Owl sends nothing. The messages hold no names of apps and no paths, and stay on your Mac until then.
- Owl says so when macOS does not show it in the menu bar, and opens the place where that is changed.

### Changed
- Owl is now under the GNU General Public License, version 3 or later. Versions up to 1.3.0 stay under the MIT License.
- The panels in the menu bar are new. Every reading is a line with its name, a graph and the figure, all over the same last five minutes. Point at a moment and every figure shows what it was then. The name at the top leads to every other panel. The Overview page shows the same.
- Updates fetches Homebrew's whole list once and compares it on your Mac, so the server no longer learns which apps you have. The list is sent again only when it has changed.
- Before a check, Owl says what each server learns.
- Overview fits into the window: every card has its figure at the top, a graph, and a line of what matters most. A click anywhere on a card opens a page of its own with a large graph and everything else, down to every core and sensor.
- The alert for free space watches every disk that you can write to, and tells you again when almost nothing is left. Backup disks are left out.
- The alert for the temperature of the CPU waits for a minute, and says what the hottest sensor shows and which app works the most.
- `owl status` shows the hottest sensor beside the temperature of the CPU.
- A new owl: in glass before the moon as the icon of the app, and in the menu bar as a line of the same weight as the symbols beside it.
- A click on a figure in the menu bar opens its panel, also when all stand together. Beside them, everything opens as before.
- When you open a panel, its graphs already know the last minutes.
- Optimize is new. It says whether memory, heat, disk and battery are normal, or names what is wrong and what helps.
- What belongs to an open group of Optimize stands a step in from it, so that the two are easy to tell apart.
- Optimize lists what is running: what you use, what works for you, what is open without being used, and what still runs after its app was closed. You can hide or quit what you do not use, right there.
- Optimize suggests settings for the battery and the display, with what each one brings and costs, how it is set now, and a button that opens it in System Settings. Owl changes none of them.
- Optimize no longer lists trouble that is over, or apps only because they work hard.
- `owl optimize` shows the same. `--yes` only removes startup items whose program is gone.
- After an uninstall, each thing that is left says in one sentence what to do, with a button that opens Keychain Access, the right page of System Settings or Finder. What no app can check is one line, and no longer counts as something for you to do.
- For a keychain item that macOS does not let Owl delete, Owl names the entry and the account to look for.

### Fixed
- Clean no longer selects caches in which audio plug-ins, copy protection or Spotify may keep something they do not create again. They are listed with the reason.
- Data of installed audio plug-ins no longer shows up as left over from removed apps.
- Updates understands versions with a word in front, such as "Build 4205". When two versions are counted in different ways, Owl says that they cannot be compared instead of showing an update.
- Install Trace no longer lists an app after it was moved to the Trash. Undo brings its record back.

## [1.3.0] - 2026-12-29

### Added
- For MacBook Pro with Touch Bar: Maintenance > Touch Bar keeps the bar at a brightness you choose. It is then lit or off, and never dimmed. You choose after how many seconds it switches off, and how. This is off until you switch it on.
- The same panel lights a Touch Bar that is black or stuck, and can restart the parts of macOS that run it.
- Processes and `owl usage` say when nothing was recorded, and why.
- When Owl ended unexpectedly, it says so the next time you open it, with what is known about it.
- After an uninstall, everything Owl was not sure about is listed with the reason, how to delete it yourself, and a button that shows it in Finder.
- Uninstall lists keychain items whose account is named after the app. They are never selected for you, and `--keychain` leaves them.

### Fixed
- Uninstall no longer takes what Install Trace recorded for an app when it lies in the folder of another installed app, or when that app was seen writing it too.
- Uninstall no longer lists files of other apps that an earlier version had recorded for an app that was installed before them.
- When only part of a hidden folder surely belongs to an app, that part is selected and the rest is listed next to it, even if another app uses the folder too.
- Two apps that are uninstalled together no longer hold back a folder that only they used.
- When one of several apps stays after all, because you excluded it, took its tick away or it could not be removed, everything it uses stays too. The preview, the question and the report say so.
- While a second copy of an app is installed, what was recorded for the app stays.
- What Homebrew lists for an app stays when it has the name of another installed app, and so does a recorded file with such a name.
- An app you moved or renamed keeps what it was seen writing.
- A folder with the app's name is selected when the app was seen writing in it, and no longer held back only because another app was installed at the same time.
- Names with accents are recognised however they are written.
- An app's name in your own language counts too, so folders named like that are listed.
- When no other app of a developer is installed, the rest of the developer's folder is listed, but never selected.
- Files in a shared folder that surely belong to an app are selected when that app is uninstalled together with others.
- Undo puts back lines that were removed from a shell profile such as `.zshrc`. It always refused before.
- A line of a shell profile that other things need too, or that is part of a longer command, is listed on its own and never selected for you. It stays when another installed app uses it. All lines are shown, not only the last.
- Files and folders whose name begins with the app's name, such as `Orbit.log`, `orbit-cache` or `.orbitrc`, are listed. Select all and `--all` leave them, and everything else that only a guess ties to the app. You choose those one by one.
- An app named like a folder that every app uses, such as `~/.local`, no longer puts the rest of that folder in the list.
- Crash reports of other programs are no longer listed because of their time.
- After several apps are uninstalled together, a line that is in a shell profile twice goes as well.
- When one of several apps could not be removed, Owl no longer advises deleting files that app may need. `owl uninstall` then always ends with exit code 1.
- In Vietnamese, the reasons why something stays are translated completely.
- In Vietnamese, the task for the Spotlight index in Maintenance and the power a battery gives are translated.
- When macOS does not let Owl look into a folder, Owl says so, says what helps, and no longer calls the uninstall complete.
- After an uninstall, Owl no longer says that something was created again when it had stayed or was new, and says how to delete what you kept.
- Clean takes Xcode's build data, Cargo's checkouts and pre-commit's hooks also when Git repositories those tools fetched are in there. A repository anywhere else still stays.
- Clean finds the caches that newer Chromium browsers and Electron apps call `Cache.noindex` and `Code Cache.noindex`.
- Clean no longer selects the caches of Poetry and R by itself, because projects run with the packages in them.
- Select all and `--all` leave backups of an iPhone or iPad. You choose those one by one.
- Install Trace takes far less of the processor while many files change, such as when a project is built.
- An app from an installer package with many files shows what belongs to it much sooner.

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

[1.4.3]: https://github.com/minhtrii31/owl/releases/tag/v1.4.3
[1.4.2]: https://github.com/minhtrii31/owl/releases/tag/v1.4.2
[1.4.1]: https://github.com/minhtrii31/owl/releases/tag/v1.4.1
[1.4.0]: https://github.com/minhtrii31/owl/releases/tag/v1.4.0
[1.3.0]: https://github.com/minhtrii31/owl/releases/tag/v1.3.0
[1.2.0]: https://github.com/minhtrii31/owl/releases/tag/v1.2.0
[1.1.3]: https://github.com/minhtrii31/owl/releases/tag/v1.1.3
