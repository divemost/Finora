# Signed releases: keys, rotation and checking by hand

Every release carries a signed manifest. The app and its update helper install only files whose SHA-256 and size come from a manifest that verifies against the public keys built into them. GitHub's own file hashes and `SHA256SUMS.txt` are not believed by the app (whoever can upload release files controls both); `SHA256SUMS.txt` stays for people who check by hand.

## What a release contains

| File | What it is |
|---|---|
| `finora-update.txt` | the manifest: the product, the version, and the name, size and SHA-256 of every installer |
| `finora-update.txt.minisig` | its signature (minisign file format, legacy `Ed` algorithm: Ed25519 over the raw manifest) |
| `SHA256SUMS.txt` | for checking by hand; the app ignores it |
| the installers | the files the manifest lists |

The manifest is plain ASCII with LF line endings, at most 64 KiB:

```
finora-update 1
version 0.31.0
file <64 lowercase hex> <size, 1..=512 MiB> <name>
```

The app refuses an update unless the signature verifies, the manifest's version is the release tag without its `v` and is newer than the running version, and the installer it picked is listed. A failure ends the check with an error (UPD-033 no manifest or signature, UPD-034 the signature or the manifest is not valid, UPD-035 the manifest is not about this release); no update is offered. The Windows helper checks the same manifest again, with its own copy of the keys, before it installs anything.

## The keys

- Two Ed25519 key pairs, each with a random 8-byte key id: the **primary** (its private half is the GitHub secret) and the **backup** (offline only, never on GitHub, used for emergency rotation).
- The public halves are the two lines of `tools/finora-mcp/updsig/keys.txt` (primary first). The Go helper embeds that file and the Rust app includes it, so they cannot drift apart. Tests in both languages fail if it holds anything but exactly the two production keys below (their lines and ids are pinned in the tests; changing them is a rotation) or if it holds the TEST-ONLY key of `tools/finora-mcp/updsig/testdata/`, and a build with `FINORA_DIST=1` fails unless it holds exactly 2.
- Status: the production keys are in `keys.txt`. Primary key id `B414176A73D86C19`, backup key id `6889916C8D3EC347` (as `finora-sign keygen` prints them). The owner generated both on their own server; the repository only ever saw the public lines.
- With an empty key list every update check ends in UPD-034 ("no trusted key"); the tests cover that case with an injected list.
- `finora-sign sign` refuses a private key whose public key is not in `keys.txt`, so a wrong secret fails before anything is published.

## Owner checklist (once)

1. On your own machine (Linux or macOS: on Windows the file mode 0600 is not applied, so protect the file yourself), run `mkdir -m 700 ~/finora-keys`, then `go run ./cmd/finora-sign keygen -out ~/finora-keys/primary.key` and again with `-out ~/finora-keys/backup.key` (from `tools/finora-mcp`). Write the keys OUTSIDE the work tree. (`*.key` is git-ignored and a test fails if a tracked file looks like a private key, but that is the second line of defence.) Each writes a private key file (mode 0600) and a `.pub` file, and prints the key id and the public key line (`RW...`).
2. Back up both private key files offline: a password manager entry, plus a USB stick or a paper copy. Write down both key ids. Then `shred -u ~/finora-keys/*.key` on the machine. Never put a private key in the repository, a chat or an issue.
3. Put the two public key lines (primary first, then backup) into `tools/finora-mcp/updsig/keys.txt` after the comments, in one commit (the agents never need a private key). `go test ./...` in `tools/finora-mcp` and `cargo test -p kb-update` must pass.
4. GitHub, Finora repository, Settings, Environments: create `release`, add yourself as required reviewer, allow deployments from tags `v*` only. Add the secret `FINORA_UPDATE_SIGNING_KEY` to that environment, with the content of `primary.key` only (not the backup).
5. Add a tag ruleset for `v*` (admins only). Require approval for workflows from fork pull requests. Set the default `GITHUB_TOKEN` permission to read-only.
6. Do the same for Kasboek with a separate key pair (`KASBOEK_UPDATE_SIGNING_KEY`, its own `release` environment); a shared key would let a leak from either repository sign for both.
7. Once a year, check that the offline backups can still be read.

