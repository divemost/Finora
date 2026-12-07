#!/usr/bin/env bash
# End-to-end test of the release checks with DISPOSABLE keys (made here, thrown away at the end; no production key is ever used or
# needed, and no secret). It runs the same finora-sign commands and scripts/release-check.sh as .github/workflows/release.yml on a
# fake release folder, in a throwaway git repository with tags, and checks that every attack is refused:
#   valid chain, first release, tampered installer or manifest, wrong key, garbled/truncated/missing signature, missing manifest,
#   extra or missing file, wrong SHA256SUMS.txt, replay under a new tag, downgrade, key rotation (accepted only if the previous tag's
#   keys.txt trusts the signing key), artifact substitution, a tag that is not on main or not the Cargo.toml version, bad tag names;
#   then mutated copies of the workflow files that scripts/check-workflows.sh must refuse.
# Needs bash, git, go and awk; writes only to a temporary folder. Run from anywhere: scripts/release-e2e.sh
# shellcheck disable=SC2154,SC2016 # pub_* are made with declare; the sed expressions hold literal ${{ }}
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export GOFLAGS=-buildvcs=false GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null
export GIT_AUTHOR_NAME=e2e GIT_AUTHOR_EMAIL=e2e@example.invalid GIT_COMMITTER_NAME=e2e GIT_COMMITTER_EMAIL=e2e@example.invalid
unset FINORA_UPDATE_SIGNING_KEY FINORA_FIRST_VERSION

passed=0
die() { echo "E2E FAILED: $*" >&2; exit 1; }
ok() { passed=$((passed + 1)); echo "ok   $*"; }
# expect_ok NAME CMD... / expect_fail NAME PATTERN CMD...: the refusal must come with the reason, not just any failure.
expect_ok() { local name=$1; shift; local out; out=$("$@" 2>&1) || die "$name: expected success: $out"; ok "$name"; }
expect_fail() {
  local name=$1 pattern=$2; shift 2
  local out
  if out=$("$@" 2>&1); then die "$name: was ACCEPTED: $out"; fi
  grep -qE "$pattern" <<<"$out" || die "$name: refused, but not for the expected reason ($pattern): $out"
  ok "$name (refused)"
}

inrepo() { (cd "$repo" && "$@"); }
chk() { (cd "$repo" && "$root/scripts/release-check.sh" "$@"); }

# --- finora-sign builds: the built-in keys of each build are the keys.txt of the release it stands for ---
build_sign() { # KEYS_FILE OUT
  local mod="$work/mod"
  rm -rf "$mod"; mkdir "$mod"
  cp -r "$root/tools/finora-mcp/." "$mod/"
  cp "$1" "$mod/updsig/keys.txt"
  (cd "$mod" && CGO_ENABLED=0 go build -trimpath -o "$2" ./cmd/finora-sign)
}
mkdir "$work/bin" "$work/keys"
build_sign "$root/tools/finora-mcp/updsig/keys.txt" "$work/bin/base"
base="$work/bin/base"

newkey() { "$base" keygen -out "$work/keys/$1.key" >/dev/null; tail -n 1 "$work/keys/$1.key.pub"; }
for k in P1 B1 P2 B2 ROGUE; do declare "pub_$k=$(newkey "$k")"; done

# --- the fake repository: an origin with main, a clone with the commits and tags of the releases ---
git init -q --bare "$work/origin.git"
git clone -q "$work/origin.git" "$work/repo" 2>/dev/null
repo="$work/repo"
git -C "$repo" checkout -q -b main
mkdir -p "$repo/tools/finora-mcp/updsig" "$repo/rust/apps/finora"

release_commit() { # VERSION PUB_PRIMARY PUB_BACKUP: a commit with this keys.txt and Cargo.toml, tagged vVERSION, signer binary for it
  local v=$1
  printf '# fake keys.txt\n%s\n%s\n' "$2" "$3" > "$repo/tools/finora-mcp/updsig/keys.txt"
  printf '[package]\nname = "finora"\nversion = "%s"\n' "$v" > "$repo/rust/apps/finora/Cargo.toml"
  git -C "$repo" add -A
  git -C "$repo" commit -q -m "release $v"
  git -C "$repo" tag -a "v$v" -m "Finora $v"
  git -C "$repo" push -q origin main --tags 2>/dev/null
  build_sign "$repo/tools/finora-mcp/updsig/keys.txt" "$work/bin/sign-$v"
}

