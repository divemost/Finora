# Finora: the native app

The native Finora app (plan: `docs/rust-port-plan.md`, sections 5 and 10): Lock, Setup (skeleton), the
loading view and the Overview inside the app shell, built from the `kb-ui` design system, wired through the `AppService` trait
of `kb-service` so that they run on fixtures now and on `kb-core` / `kb-session` later. Slint 1.19, software renderer.

## Run

```sh
cargo run --release -p finora -- --data-dir DIR     # the real service: Setup on an empty folder, Lock when an account exists
cargo run --release -p finora                       # the real service when the data folder exists and the OS can seal it (else a message), else the fixtures
cargo run --release -p finora -- --service fixture  # fixture service, Lock screen; password: correct horse battery 12
cargo run --release -p finora -- --state unlocked   # straight to the Overview (an empty book opens on Get started instead)
cargo run --release -p finora -- --state setup      # the Setup screen
cargo run --release -p finora --features dev-start -- --mode device --fake-device   # the "Unlock with Windows Hello" button (answers "verified" without the OS)
cargo run --release -p finora -- --service core-temp --state unlocked   # kb-core on a seeded temporary database
```

Options: `--theme light|dark|system`, `--lang en|nl|fr|de|es|es-419|pt-PT|pt-BR`, `--scale N`, `--today YYYY-MM-DD`,
`--slow-steps MS` (pause between the simulated loading steps, to see the loading view), `--data-dir DIR` (real service: the data
folder, or `FINORA_DATA_DIR`; default `<appdata>/Finora` (`%APPDATA%\Finora`, `~/Library/Application Support/Finora`,
`$XDG_CONFIG_HOME/Finora` or `~/.config/Finora`), opened by default only when it exists and the OS key store can seal its account file, else the app says so and stops; the folder is created private (0700 on Unix); with no
home/config folder known the app says so and stops, it never falls back to a temporary folder; fixtures: prefs only, default `<config>/finora-dev`), `--log FILE`, `--exit-after-ms N`, `--exit-after-first-frame` and
`--inset PX` (room for window controls drawn into the top bar; 12 by default).
Development flags, only in a build with the cargo feature `dev-start` (off by default, so not in release builds, which exit 2 with a message when given one (`tests/dev_flags.rs`); the CI build and
`tools/startup-test-core.sh` use it): `--fake-device`, and `--demo-setup` (creates or unlocks the account with the password of
`FINORA_DEMO_PASSWORD`, which is removed from the environment at once and held in a wiped-on-drop value).
A build for distribution sets `FINORA_DIST=1`: `build.rs` then fails when `dev-start` is on, so a build that fakes Windows Hello / Touch ID can't be shipped.
`prefs.json` is written by the service only (`kb_service::update_prefs_key`; the app reads it for the first frame): a file that
can't be read is moved to `prefs.json.bad`, not overwritten; writes go through a new 0600 temporary file and only happen when a value changed.
`lastAuth` also keeps the count of wrong tries, so that the throttle holds before a sealed account file is opened.
`startup.log` is written in the `logs` folder of the data folder (previous run: `startup.prev.log`; `--log FILE` writes just that file) with the milestones of plan section 5. `logs/app.log` (and `app.1.log`, rotated at 512 KB) is the app log, see `src/applog.rs`: JSON lines with the public code of every failed operation and a redacted message, nothing else, nothing sent anywhere.

## Screenshots and checks

