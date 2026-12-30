# Command line

The app and the command line are one program with one engine.

```sh
alias owl="/Applications/Owl.app/Contents/MacOS/owl"
owl help
```

## The basics

| Command | What it does |
| --- | --- |
| `owl apps` | Lists installed apps |
| `owl uninstall <app>` | Shows everything that belongs to an app |
| `owl uninstall <app> --yes` | Removes it. It can be undone |
| `owl reset <app>` | Clears an app's data but keeps the app |
| `owl leftovers` | Data of apps that are no longer installed |
| `owl clean [group]` | Caches, logs, old installers, Trash and more |
| `owl projects [folder]` | Build output that can be made again |
| `owl disk [folder]` | What takes up space. Also `large`, `duplicates`, `search`, `volumes` |
| `owl optimize` | How this Mac is, what is running, and settings that save energy. `--yes` only removes startup items whose program is gone |
| `owl status`, `owl processes` | Readings of this Mac |
| `owl usage` | What each app uses, and in which state |
| `owl startup`, `owl maintenance` | Login items, and maintenance that still has an effect |
| `owl updates` | Which apps could be checked, and where. `check` contacts those servers, `skip` leaves out an app or one version, `unskip` brings it back |
| `owl history`, `owl undo` | What Owl did, and putting it back |
| `owl settings`, `owl exclude` | Settings, such as `owl settings clean.every weekly`, and what Owl must never touch |
| `owl self-update` | Looks for a newer Owl. `--yes` installs it |

`owl help` lists every command and option.

## Nothing happens by accident

Commands that remove something only show what they would do until you add `--yes`. Deleting for good also needs `--erase`. This includes `owl maintenance snapshots|icons`, and `owl self-uninstall` when a vault or undoable history exists.

Viewing never recovers history automatically. Use `owl history recover --yes` to reconcile interrupted operations.

## What each app uses

While Owl is open, it records what every app uses, in which state, and what the Mac was doing meanwhile. It stays on this Mac, takes at most 20 MB and is on until you switch it off.

```sh
owl usage                              # every app of today, the most impact first
owl usage <app>                        # one app, state by state
owl usage <app> --run last             # only its latest run
owl usage <app> --compare              # the newest build against the one before
owl usage --path <folder>              # programs, builds and compiling from a folder
owl usage --since 30m                  # or 6h, 2d, 2027-01-15; --days <n> for whole days
owl usage --all                        # with the whole Mac and its hot periods
owl usage delete --yes                 # delete everything recorded
owl settings usage off                 # stop recording, or on
```

- A **state** says what was the case at the same time, such as in front, in the background, display off or on battery. It does not say what caused the use.
- CPU is percent of one core. The peak is the highest use over a second or two.
- Energy covers the processor only, not the display, graphics, storage or network.
- The impact is the highest of processor, graphics, energy and disk use. `impact_factors` shows what it is based on.
- Other users' and many system processes only tell their CPU time. Such apps have `partial: true`.
- Times when nothing was recorded are listed under `Not recorded`, with the reason: Owl was not open, ended unexpectedly or stopped responding, the Mac was asleep, or recording was off. With `--json` they are in `gaps`.
- If an app was not recorded yet, you get the counters since it was started, `source` is `since_start`, and `live_sample` is what it uses right now.

### For programs that test an app

A finished run can be read within two seconds:

```sh
./my-app; owl usage my-app --run last --json
```

An app can name what it is doing. Until the mark ends, its use is also counted under that name:

```sh
owl usage mark --pid <pid> exporting
owl usage mark --pid <pid> --end
```

With `--json`, `schema_version` is 1 and the names of fields carry the unit, such as `cpu_percent_of_core`, `energy_mj`, `memory_peak_bytes` or `duration_secs`. Every group of figures says how long it was measured and from how many samples. What is not known is `null`, never 0; with `--since`, less is known than for whole days. `ongoing` says whether a run still went on when Owl last looked. One app does not bring along others; the whole Mac is only there with `--all`.

## In scripts

`--json` gives machine-readable output.

| Exit code | Meaning |
| --- | --- |
| 0 | Done, or a preview was shown |
| 1 | Something failed, or part of it |
| 2 | The command was not understood |
| 3 | Removed, but something is left or could not be checked |
| 4 | Not allowed: password not entered, or permission missing |
| 5 | Nothing matches |

The command line is in English. The app speaks English and Vietnamese.
