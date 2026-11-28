# kb-oseal

The operating system seal around `account.json` for the native app: real `kb_session::seal::OsSeal` implementations per OS
for Windows (DPAPI), macOS (Keychain) and Linux (Secret Service). Plan: `docs/rust-port-plan.md`
sections 4 and 10.

| OS | Seal | Blob | Key |
|---|---|---|---|
| Windows | `DpapiSeal<SystemDpapi>` (`CryptProtectData`, user scope, no UI, entropy `finora:oseal:dpapi:v1`) | `KBD1 \|\| DPAPI blob` | the user's DPAPI master key |
| macOS | `WrapKeySeal<MacKeychain>` | `KBK1 \|\| iv(12) \|\| ct \|\| tag(16)`, AES-256-GCM, AAD `finora:oseal:wrap:v1` | random 32 bytes in Keychain item `Finora Wrap Key` / `Finora` |
| Linux | `WrapKeySeal<SecretService>` (`oo7`, blocking, async-io runtime) | as macOS | Secret Service item `service=Finora`, `account=wrap-key` |
| Linux, no keyring | the same `WrapKeySeal`, `available() == false` (asked again later) | | account.json is `seal:'none'`, which kb-session allows for password accounts only |

- **The app calls `select_os_seal_for(data_dir)`** and passes the result to `kb_session::Config::new`; `select_os_seal()` is the
  same without the stale-key check. Native seals write `seal:'os-native'` (`OsSeal::seal_value`);
  (on-disk table: `kb-session/README.md`). `FileSeal` stays in kb-session (tests only).
- Wrap key: created only when absent, never replaced (Keychain `SecItemAdd`; Secret Service creates, then the oldest item wins and a
  loser deletes only its own; in-process mutex). When the data folder has no native account (nor an erased copy), the first
  `seal` deletes a wrap key already in the store and makes a fresh one (`WrapKeySeal::replacing_stale_key`). A damaged account.json
  counts as native: the key is kept. `usable()` never prompts (a locked keyring is still "usable") and a "no" is not remembered.
- OS calls are behind `DpapiApi` and `SecretStore`; unit tests use fakes, so they run on any OS.
- `account`: `holds_native_account(data_dir)`, whether the folder (or an erased copy) may hold an account that only the native wrap key opens.
- Blocking calls: use them from the worker thread that owns the session. Secrets are `Zeroizing`; nothing prints them.

`tests/real_os.rs` runs the real OS calls on the matching OS (not `#[ignore]`d). Windows needs nothing. macOS uses its own
Keychain service name and skips with a message when the login keychain is locked. Linux tests the no-keyring answer; with a Secret Service running it also tests create-if-absent and stale-key replacement on its own item
(`account=wrap-key-test-...`). Keystore tests skip with a message when no keyring is reachable.

Not verified without the real OS: see the "kb-oseal" block in section 10 of the plan.
