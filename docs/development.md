# Development

You need macOS 27, Apple silicon and the Command Line Tools (`xcode-select --install`), not Xcode.

```sh
scripts/package.sh         # makes dist/build.noindex/Owl.app
. ./env.sh                 # use the Rust in this folder
cargo test
cargo clippy --all-targets -- -D warnings
```

The first run downloads Rust into `.toolchain`. Everything stays in this folder: no Homebrew, no changes to your shell.

The Vietnamese text is in `src/vi.txt`, one line per text. `cargo test` fails when something the window says has no translation.