## Releasing

Before publishing, check the release also against the keys of the previous `v*` tag, because that is what the installed apps trust: `finora-sign verify -manifest finora-update.txt -sig finora-update.txt.minisig -dir . -pub <(git show <previous tag>:tools/finora-mcp/updsig/keys.txt)`. `-pub` takes a file with any number of key lines and the signature must verify with one of them. A release that passes CI but fails this check would be refused by every install.

The release workflow (see `CLAUDE.md`, section Releases) builds without secrets, signs in a separate job that holds the key but has no write token, verifies every file against the built-in keys, and only then publishes from a third job that has the write token but no key. Never publish a release without the manifest and its signature.

## Rotation and revocation

There is no online revocation.

Every rotation changes, in the same commit: `keys.txt` (the lines and the id comments at its top), the pinned constants in `tools/finora-mcp/updsig/keys_test.go` and `rust/crates/kb-update/src/signature.rs` (test module), and the status line under "The keys" above. Otherwise CI fails, on purpose.

An install accepts an update only if it is signed with a key in the `keys.txt` the install already has. So a release must be signed with a key of the **previous** release's `keys.txt`, whatever its own `keys.txt` says.

- **Planned rotation (nothing is compromised):** sign the release with the primary while it ships `keys.txt` `[new primary, backup]`; the following releases are signed with the new primary. Do the same for the backup (`[primary, new backup]`).
- **Primary lost or compromised:** put the backup into the secret `FINORA_UPDATE_SIGNING_KEY`, make a new backup pair, and ship a release signed with the old backup whose `keys.txt` is `[old backup, new backup]` (the old backup is now the primary). Installs that have not taken that update still trust the old primary, so ship fast. Then delete or replace the old secret on GitHub, and review the Actions history (runs of the `release` environment, workflow changes, who approved) for how it leaked.
- **Backup lost or suspected:** generate a new pair, ship a release whose `keys.txt` is `[primary, new backup]`.
- **Both lost:** nothing can sign for existing installs; people must reinstall by hand from the releases page.

## Checking a release by hand

With `finora-sign` (from `tools/finora-mcp`, built or `go run ./cmd/finora-sign`), in a folder with all release files, using the public keys of this repository:

```
finora-sign verify -manifest finora-update.txt -sig finora-update.txt.minisig -dir .
```

`SHA256SUMS.txt` is not signed: the app does not use it and you should not trust it. Check files against the signed manifest only. It prints `ok` only if the signature verifies against `keys.txt` as built into that `finora-sign`, and every file the manifest lists is there with the listed size and SHA-256. For another key list, pass `-pub <file>` with the public key lines.

With stock `minisign` (the signature is in the legacy format it still reads), put the primary public key line in `finora.pub` (a file with the line `untrusted comment: finora` and then the `RW...` line) and run:

```
minisign -V -p finora.pub -m finora-update.txt -x finora-update.txt.minisig
awk '$1=="file"{print $2"  "$4}' finora-update.txt | sha256sum -c
```

Compare the key id it prints with the one you wrote down. The second command checks the files against the hashes of the manifest that was just verified; do not use `SHA256SUMS.txt` for this, since anyone who can upload release files can change it. A hash check alone proves nothing about who made the files; only the signature does.

## Limits

This is not Authenticode or notarization: SmartScreen and Gatekeeper warnings stay. CI signing defeats swapped release files, leaked tokens with `contents: write` and other compromised workflows. It does not defeat a compromised owner account or a malicious build dependency, which produce signed bad releases. An attacker who withholds updates cannot be detected. Signing offline by the owner would be a stronger option later: same format, no change in the app.
