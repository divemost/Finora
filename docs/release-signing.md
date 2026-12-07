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

The owner makes a release; agents prepare the commit and never push a tag.

1. Bump the version in `rust/apps/finora/Cargo.toml` (and the workspace), write the release notes, merge to `main` through a pull request. Finora's first release is `0.1.0`.
2. Push an annotated tag on that `main` commit (first-parent history of `main`, not a commit inside a merged pull request branch), with the release notes as its message (the subject line, a blank line, the body): `git tag -a v0.1.0 -m "<notes>"` and `git push origin v0.1.0`. **Never `git push --tags`**: a local clone may hold Kasboek's tags (v0.12.0 and others), which must not reach this repository; push the one tag by name. The tag ruleset lets only the owner push tags. The tag is the only trigger of `.github/workflows/release.yml`; the workflow never creates a tag. A release is refused if a higher `v*` tag exists (no patch releases of an older line; ship from the newest line), if the tag is older than `v0.1.0`, or if the previous tag is not an ancestor of the tagged commit.
3. The jobs `notices` and `build` run without any secret. When the `sign` job is waiting, GitHub asks the owner to approve the deployment to the environment `release`. **What the owner approves:** that this tag is the commit they meant (its `build` job is green: Go and `kb-update` tests, six archives) and that the workflow file at the tag is the one reviewed in a pull request. Approving releases the secret `FINORA_UPDATE_SIGNING_KEY` to exactly one step of that job. Reject the deployment if anything looks wrong.
4. `sign`, `verify` and `publish` follow without further input. The GitHub release is created as a draft with every file and then published. Check it once by hand (see "Checking a release by hand").

What the workflow does, job by job (the rules it must keep are in `CLAUDE.md`, section Releases):

