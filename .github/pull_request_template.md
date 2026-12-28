## What changes, and why

## How it was checked

- [ ] `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` pass
- [ ] Nothing new is removed without passing `src/safety.rs`, or a test shows what stays
- [ ] New text in the window has a line in `src/vi.txt`