# The names of the build artifacts of a version, and the folder the sign job makes: build files, manifest, signature, sums.
make_release() { # DIR VERSION SIGNER KEYNAME
  local d=$1 v=$2 signer=$3 key=$4 os arch
  mkdir -p "$d"
  for os in linux macos windows; do
    for arch in arm64 x64; do
      printf 'installer bytes of %s %s %s\n' "$v" "$os" "$arch" > "$d/Finora-$v-$os-$arch.tar.gz"
    done
  done
  local digests; digests=$(chk digests "$d")
  (cd "$repo" && EXPECTED_DIGESTS=$digests "$root/scripts/release-check.sh" artifacts "$d" "$v") >/dev/null
  "$signer" manifest -version "$v" -out "$d/finora-update.txt" "$d"/Finora-*.tar.gz >/dev/null
  FINORA_UPDATE_SIGNING_KEY=$(cat "$work/keys/$key.key") "$signer" sign -manifest "$d/finora-update.txt" -out "$d/finora-update.txt.minisig" >/dev/null
  chk sums "$d"
}
verify() { chk verify "$1" "$2" "$3"; }
copy() { rm -rf "$work/case"; cp -r "$1" "$work/case"; }

# ===== 1. the first signed release: no previous tag =====
release_commit 0.1.0 "$pub_P1" "$pub_B1"
make_release "$work/r010" 0.1.0 "$work/bin/sign-0.1.0" P1
expect_ok "first release is accepted" verify "$work/r010" v0.1.0 "$work/bin/sign-0.1.0"
out=$(verify "$work/r010" v0.1.0 "$work/bin/sign-0.1.0")
grep -q "FIRST SIGNED RELEASE" <<<"$out" || die "the first release does not say so"
ok "the first release is announced in the log"
expect_fail "first release with a version that is not the first version" "must be version 0.5.0" \
  inrepo env FINORA_FIRST_VERSION=0.5.0 "$root/scripts/release-check.sh" verify "$work/r010" v0.1.0 "$work/bin/sign-0.1.0"

# ===== 2. the second release, same keys: valid, and every attack on it is refused =====
release_commit 0.1.1 "$pub_P1" "$pub_B1"
s011="$work/bin/sign-0.1.1"
make_release "$work/r011" 0.1.1 "$s011" P1
expect_ok "valid chain (built-in keys, previous tag's keys, newer version)" verify "$work/r011" v0.1.1 "$s011"
out=$(verify "$work/r011" v0.1.1 "$s011"); grep -q "previous release: v0.1.0" <<<"$out" || die "the previous tag was not v0.1.0: $out"
ok "the previous tag is the highest lower v* tag"

attack() { # NAME PATTERN MUTATION...: a copy of the valid folder, mutated by the command in $work/case, must be refused
  local name=$1 pattern=$2; shift 2
  copy "$work/r011"
  (cd "$work/case" && "$@")
  expect_fail "$name" "$pattern" verify "$work/case" v0.1.1 "$s011"
}
append_byte() { printf x >> "$1"; }
attack "tampered installer" "does not match the manifest" append_byte Finora-0.1.1-linux-x64.tar.gz
attack "tampered manifest (version)" "signature|manifest" sed -i 's/^version 0.1.1/version 0.1.2/' finora-update.txt
attack "tampered manifest (size)" "signature|manifest" sed -i '0,/^file \([0-9a-f]*\) [0-9]*/s//file \1 1/' finora-update.txt
attack "missing manifest" "finora-update.txt is missing" rm finora-update.txt
attack "missing signature" "finora-update.txt.minisig is missing" rm finora-update.txt.minisig
garble() { sed -i '2s/^\(..\)./\1A/;2s/^\(.....\)./\1B/' finora-update.txt.minisig; }
attack "garbled signature" "signature|minisig|key" garble
truncate_sig() { head -c 60 finora-update.txt.minisig > sig.tmp && mv sig.tmp finora-update.txt.minisig; }
attack "truncated signature" "signature|minisig" truncate_sig
empty_sig() { : > finora-update.txt.minisig; }
attack "empty signature" "signature|minisig" empty_sig
stray() { echo "MZ" > evil.exe; }
attack "extra file the manifest does not list" "evil.exe is in the folder but not in the manifest" stray
missing() { rm Finora-0.1.1-macos-arm64.tar.gz; }
attack "listed installer missing" "no such file|cannot find|not exist" missing
sums_lie() { sed -i '1s/^./0/' SHA256SUMS.txt; }
attack "SHA256SUMS.txt that does not match" "SHA256SUMS.txt does not match" sums_lie
no_sums() { rm SHA256SUMS.txt; }
attack "SHA256SUMS.txt missing" "SHA256SUMS.txt is missing|not in the manifest" no_sums
subdir() { mkdir sub; }
attack "a subfolder" "not a regular file" subdir
link() { ln -s Finora-0.1.1-linux-x64.tar.gz alias.tar.gz; }
attack "a symlink" "not a regular file" link

