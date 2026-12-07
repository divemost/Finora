#!/usr/bin/env bash
# The checks of the release workflow (.github/workflows/release.yml), as one script so that scripts/release-e2e.sh runs exactly the
# code the workflow runs. Nothing here reads a secret; it never signs. Run from the root of a checkout (fetch-depth 0).
#
#   release-check.sh tag-name TAG              TAG is vX.Y.Z (strict)
#   release-check.sh source TAG                HEAD is the commit of TAG, that commit is on the first-parent history of origin/main,
#                                              no higher v* tag exists, and TAG's version is the one in rust/apps/finora/Cargo.toml
#   release-check.sh notes TAG FILE            writes the release notes (the annotated tag's subject and body) to FILE
#   release-check.sh digest FILE...            prints "<sha256>  <name>" per file
#   release-check.sh digests DIR               the same for every file in DIR (a job output)
#   release-check.sh artifacts DIR VERSION     DIR holds exactly the six build artifacts of VERSION and their sha256 equals
#                                              $EXPECTED_DIGESTS (what the build job recorded): artifact substitution check
#   release-check.sh sums DIR                  writes DIR/SHA256SUMS.txt over every other file of DIR
#   release-check.sh signed DIR                DIR's files and sha256 equal $EXPECTED_DIGESTS (what the sign job recorded)
#   release-check.sh verify DIR TAG FINORA_SIGN
#                                              the whole verification of a signed release folder (see verify_release)
set -euo pipefail
export LC_ALL=C

readonly MANIFEST=finora-update.txt
readonly SIGNATURE=finora-update.txt.minisig
readonly SUMS=SHA256SUMS.txt
readonly CARGO_TOML=rust/apps/finora/Cargo.toml
readonly KEYS_PATH=tools/finora-mcp/updsig/keys.txt
readonly TAG_RE='^v[0-9]+\.[0-9]+\.[0-9]+$'
# No Finora release is older than this; tags below it (other products' tags) are ignored as "previous" and refused as a release.
readonly MIN_VERSION=0.1.0
# The version of the first signed Finora release. With no previous v* tag a release must carry exactly this version. The override
# exists for scripts/release-e2e.sh only and is ignored in GitHub Actions.
if [ "${GITHUB_ACTIONS:-}" = true ]; then FIRST_VERSION=$MIN_VERSION; else FIRST_VERSION="${FINORA_FIRST_VERSION:-$MIN_VERSION}"; fi
readonly FIRST_VERSION

fail() { echo "release-check: $*" >&2; exit 1; }

# Temporary files and folders, removed when the script ends.
TMPS=()
trap 'rm -rf ${TMPS[@]+"${TMPS[@]}"}' EXIT
# tmpfile VAR: VAR names a new empty temporary file (not a subshell, so the list is kept).
tmpfile() { printf -v "$1" '%s' "$(mktemp)"; TMPS+=("${!1}"); }

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$@"; else shasum -a 256 "$@"; fi
}

# "<sha256>  <name>" for each file, names without a folder.
digest_files() {
  local f
  for f in "$@"; do
    [ -f "$f" ] && [ ! -L "$f" ] || fail "$f is not a regular file"
    printf '%s  %s\n' "$(sha256 "$f" | cut -d ' ' -f 1)" "$(basename "$f")"
  done
}

