# Contributing to Owl

Thank you for helping. Issues and pull requests are welcome in English or Vietnamese.

## Reporting a problem

**Help > Report a Problem…** in Owl opens the form with the versions and Owl's last messages filled in. You can also fill in the [form](https://github.com/minhtrii31/owl/issues/new/choose) yourself. The output of the matching `owl` command helps a lot. Read it before you post it, since it can name your apps and folders.

If Owl removed or offered to remove something it should not have, say so in the title. Report security problems [privately](SECURITY.md).

## Changing something

[Development](docs/development.md) says how to build and test Owl.

- Keep a pull request to one change, and say why it is needed.
- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` have to pass.
- A change to what Owl may remove needs a test that shows what stays.
- If you do not speak Vietnamese, say so and we will help with the translation.
- Leave `dist/` alone.
- What you contribute is under the license of Owl, the GPL version 3 or later.