# wrong key: a validly formed signature by a key the build does not trust (the signer itself refuses without -allow-untrusted)
copy "$work/r011"
expect_fail "sign refuses a key that is not in keys.txt" "does not match a public key in keys.txt" \
  env FINORA_UPDATE_SIGNING_KEY="$(cat "$work/keys/ROGUE.key")" "$s011" sign -manifest "$work/case/finora-update.txt" -out "$work/case/x.minisig"
FINORA_UPDATE_SIGNING_KEY=$(cat "$work/keys/ROGUE.key") "$s011" sign -allow-untrusted -manifest "$work/case/finora-update.txt" -out "$work/case/finora-update.txt.minisig" >/dev/null
expect_fail "signed by a wrong (rogue) key" "no trusted key|signature|key" verify "$work/case" v0.1.1 "$s011"
expect_fail "sign without any key" "private key|key" "$s011" sign -manifest "$work/r011/finora-update.txt" -out "$work/none.minisig"

# replay of an old signed release under a new tag, and downgrade
expect_fail "replay of 0.1.0 under the tag v0.1.1" "is for version 0.1.0|not 0.1.1|version 0.1.0" verify "$work/r010" v0.1.1 "$s011"
expect_fail "downgrade: version not newer than the previous release" "not newer than" \
  "$s011" verify -manifest "$work/r011/finora-update.txt" -sig "$work/r011/finora-update.txt.minisig" -newer-than 0.1.1
expect_fail "downgrade: older version than the previous release" "not newer than" \
  "$s011" verify -manifest "$work/r010/finora-update.txt" -sig "$work/r010/finora-update.txt.minisig" -pub "$repo/tools/finora-mcp/updsig/keys.txt" -newer-than 0.1.1
# a tag name that was never made does not accept a folder of another version either
expect_fail "release folder of 0.1.1 verified under v0.2.7 (no such tag in the keys chain)" "is for version 0.1.1|not 0.2.7" verify "$work/r011" v0.2.7 "$s011"

# ===== 3. key rotation =====
# v0.2.0 ships keys.txt [P2, B1]: rotation of the primary. The previous release (0.1.1) trusts [P1, B1].
release_commit 0.2.0 "$pub_P2" "$pub_B1"
s020="$work/bin/sign-0.2.0"
make_release "$work/r020b" 0.2.0 "$s020" B1
expect_ok "rotation: signed by the backup, trusted by the previous tag's keys" verify "$work/r020b" v0.2.0 "$s020"
make_release "$work/r020p" 0.2.0 "$s020" P2
"$s020" verify -manifest "$work/r020p/finora-update.txt" -sig "$work/r020p/finora-update.txt.minisig" -dir "$work/r020p" -exact -extra SHA256SUMS.txt -version 0.2.0 >/dev/null \
  || die "the new primary does not verify against its own keys.txt"
ok "the new-primary release passes its own built-in keys"
expect_fail "rotation: signed by the NEW primary, which the previous release did not trust" "no trusted key|signature|key" verify "$work/r020p" v0.2.0 "$s020"
# the following release is signed by the new primary and the previous tag (0.2.0) trusts it
release_commit 0.3.0 "$pub_P2" "$pub_B1"
s030="$work/bin/sign-0.3.0"
make_release "$work/r030" 0.3.0 "$s030" P2
expect_ok "after the rotation the new primary signs, the previous tag trusts it" verify "$work/r030" v0.3.0 "$s030"
# the backup rotates: [P2, B2]; the old backup B1 is no longer trusted by the new build
release_commit 0.4.0 "$pub_P2" "$pub_B2"
s040="$work/bin/sign-0.4.0"
make_release "$work/r040" 0.4.0 "$s040" P2
expect_ok "backup rotation signed by the primary" verify "$work/r040" v0.4.0 "$s040"
expect_fail "the retired backup can not sign the release that retires it" "does not match a public key in keys.txt" \
  env FINORA_UPDATE_SIGNING_KEY="$(cat "$work/keys/B1.key")" "$s040" sign -manifest "$work/r040/finora-update.txt" -out "$work/x.minisig"