```sh
finora shot overview light out.png --today 2026-11-15           # 1440x900 at scale 2
finora shot lock-password|lock-device|lock-error|lock-busy|setup|setup-password|setup-recovery|setup-twofactor|loading|overview|overview-start|overview-start-narrow|accounts|accounts-form|import|transactions|budgets|recurring|goals|year|assistant|welcome|security|settings-general|settings-data|settings-assistant|settings-about light|dark out.png
# accounts-form: `--row N` edits the Nth account of accounts.list (0 based), without it a new account; `--intro` adds the "Transactions belong to an account" line
# overview-start / overview-start-narrow (780 px wide): Get started on a seeded temporary database (the core, set by the screen itself)
tools/a11y-dump.sh target/release/finora   [--state unlocked]    # AT-SPI tree (PYATSPI_PYTHON=/usr/bin/python3.12 where gi is for 3.12)
tools/startup-test.sh target/release/finora                       # CI: window opens, milestones logged, clean exit
tools/startup-test-core.sh target/release/finora                  # CI: real service, account created in a temp folder, unlocked first frame logged
tools/a11y-flow.sh target/release/finora                          # drives Setup, Lock, Security and the page stubs through AT-SPI (PYATSPI_PYTHON as above)
node tools/gen-fixtures.mjs <data.mjs>             # fixtures/household.json from scripts/screenshots/data.mjs of the release branch
```

Harness screenshots are ignored tests that write PNGs only when their folder variable is set (`<name>-<theme>-<lang>.png`). Run one
module's test, e.g. `P7_SHOTS=DIR P7_THEME=light P7_LANG=en cargo test -p finora pages::start::tests::screenshots -- --ignored`
(under `xvfb-run -a` without a display). Variables and what they write:

- `P1_SHOTS`: transactions. `P3_SHOTS`: budgets. `P5_SHOTS`: goals, recurring (Fixed costs). `P8_SHOTS`: assistant.
- `P4_SHOTS`: import (`pages::import::tests::screenshots`, and `ready_screenshot` for the "Your overview is ready" card).
- `P6_SHOTS`: accounts (`pages::accounts::tests::screenshots`: accounts, accounts-value, accounts-balance, accounts-delete, accounts-form), and year.
- `P7_SHOTS`: Get started (`pages::start::tests::screenshots`: overview-start, overview-start-narrow, overview-start-account,
  overview-start-account-narrow, overview-start-added, overview-accounts, overview-ready-toast, overview-tip), and the Settings sections
  (`pages::settings::transfer::tests::screenshots`).

## Layout

| Path | What |
|---|---|
| `ui/` | `app.slint` (window), `state.slint` (the globals Rust talks to), `auth.slint` (Lock, Setup, loading), `shell.slint` (sidebar, top bar with Import and Assistant), `overview.slint` (Overview and Suggestions), `overview/start.slint` (Get started, shown instead of the Overview while the book has no data), `parts.slint` |
| `src/app.rs` | the controller: service calls on worker threads, results on the UI thread; unlock, throttle countdown, 180 ms / 300 ms loading gate, lock |
| `src/view.rs` | what the Overview asks the core for and how it reaches the screen (texts from `kb-i18n`, money from `format.rs`) |
| `src/loading.rs` | real progress shares per step and the loading gate rules (tested) |
| `src/prefs.rs` | prefs.json as far as the first frame needs it: theme, language, `lastAuth` cache |
| `src/pages/` | one file per page (`wire`, `show`, `on_data_changed`), settings sections in `pages/settings/` (every section is real except Data -> Sync, which is a stub; `welcome.rs` is a stub); `pages/accounts.rs` + `pages/accounts/` is the Accounts page (sidebar, replaces Net worth), `pages/accounts/form.rs` the account dialog shared by Accounts, Import, Transactions and Get started; `pages/start.rs` Get started (which screen the Overview shows, and its actions); `src/setup_rules.rs`: the recovery-key and 2FA rules of `setup-rules.ts` |
| `ui/panels.slint`, `ui/page.slint`, `ui/pages.slint`, `ui/pages/` | recovery key and 2FA panels (shared by Setup and Security), shared page parts and stubs, the Settings page with its tabs, one file (with its own global) per page and section |
| `src/applog.rs` | the app log (`logs/app.log`) |
| `src/log.rs`, `src/device.rs` | startup.log and the Hello / Touch ID prompt, moved here from the UI spike |
| `src/titlebar.rs` | Windows 11 title bar colour (DWM), system theme detection |
| `fixtures/pages/<page>.json` | the answers each page reads, written by `tools/gen-fixtures.mjs` next to household.json (not loaded yet) |
| `fixtures/household.json` | the invented household of the release screenshots (accounts, month summaries, budgets, tips) |

