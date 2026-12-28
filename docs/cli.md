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
| `owl optimize` | What slows this Mac down, and what helps |
| `owl status`, `owl processes` | Readings of this Mac |
| `owl startup`, `owl maintenance` | Login items, and maintenance that still has an effect |
| `owl updates` | Which apps could be checked, and where. `check` contacts those servers |
| `owl history`, `owl undo` | What Owl did, and putting it back |
| `owl settings`, `owl exclude` | Settings, and what Owl must never touch |
| `owl self-update` | Looks for a newer Owl. `--yes` installs it |

`owl help` lists every command and option.

## Nothing happens by accident

Commands that remove something only show what they would do until you add `--yes`. Deleting for good also needs `--erase`. This includes `owl maintenance snapshots|icons`, and `owl self-uninstall` when a vault or undoable history exists.

Viewing never recovers history automatically. Use `owl history recover --yes` to reconcile interrupted operations.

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