# ===== 4. artifact substitution between the build and the sign job =====
build_dir() { # DIR
  mkdir -p "$1"; local os arch
  for os in linux macos windows; do for arch in arm64 x64; do echo "bytes $os $arch" > "$1/Finora-0.9.0-$os-$arch.tar.gz"; done; done
}
build_dir "$work/b"
rec=$(chk digests "$work/b")
artifacts() { (cd "$repo" && EXPECTED_DIGESTS=$rec "$root/scripts/release-check.sh" artifacts "$1" 0.9.0); }
expect_ok "build artifacts equal the recorded digests" artifacts "$work/b"
rm -rf "$work/c"; cp -r "$work/b" "$work/c"; echo evil >> "$work/c/Finora-0.9.0-linux-x64.tar.gz"
expect_fail "substituted artifact" "not the ones that were recorded" artifacts "$work/c"
rm -rf "$work/c"; cp -r "$work/b" "$work/c"; rm "$work/c/Finora-0.9.0-macos-x64.tar.gz"
expect_fail "missing artifact" "not exactly" artifacts "$work/c"
rm -rf "$work/c"; cp -r "$work/b" "$work/c"; echo x > "$work/c/extra.tar.gz"
expect_fail "extra artifact" "not exactly" artifacts "$work/c"
rm -rf "$work/c"; cp -r "$work/b" "$work/c"; cp "$work/c/Finora-0.9.0-macos-x64.tar.gz" "$work/c/Finora-0.9.1-macos-x64.tar.gz"; rm "$work/c/Finora-0.9.0-macos-x64.tar.gz"
expect_fail "artifact of another version" "not exactly" artifacts "$work/c"
expect_fail "empty recorded digests" "EXPECTED_DIGESTS is empty" \
  inrepo env EXPECTED_DIGESTS= "$root/scripts/release-check.sh" artifacts "$work/b" 0.9.0
expect_fail "recorded digests of the wrong shape" "wrong shape" \
  inrepo env "EXPECTED_DIGESTS=zz  ../../etc/passwd" "$root/scripts/release-check.sh" artifacts "$work/b" 0.9.0
signed_rec=$(chk digests "$work/r030")
signed() { (cd "$repo" && EXPECTED_DIGESTS=$signed_rec "$root/scripts/release-check.sh" signed "$1"); }
expect_ok "signed folder equals the sign job's digests" signed "$work/r030"
copy "$work/r030"; echo x >> "$work/case/Finora-0.3.0-linux-x64.tar.gz"
expect_fail "signed artifact replaced after signing" "not the ones that were recorded" signed "$work/case"

# ===== 5. the tag: name, main, version =====
for bad in 1.2.3 v1.2 v1.2.3-rc1 'v1.2.3 ' 'v1.2.3;id' 'v1.2.3$(id)' v1.2.3.4 vx.y.z ''; do
  expect_fail "tag name '$bad'" "must be vX.Y.Z" chk tag-name "$bad"
done
expect_ok "tag name v10.20.30" chk tag-name v10.20.30
expect_ok "the tag v0.4.0 is on main, at the checkout, and the Cargo.toml version" chk source v0.4.0
expect_fail "the checkout is not the tag's commit" "not the commit of v0.3.0" chk source v0.3.0
git -C "$repo" checkout -q -b side
printf '[package]\nname = "finora"\nversion = "0.5.0"\n' > "$repo/rust/apps/finora/Cargo.toml"
git -C "$repo" commit -q -am "off main"
git -C "$repo" tag -a v0.5.0 -m "off main"
expect_fail "a tag whose commit is not on main" "is not on main" chk source v0.5.0
git -C "$repo" checkout -q main
printf '[package]\nname = "finora"\nversion = "0.4.9"\n' > "$repo/rust/apps/finora/Cargo.toml"
git -C "$repo" commit -q -am "wrong version" && git -C "$repo" push -q origin main 2>/dev/null
git -C "$repo" tag -a v0.4.8 -m "wrong version"
expect_fail "tag version differs from Cargo.toml" "the tag is for 0.4.8, but .* says 0.4.9" chk source v0.4.8
expect_fail "a tag that does not exist" "no tag" chk source v7.7.7

