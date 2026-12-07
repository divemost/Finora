# Working on Finora

## Releases
There is no Finora release workflow yet. When one is added it must meet all of these (details and key handling: `docs/release-signing.md`). Finora must not be released before it does:
- It sets `FINORA_DIST=1` for the builds (`build.rs` then refuses the `dev-start` feature, and refuses to build unless `tools/finora-mcp/updsig/keys.txt` holds exactly two different keys) and ships no `dev-start` build.
- It has three stages, in three jobs:
  1. **build** (the matrix; `FINORA_DIST=1`; `contents: read`; no secrets) uploads the installers as artifacts.
  2. **sign** (`environment: release`; `contents: read`; only pinned first-party actions): checks that the tag equals the version in `rust/apps/finora/Cargo.toml`; `finora-sign manifest -version <x.y.z>` hashes the artifacts itself; `finora-sign sign` (never `-allow-untrusted`) runs with `FINORA_UPDATE_SIGNING_KEY` on that one step only; `finora-sign verify -dir` checks every file against the built-in keys (no `-pub`, no `-allow-untrusted`); then manifest, signature, `SHA256SUMS.txt` and the installers are uploaded as one artifact.
  3. **publish** (`needs: sign`; `contents: write`; no signing key) downloads that artifact, re-runs `finora-sign verify -dir` (built-in keys) on the downloaded files right before `gh release create`, and publishes only if it passes.
  The job that holds the key never has a write token, and the job with the write token never sees the key.
- Before publishing, `finora-sign verify -dir . -pub <(git show <previous v* tag>:tools/finora-mcp/updsig/keys.txt)` must pass as well (checkout with `fetch-depth: 0`, so the tags are there): the installed apps trust the previous release's keys, so a release that only passes against its own `keys.txt` would be refused everywhere.
- Hardening of the workflow: `permissions: {}` at the top of the file and the needed permission per job; every `actions/checkout` with `persist-credentials: false`; no `actions/cache` and `cache: false` for `actions/setup-go` in the build, sign and publish jobs (a poisoned cache must not reach a release); all actions pinned to a commit SHA.
- The build job runs `go test ./updsig` (in `tools/finora-mcp`) and `cargo test -p kb-update`. A step without the secret builds `finora-sign` from the tagged commit with `-trimpath` (checked out at the tag, nothing downloaded), and the sign job uses exactly that binary.
- It never publishes a release without `finora-update.txt` and `finora-update.txt.minisig`: the app refuses such a release (UPD-033) and so cannot update from it.
- The private key is only ever the secret `FINORA_UPDATE_SIGNING_KEY` of the environment `release` (required reviewer, tags `v*` only). It is never a repository secret and never in a file of this repository.
Owner-side hardening (GitHub settings the repository files cannot enforce; tick them off):
- [ ] Agent credentials separate from the owner's: a fine-grained PAT for agents without the `workflow`, admin or deployments permissions (so an agent cannot change workflows, rulesets or the `release` environment).
- [ ] Ruleset for `main`: pull requests only, no force pushes, no deletion, required status checks.
- [ ] Settings, Actions: allow only the needed actions and require pinning to a commit SHA.
- [ ] Immutable releases switched on, so a published release and its files cannot be replaced.
- [ ] Dependabot security updates (and alerts) switched on.

Before every release build:
- Use a new version: Finora starts at 0.1.0; bump it in the workspace/app `Cargo.toml` (patch for fixes only, minor for new features).
- Update the release notes for that version.
- Commit, push, then start the build. Never build twice under the same version number.

## Coding work
The main conversation acts as project manager: it splits coding work into tasks and sends each one directly to the right `dev-team` specialist (`ux-designer` for anything the user sees, then `architect`, `implementer`, `test-writer`, `code-reviewer`, `security-reviewer`, `docs-writer`, plus `translator` for all UI text, `accessibility-auditor` after UI changes, and `release-manager` for every release build), then combines their reports. Subagents can't start other subagents, so don't route work through `dev-team:project-manager`. Don't do coding work directly in the main conversation.

## This repo is Finora (Rust) only
New work goes to `main` through branches and pull requests. The Electron Kasboek app lives in the separate kasboek repo and only gets security patches there.
