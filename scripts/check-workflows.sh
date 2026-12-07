#!/usr/bin/env bash
# Static policy check of the workflow files (run in CI and locally): scripts/check-workflows.sh [workflow folder]
#
# The files are parsed (PyYAML 6.0.4 from the hash-pinned source archive scripts/vendor/pyyaml-6.0.4.tar.gz, unpacked into a temporary
# folder: no network, no pip) and checked against an allow-list by scripts/check-workflows.py. In short:
#   every workflow: `uses:` only actions/ actions pinned to a 40-hex SHA, no job-level uses (reusable workflows), no pull_request_target,
#     permissions in block style with read or none only, no secret or signing key reference, no FINORA_FIRST_VERSION, no duplicate keys;
#   release.yml: tag push trigger only, `permissions: {}` on top and exactly contents: read per job (contents: write on publish), no
#     anchors, no if:, GitHub-hosted runs-on, exactly the jobs notices, build-<six targets>, sign, verify, publish with that needs chain,
#     `environment: release` only on sign, every checkout with persist-credentials: false and every setup-go with cache: false (per
#     step), artifacts downloaded by exact name, no ${{ }} in any run script, and the signing key only as the step-level env of
#     step B of sign (which may not echo, export or write it, nor use -allow-untrusted).
# Mutated copies of the workflow are tested in scripts/release-e2e.sh. Needs bash, python3, tar and sha256sum or shasum.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
dir=${1:-$here/../.github/workflows}
archive=$here/vendor/pyyaml-6.0.4.tar.gz
want=e24bf71af8a432d7808fabff134d38dfe16d3cbb41f2873bb4b1e42422de0a1a
if command -v sha256sum >/dev/null 2>&1; then have=$(sha256sum "$archive" | cut -d ' ' -f 1); else have=$(shasum -a 256 "$archive" | cut -d ' ' -f 1); fi
[ "$have" = "$want" ] || { echo "check-workflows: $archive has the wrong sha256" >&2; exit 1; }
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
tar -xzf "$archive" -C "$tmp" pyyaml-6.0.4/lib/yaml
python3 -I "$here/check-workflows.py" "$tmp/pyyaml-6.0.4/lib" "$dir"
