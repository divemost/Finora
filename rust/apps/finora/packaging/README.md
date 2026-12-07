# Packaging notes: icons and the application id

Icons come from `assets/icons` (the Finora F of the brand kit, copied unchanged).

| Platform | What carries the icon | Where it is wired |
|---|---|---|
| Window and taskbar (all) | `icon-256.png` | `icon:` of the `App` window in `ui/app.slint` |
| Windows executable | `finora.ico` (all 7 sizes) and the version information (product name Finora) | `build.rs` writes `finora.res` with `winres.rs` and passes it to the linker; no resource compiler needed |
| Linux | `finora.desktop` (`Icon=finora`, `StartupWMClass=finora`) and `icon-NNN.png` as `hicolor/NNNxNNN/apps/finora.png` | the Stage step of `.github/workflows/rust-app.yml` puts them under `share/` of the staged folder; `main.rs` sets the application id `finora` (`slint::set_xdg_app_id`), which Wayland and X11 match with the desktop file |
| macOS | `finora.icns` | **No `.app` is built yet.** The bundle needs `Contents/Resources/finora.icns`, `CFBundleIconFile` = `finora` and `CFBundleIdentifier`. The port plan (`docs/rust-port-plan.md`, section 10) keeps the Electron id `app.kasboek` so that the updater and the data keep working; decide before the first bundle whether it becomes `app.finora`. |