# A previous tag whose keys.txt is empty or gone refuses every later release (nothing is trusted, nothing can be checked).
: > "$repo/tools/finora-mcp/updsig/keys.txt"
git -C "$repo" commit -q -am "empty keys" && git -C "$repo" tag -a v0.4.1 -m "empty keys"
make_release "$work/r042" 0.4.2 "$s040" P2
expect_fail "the previous tag has an empty keys.txt" "no trusted key" verify "$work/r042" v0.4.2 "$s040"
git -C "$repo" rm -q tools/finora-mcp/updsig/keys.txt
git -C "$repo" commit -q -m "no keys" && git -C "$repo" tag -a v0.4.3 -m "no keys"
make_release "$work/r044" 0.4.4 "$s040" P2
expect_fail "the previous tag has no keys.txt" "cannot read tools/finora-mcp/updsig/keys.txt at v0.4.3" verify "$work/r044" v0.4.4 "$s040"

# ===== 6. the policy check (scripts/check-workflows.sh) =====
cw="$root/scripts/check-workflows.sh"
expect_ok "the workflows of this repository pass the policy" "$cw" "$root/.github/workflows"
mutate() { # NAME PATTERN FILE SED-EXPRESSION...
  local name=$1 pattern=$2 file=$3; shift 3
  rm -rf "$work/wf"; mkdir "$work/wf"; cp "$root"/.github/workflows/*.yml "$work/wf/"
  sed -i "$@" "$work/wf/$file"
  cmp -s "$work/wf/$file" "$root/.github/workflows/$file" && die "mutation '$name' changed nothing"
  expect_fail "policy: $name" "$pattern" "$cw" "$work/wf"
}
mutate "an action pinned to a tag" "not pinned to a full commit SHA" release.yml '0,/actions\/checkout@[0-9a-f]*/s//actions\/checkout@v7/'
mutate "an action pinned to a short SHA" "not pinned to a full commit SHA" rust-ci.yml '0,/actions\/checkout@[0-9a-f]\{40\}/s//actions\/checkout@3d3c42e/'
mutate "a secret in another workflow" "a secret outside job sign" rust-app.yml 's|^  CARGO_TERM_COLOR: never|&\n  OTHER: ${{ secrets.OTHER }}|'
mutate "pull_request_target" "pull_request_target" rust-ci.yml 's|^  workflow_dispatch:|  pull_request_target:|'
mutate "no top-level permissions {}" "permissions" release.yml '/^permissions: {}$/d'
mutate "actions/cache in the release" "actions/cache" release.yml '0,/actions\/upload-artifact@[0-9a-f]*/s//actions\/cache@55cc8345863c7cc4c66a329aec7e433d2d1c52a9/'
mutate "environment release on verify" "environment" release.yml '/^  verify:/,/^    steps:/s|^    runs-on: ubuntu-latest|&\n    environment: release|'
mutate "the key in the publish job" "secret outside job sign|signing key" release.yml '/^  publish:/,/^    steps:/s|^      RELEASE_TAG: .*|&\n      FINORA_UPDATE_SIGNING_KEY: ${{ secrets.FINORA_UPDATE_SIGNING_KEY }}|'
mutate "the key in a second step" "secrets. is used more than once|exactly once" release.yml 's|^      - name: Make the manifest over exactly these files|&\n        env:\n          FINORA_UPDATE_SIGNING_KEY: ${{ secrets.FINORA_UPDATE_SIGNING_KEY }}|'
mutate "-allow-untrusted in the sign step" "allow-untrusted" release.yml 's|finora-sign" sign -manifest|finora-sign" sign -allow-untrusted -manifest|'
mutate "a workflow_dispatch trigger" "trigger workflow_dispatch" release.yml 's|^on:|on:\n  workflow_dispatch:|'
mutate "a pull_request trigger" "trigger pull_request" release.yml 's|^on:|on:\n  pull_request:|'
mutate "checkout keeps its credentials" "persist-credentials" release.yml '0,/persist-credentials: false/s//persist-credentials: true/'
mutate "setup-go with a cache" "cache: false" release.yml '0,/cache: false/s//cache: true/'
mutate "an expression inside a script" "expression inside a run script" release.yml 's|^          ls -l dist|          ls -l dist ${{ github.ref_name }}|'
mutate "a write permission outside publish" "write permission" release.yml '/^  verify:/,/^    steps:/s|^      contents: read|      contents: write|'
mutate "a second write permission in publish" "write permission" release.yml 's|^      contents: write|&\n      packages: write|'
mutate "a job without permissions" "has no permissions block" release.yml '/^  verify:/,/^    steps:/{/^    permissions:/d;/^      contents: read/d}'
mutate "publish without waiting for verify" "needs chain" release.yml 's|^    needs: \[sign, verify\]|    needs: sign|'

echo "release e2e: all $passed checks passed"