digests_of_dir() {
  local dir=$1 f
  local -a files=()
  for f in "$dir"/* "$dir"/.[!.]*; do
    [ -e "$f" ] || [ -L "$f" ] || continue
    [ -f "$f" ] && [ ! -L "$f" ] || fail "$f is not a regular file"
    files+=("$f")
  done
  [ "${#files[@]}" -gt 0 ] || fail "$dir is empty"
  digest_files "${files[@]}" | sort -k 2
}

# version_lt A B: A is a lower x.y.z than B.
version_lt() { [ "$1" != "$2" ] && [ "$(printf '%s\n%s\n' "$1" "$2" | sort -V | head -n 1)" = "$1" ]; }

tag_name() {
  [[ ${1:-} =~ $TAG_RE ]] || fail "the tag name must be vX.Y.Z, got a different one"
  ! version_lt "${1#v}" "$MIN_VERSION" || fail "the tag name must be vX.Y.Z, and not older than v$MIN_VERSION"
}

# The release tags (vX.Y.Z, not older than MIN_VERSION), one per line.
release_tags() {
  local t
  while IFS= read -r t; do
    [[ $t =~ $TAG_RE ]] || continue
    ! version_lt "${t#v}" "$MIN_VERSION" || continue
    printf '%s\n' "$t"
  done < <(git tag -l 'v*')
}

check_source() {
  local tag=$1 head tag_commit want have firstparent other
  tag_name "$tag"
  head=$(git rev-parse HEAD)
  tag_commit=$(git rev-parse "refs/tags/$tag^{commit}") || fail "no tag $tag in this checkout"
  [ "$head" = "$tag_commit" ] || fail "the checkout is not the commit of $tag"
  # On main means on its first-parent history: a commit inside a merged pull request branch is not a release.
  tmpfile firstparent
  git rev-list --first-parent refs/remotes/origin/main > "$firstparent"
  grep -qx "$head" "$firstparent" || fail "the commit of $tag is not on main (first-parent history of origin/main)"
  # No release from an older line: a higher tag means this one would be a downgrade for those who have the higher one.
  while IFS= read -r other; do
    ! version_lt "${tag#v}" "${other#v}" || fail "the higher tag $other exists: no release from an older line"
  done < <(release_tags)
  want=${tag#v}
  have=$(sed -n 's/^version = "\(.*\)"/\1/p' "$CARGO_TOML" | head -n 1)
  [ "$have" = "$want" ] || fail "the tag is for $want, but $CARGO_TOML says ${have:-nothing}"
  echo "source ok: $tag, on main, version $want"
}

# The expected digests come from a job output: accept only lines of the exact shape (a name is a plain file name).
expected_digests() {
  local text=${EXPECTED_DIGESTS:-}
  [ -n "$text" ] || fail "EXPECTED_DIGESTS is empty"
  printf '%s\n' "$text" | grep -v '^$' | sort -k 2 > "$1"
  grep -qvE '^[0-9a-f]{64}  [A-Za-z0-9._-]+$' "$1" && fail "EXPECTED_DIGESTS has a line of the wrong shape"
  [ "$(cut -d ' ' -f 3 "$1" | sort | uniq -d | wc -l)" -eq 0 ] || fail "EXPECTED_DIGESTS lists a name twice"
  return 0
}

compare_to_expected() {
  local dir=$1 what=$2 want actual
  tmpfile want; tmpfile actual
  expected_digests "$want"
  digests_of_dir "$dir" > "$actual"
  diff -u "$want" "$actual" || fail "$what: the files are not the ones that were recorded (substituted, missing or extra files)"
}

# The files the build job must produce for a version: one archive per target.
build_names() {
  local os arch
  for os in linux macos windows; do
    for arch in arm64 x64; do
      echo "Finora-$1-$os-$arch.tar.gz"
    done
  done | sort
}

check_artifacts() {
  local dir=$1 version=$2 names have
  tag_name "v$version"
  names=$(build_names "$version")
  # shellcheck disable=SC2012 # names are checked against the plain-name list below
  have=$(ls -A "$dir" | sort)
  [ "$have" = "$names" ] || fail "the downloaded artifacts are not exactly: $(echo "$names" | tr "\n" " ")"
  compare_to_expected "$dir" "build artifacts"
  echo "artifacts ok: ${dir}"
}

write_sums() {
  local dir=$1 sums
  [ ! -e "$dir/$SUMS" ] || fail "$dir/$SUMS exists already"
  tmpfile sums
  digests_of_dir "$dir" > "$sums"
  cp "$sums" "$dir/$SUMS"
}

# SHA256SUMS.txt must be exactly what write_sums makes from the other files (it is for people, but it must not lie).
check_sums() {
  local dir=$1 want
  [ -f "$dir/$SUMS" ] || fail "$SUMS is missing"
  tmpfile want
  digests_of_dir "$dir" | grep -v "  $SUMS\$" > "$want"
  diff -u "$want" "$dir/$SUMS" || fail "$SUMS does not match the files"
}

# The highest vX.Y.Z tag that is lower than $1 (nothing if there is none).
previous_tag() {
  local tag=$1 cand best=""
  while IFS= read -r cand; do
    version_lt "${cand#v}" "${tag#v}" || continue
    if [ -z "$best" ] || [ "$(printf '%s\n%s\n' "$best" "$cand" | sort -V | tail -n 1)" = "$cand" ]; then
      best=$cand
    fi
  done < <(release_tags)
  printf '%s' "$best"
}

# 1. the signature verifies against the keys built into FINORA_SIGN (the tag's keys.txt), every file of the manifest is there with
#    its size and hash, the folder holds nothing else (SHA256SUMS.txt aside) and the manifest is for exactly this tag's version;
# 2. SHA256SUMS.txt matches the files;
# 3. the same against the keys.txt of the previous v* tag, read from the repository (tags are protected by a ruleset), never from
#    a release asset, and the version is newer than that tag's. With no previous tag this is the first signed release: it is said
#    in the log and the version must be FIRST_VERSION.
verify_release() {
  local dir=$1 tag=$2 bin=$3 version prev keys
  tag_name "$tag"
  version=${tag#v}
  [ -x "$bin" ] || fail "$bin is not an executable"
  [ -f "$dir/$MANIFEST" ] || fail "$MANIFEST is missing"
  [ -f "$dir/$SIGNATURE" ] || fail "$SIGNATURE is missing"
  local -a common=(verify -manifest "$dir/$MANIFEST" -sig "$dir/$SIGNATURE" -dir "$dir" -exact -extra "$SUMS" -version "$version")
  "$bin" "${common[@]}"
  check_sums "$dir"
  prev=$(previous_tag "$tag")
  if [ -z "$prev" ]; then
    echo "FIRST SIGNED RELEASE: there is no previous v* tag, so the previous-keys check is skipped on purpose"
    [ "$version" = "$FIRST_VERSION" ] || fail "with no previous tag the release must be version $FIRST_VERSION, not $version"
    return 0
  fi
  git merge-base --is-ancestor "refs/tags/$prev^{commit}" HEAD || fail "the previous tag $prev is not an ancestor of this commit"
  tmpfile keys
  git show "refs/tags/$prev:$KEYS_PATH" > "$keys" || fail "cannot read $KEYS_PATH at $prev"
  echo "previous release: $prev"
  "$bin" "${common[@]}" -pub "$keys" -newer-than "${prev#v}"
}

# The release notes: the subject and body of an ANNOTATED tag (a signature block is not part of either), never empty.
write_notes() {
  local tag=$1 out=$2 subject
  tag_name "$tag"
  [ "$(git cat-file -t "refs/tags/$tag")" = tag ] || fail "$tag is not an annotated tag (git tag -a)"
  subject=$(git tag -l --format='%(contents:subject)' "$tag")
  [ -n "${subject//[[:space:]]/}" ] || fail "the tag message is empty: it is the release notes"
  mkdir -p "$(dirname "$out")"
  { printf '%s\n\n' "$subject"; git tag -l --format='%(contents:body)' "$tag"; } > "$out"
}

usage() { sed -n '2,21p' "$0" | sed 's/^# \{0,1\}//' >&2; exit 2; }

[ $# -ge 1 ] || usage
cmd=$1; shift
case "$cmd" in
  tag-name) [ $# -eq 1 ] || usage; tag_name "$1" ;;
  source) [ $# -eq 1 ] || usage; check_source "$1" ;;
  notes) [ $# -eq 2 ] || usage; write_notes "$1" "$2" ;;
  digest) [ $# -ge 1 ] || usage; digest_files "$@" ;;
  digests) [ $# -eq 1 ] || usage; digests_of_dir "$1" ;;
  artifacts) [ $# -eq 2 ] || usage; check_artifacts "$1" "$2" ;;
  sums) [ $# -eq 1 ] || usage; write_sums "$1" ;;
  signed) [ $# -eq 1 ] || usage; compare_to_expected "$1" "signed release" ;;
  verify) [ $# -eq 3 ] || usage; verify_release "$1" "$2" "$3" ;;
  *) usage ;;
esac