## Get started and the first import

An Overview of a book with no data shows Get started instead: no transaction, and no checked bank balance, on any account (archived
accounts count). Its cards: import (the Import page; with no active account the shared account form asks for one first), add by hand
(the transaction dialog) and restore a backup. The assistant link appears only when the assistant is enabled.

After the first import into an empty book, the Import page shows "Your overview is ready" with "Show my overview" (the Overview, on
the month of the newest transaction). The Overview then shows a one-time tip until it is closed (`firstTipDone` in prefs.json; a
missing value hides it). The first transaction added by hand shows an action toast "Your overview is ready" with "Show".

## Not ported yet / stubbed

- Placeholders left: Settings -> Data -> Sync (text only), and the Welcome / Tour screen (`welcome.rs`, no start path leads to it).
  The Overview's "Get tips" and tip feedback ("Not useful" / "Hide") have no operation yet and show a toast naming it.
- Real now (`--service core`): accounts and login through `kb-session` (setup, unlock, lock, throttle, 2FA, recovery key, change of password,
  erase), the database opens on unlock and closes on lock, auto-lock (idle minutes of the preferences) and the Overview on real ops. Setup: password with
  meter, passwordless, recovery key with the typed confirmation, 2FA step with QR, import option disabled ("not available yet"). Settings -> Security is
  minimal (password, passwordless, new recovery key, 2FA). Accounts is a sidebar page of its own (it replaces Net worth); Settings has the tabs general, security, data, assistant and about.
- OS seal: the real service uses `kb_oseal::select_os_seal_for` (DPAPI, Keychain wrap key, Secret Service).
  Without a key store (Linux, no Secret Service) `account.json` is `seal: 'none'` and passwordless is refused. Tests use fake `OsSeal` / `DeviceAuth`; the
  real OS calls are not run by the app tests (`kb-oseal/tests/real_os.rs` does that where a keyring exists).
- Stubbed: lock on system lock/suspend and the OS idle time (`OsEvents` stub, TODO:
  real implementations per OS; the timer counts service calls and navigation), default categories
  are not localised after setup, no clipboard copy of the recovery key, no "choose a new password" screen after a recovery unlock, migrations are reported as one step.
- The fixture service (`--service fixture`, screenshots) still simulates login.
- The window is shown with `show()`: Slint 1.19's software renderer has no first-paint hook, so "first frame" is the first
  timer tick after `show()` (an upper bound), as in the spike. The window is not created hidden.
- Month names are English in all languages. The Tour is not built (the Welcome screen is a stub, see above).
- macOS keeps the standard title bar (a transparent one needs winit window attributes behind an unstable Slint feature).
- Account numbers show only while the eye on an account row is held (and are masked in the accessibility tree); the
  renderer shows none there.
- The Overview's three-step checklist ("Get started" steps) is not ported (the Get started screen replaces it on an empty book); the
  Overview's Accounts card has an "All accounts" button instead.

## Linux: fontconfig

The app embeds its fonts, but Slint 1.19 always pulls in `fontique` (shared font collection), which links `libfontconfig` on
Linux; no Slint feature switches that off (only `fontconfig-dlopen` on `i-slint-common`, which Slint does not expose). So building
needs `libfontconfig1-dev` and the binary needs `libfontconfig1` at run time (see the `Linux packages` step in the workflows).

## Needs Windows or macOS to confirm

Windows Hello and Touch ID prompts, the DWM title bar colours, Narrator / VoiceOver, IME and dead keys in the fields, fonts under
DirectWrite / CoreText, the system theme detection, and the build of `titlebar.rs` and `device.rs` themselves (written without a
compiler for those targets; `.github/workflows/rust-app.yml` is their first build).
