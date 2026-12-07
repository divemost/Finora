# Working on Finora

## Releases
The release workflow is `.github/workflows/release.yml` (details, key handling, first release and rehearsal: `docs/release-signing.md`). It runs only when the owner pushes a tag `vX.Y.Z`; agents never push tags, create releases or start a release run, and never use, request or touch a production private key. Every change to it must keep all of these (`scripts/check-workflows.sh` enforces the mechanical ones in CI, `scripts/release-e2e.sh` tests the signing checks with throwaway keys):
- Trigger: `push` of tags `v*` only (no `pull_request*`, `workflow_run`, `workflow_dispatch` or inputs). The tag name is validated against `^v[0-9]+\.[0-9]+\.[0-9]+$` in the first step of every job and reaches scripts through `env` only, never `${{ }}` in a `run:`. The tagged commit must be an ancestor of `main` and the tag must equal the version in `rust/apps/finora/Cargo.toml` (`scripts/release-check.sh source`).
- `permissions: {}` at the top and the least permission per job; every `actions/checkout` with `persist-credentials: false`; no `actions/cache` and `cache: false` for `actions/setup-go`; only first-party actions, each pinned to a full commit SHA (the same SHAs as the other workflows; look a new one up with `gh api repos/<owner>/<repo>/git/ref/tags/<tag>` and dereference annotated tags to the commit).
- Four stages, in separate jobs (`notices` only makes THIRD-PARTY-NOTICES):
  1. **build** (matrix of the six targets; `contents: read`; no secrets, no environment; `FINORA_DIST=1`, never `dev-start`): `go test ./...` in `tools/finora-mcp` (with `updsig`) and `cargo test -p kb-update`, builds one archive per target and records the sha256 of every file in a job output per target.
  2. **sign** (`environment: release` = manual approval; `contents: read`; `ubuntu-latest`, no cache): step A without secret builds `finora-sign` from the tag with `-trimpath` and checks the downloaded artifacts against the build job's digests and the exact file set; `finora-sign manifest` lists exactly those files; step B, the only step with `FINORA_UPDATE_SIGNING_KEY: ${{ secrets.FINORA_UPDATE_SIGNING_KEY }}` (via env, never argv, `set +x`, no echo, never `-allow-untrusted`), runs `finora-sign sign`; step C without secret writes `SHA256SUMS.txt` and runs `scripts/release-check.sh verify` (built-in keys, then the keys of the previous release, see below, manifest version == tag, exact file set); one artifact `signed-release` is uploaded and its digests are a job output. No code from a build artifact is ever executed here.
  3. **verify** (`needs: sign`; `contents: read`; no secrets): checks the digests of `signed-release` against the sign job's output and repeats `release-check.sh verify` with a `finora-sign` built from the tag.
  4. **publish** (`needs: [sign, verify]`; `contents: write` only; no key): re-checks digests and `verify`, then `gh release create "$TAG" --verify-tag --draft` with all files, then publishes. It never creates a tag. The notes are the tag's message.
  The job that holds the key never has a write token, and the job with the write token never sees the key. The key is only ever the secret `FINORA_UPDATE_SIGNING_KEY` of the environment `release` (required reviewer, tags `v*` only): never a repository secret, never in a file of this repository, never in a PR workflow.
- **Previous keys come from the repository, not from a release asset:** `release-check.sh verify` runs `finora-sign verify` also with `-pub` of `git show <previous v* tag>:tools/finora-mcp/updsig/keys.txt` (previous tag = the highest `vX.Y.Z` tag lower than this one; tags are protected by a ruleset; checkout with `fetch-depth: 0`) and `-newer-than` that tag's version (no downgrade, no replay). The installed apps trust the previous release's keys, so a release that only passes against its own `keys.txt` would be refused everywhere. With no previous tag this is the first signed release: it is logged as such, the check is skipped on purpose and the version must be `0.1.0`.
- It never publishes a release without `finora-update.txt` and `finora-update.txt.minisig`: the app refuses such a release (UPD-033) and so cannot update from it.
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