| Job | Permissions, secrets | What it does |
|---|---|---|
| `notices` | `contents: read`, none | THIRD-PARTY-NOTICES with cargo-about (installed fresh, no cache) |
| `build-<os>-<arch>` (six jobs, no matrix) | `contents: read`, none, no environment | checks the tag name, that the commit is on `main` and the version equals `Cargo.toml`; Go tests (incl. `updsig`), `cargo test -p kb-update`; builds with `FINORA_DIST=1`; one `Finora-<version>-<os>-<arch>.tar.gz`; the sha256 of its file as the job's own output (separate jobs, so one cannot overwrite another's digest or archive); on Windows ARM the pinned rustup 1.29.3 installer is checked against its published sha256 |
| `sign` | `contents: read`, environment `release` (approval); the key only in one step | builds `finora-sign` from the tag (`-trimpath`); downloads each artifact by its exact name and compares it with the digests output of the matching build job and the exact file set; `manifest`; `sign` (key from env); `SHA256SUMS.txt`; verify (built-in keys, previous tag's keys, version == tag, newer than the previous tag, exact file set); uploads `signed-release`; its digests are a job output |
| `verify` | `contents: read`, none | the signed folder equals the sign job's digests, and the same verification with its own `finora-sign` built from the tag; writes the release notes from the annotated tag (a lightweight or empty tag is refused) as the artifact `release-notes` |
| `publish` | `contents: write`, no key | no `finora-sign` and no Go: compares the files and the notes with the digests recorded by `sign` and `verify` (the exact file set), refuses if the tag already has a release or a draft, `gh release create --verify-tag --draft` with all files, then publishes that draft by its id (`make_latest`). Its checkout is unauthenticated (`token: ''`, `persist-credentials: false`): it needs only the checks script; a private repository would need that changed |

Before publishing, the release is also checked against the keys of the previous `v*` tag, because that is what the installed apps trust: `finora-sign verify -manifest finora-update.txt -sig finora-update.txt.minisig -dir . -pub <keys.txt of the previous tag>`. The workflow reads that file with `git show <previous tag>:tools/finora-mcp/updsig/keys.txt` from the repository, never from a release asset (anyone who can upload assets controls those), and the previous tag is the highest `vX.Y.Z` tag lower than the one being released. A release that passes CI but fails this check would be refused by every install. Further flags used by the workflow: `verify -version X.Y.Z` (the manifest is for exactly the tag's version: replay under a new tag fails), `-newer-than X.Y.Z` (downgrade) and `-dir DIR -exact -extra SHA256SUMS.txt` (the folder holds the manifest's files, the manifest, the signature and the sums, nothing else).

Never publish a release without the manifest and its signature.

## Initial migration: from unsigned to signed updates

- **Finora** has never released anything unsigned. Its first release (`0.1.0`) is signed from day one, and there is no previous tag: the workflow logs `FIRST SIGNED RELEASE`, skips the previous-keys check on purpose and requires the version to be `0.1.0` (tags below `0.1.0` are other products' and are ignored). Every later release is checked against the keys of the tag before it.
- **Kasboek** (the Electron app, separate repository) 0.24.0 and earlier are unsigned and cannot verify anything. They are protected only after the first signed Kasboek version has arrived through the old, unsigned path (steps K1 to K5 of the signing plan, which lives outside this repository): that one update is trusted the old way, and from then on every update must carry a signature that verifies against the keys built into the installed app. Until a user has taken that update, their install is exactly as safe as before. Kasboek has its own key pair and its own environment.

## Rehearsal without a production key

Nothing here needs the production key, a tag, a release or a workflow run:

- `scripts/release-e2e.sh` (also run by the CI job `release workflow checks` of `rust-ci.yml`, on pull requests, where no secret exists) makes disposable keys, builds `finora-sign` with those keys built in, and runs the same `finora-sign` commands and `scripts/release-check.sh` as the workflow on a fake release folder and a throwaway git repository with tags. It proves that these are refused: tampered installer or manifest, wrong key, garbled, truncated, empty or missing signature, missing manifest, extra, missing or linked files, a wrong `SHA256SUMS.txt`, replay under a new tag, downgrade, a release signed by a key the previous release did not trust, an empty or missing previous `keys.txt`, a substituted artifact, a tag that is not on `main` or not the `Cargo.toml` version, and bad tag names. It proves that these pass: a valid chain, the first release, key rotation (signed by the backup while `keys.txt` rotates; the new primary after that). Locally: `docker run --rm --network none -v "$PWD":/w:ro -w /w golang:1.25.10 bash scripts/release-e2e.sh` (it also proves a commit inside a merged pull request, a higher tag, a non-ancestor previous tag, a lightweight or empty tag and the ignored first-version override are refused).
- `scripts/check-workflows.sh` is the static policy check. It parses the workflows with PyYAML 6.0.4 (the hash-pinned source archive `scripts/vendor/pyyaml-6.0.4.tar.gz`, unpacked to a temporary folder: offline, no pip) and applies an allow-list: only `actions/` actions pinned to a 40-hex SHA, no reusable-workflow jobs, no anchors or aliases or duplicate keys in `release.yml`, block-style `read`/`none` permissions only (`contents: write` on `publish`), GitHub-hosted `runs-on`, no `if:`, exactly the jobs `notices`, six `build-*`, `sign`, `verify`, `publish` and their `needs` chain, `persist-credentials: false` on every checkout and `cache: false` on every setup-go (per step), artifacts downloaded by exact name, no `${{ }}` in any `run:`, the word `secrets` and the key name only in the step-level env of step B of `sign` (which may not echo, export or write the key), no `FINORA_FIRST_VERSION` in any workflow. `scripts/release-e2e.sh` also feeds it mutated copies of the workflows that it must refuse.
- actionlint, pinned by version and image digest (`rhysd/actionlint:1.7.12@sha256:b1934ee5f1c509618f2508e6eb47ee0d3520686341fec936f3b79331f9315667`): `docker run --rm -v "$PWD":/repo -w /repo <image> -color=false .github/workflows/release.yml`.
- What no local run can show: the approval prompt of the environment, the real secret reaching the one step, the matrix job outputs, artifact upload and download between the jobs, `gh release create` and the tag ruleset. The first real run is the first test of those; make it the first release, `0.1.0`, with the owner watching. A rehearsal in a separate test repository is out of scope.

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
