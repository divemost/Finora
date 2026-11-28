# Finora

A simple, local-first budget app for Windows, macOS and Linux, with an optional AI assistant. Your data stays on your computer, encrypted and locked to your computer and login. Finora is written in Rust with the Slint UI toolkit.

## Build, run, test

Everything is in `rust/` (Rust 1.97, see `rust/Cargo.toml`). On Linux the build needs `libfontconfig1-dev`, and the app needs `libfontconfig1` at run time.

```sh
cd rust
cargo build --release --locked -p finora
cargo run --release -p finora -- --data-dir DIR   # DIR: where your data lives (default <appdata>/Finora, or FINORA_DATA_DIR)
cargo test --locked -p finora -p kb-service -p kb-session -p kb-i18n -p kb-rules -p kb-ui
```

More options, screenshots and checks: [rust/apps/finora/README.md](rust/apps/finora/README.md).

## Licence

GPL-3.0-only, see [LICENSE](LICENSE). Copyright (C) divemost.
