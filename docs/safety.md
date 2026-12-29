# How Owl keeps your files safe

- **You see it first.** Owl shows what it would remove and why, and starts only when you say so. If you switch on regular cleaning, it takes only what Clean selects by itself, moves it to the Trash and tells you.
- **When in doubt, it keeps the file.** Files of macOS, other users, passwords, cloud folders, photo libraries and Git data are off limits.
- **You can go back.** Removed files go to the Trash, and History puts them back. Erasing for good, resetting privacy permissions and deleting keychain items cannot be undone, and Owl says so before.
- **It asks for your password only when it has to,** through macOS, for one operation. Nothing that runs as root is installed.
- **Updates are signed.** Owl installs only new versions that come from its author.
- **It tells you what is left.** What Owl could not remove or check, it names in the report.

## Permissions

Owl works without any permission, but macOS then hides some places from it, and Owl tells you where it could not look.

To let it check everything, open System Settings > Privacy & Security > Full Disk Access and add Owl. For the command line the permission belongs to your terminal app. From version 1.1.2 on, the permission outlasts updates. When you come from an older version, or build Owl yourself, remove Owl from the list and add it again: switching it off and on is not enough.

macOS may also ask about App Management when Owl removes another app, and about notifications when you switch on the first alert or regular cleaning.

## Uninstalling Owl

Choose **Uninstall Owl…** in Settings > Owl, or run `owl self-uninstall --yes` (add `--erase` when something could still be undone). Owl then removes itself with everything it keeps, and says what is left. Files that are already in the Trash stay there, but Owl can no longer put them back, so it warns you first.
