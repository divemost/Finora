# Working on Finora

## Releases
There is no Finora release workflow yet. When one is added it must set `FINORA_DIST=1` (build.rs then refuses the `dev-start` feature) and ship no `dev-start` build. Before every release build:
- Use a new version: Finora starts at 0.1.0; bump it in the workspace/app `Cargo.toml` (patch for fixes only, minor for new features).
- Update the release notes for that version.
- Commit, push, then start the build. Never build twice under the same version number.

## Coding work
The main conversation acts as project manager: it splits coding work into tasks and sends each one directly to the right `dev-team` specialist (`ux-designer` for anything the user sees, then `architect`, `implementer`, `test-writer`, `code-reviewer`, `security-reviewer`, `docs-writer`, plus `translator` for all UI text, `accessibility-auditor` after UI changes, and `release-manager` for every release build), then combines their reports. Subagents can't start other subagents, so don't route work through `dev-team:project-manager`. Don't do coding work directly in the main conversation.

## This repo is Finora (Rust) only
New work goes to `main` through branches and pull requests. The Electron Kasboek app lives in the separate kasboek repo and only gets security patches there.
