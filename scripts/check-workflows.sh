#!/usr/bin/env bash
# Static policy check of the workflow files (run in CI and locally): scripts/check-workflows.sh [workflow folder]
#
# Every workflow: each `uses:` is pinned to a full 40-hex commit SHA; no pull_request_target; no `secrets.` anywhere but the one
# line of the release workflow described next.
# release.yml: `permissions: {}` at the top and a permissions block per job (write only in publish, and only contents); the one
# secret reference is `FINORA_UPDATE_SIGNING_KEY: ${{ secrets.FINORA_UPDATE_SIGNING_KEY }}` in a step of job sign that runs
# `finora-sign ... sign` with `set +x`; `environment: release` on sign and nowhere else; triggers are tag pushes only; no actions/cache;
# no -allow-untrusted; every checkout has persist-credentials: false and every setup-go cache: false; no `${{ }}` inside a `run:`
# script (values reach scripts through env); the jobs build, sign, verify, publish with the needs chain notices -> build -> sign -> verify -> publish.
# Mutated copies of the workflow are tested in scripts/release-e2e.sh. Needs bash and awk only.
set -euo pipefail

dir=${1:-.github/workflows}
shopt -s nullglob
files=("$dir"/*.yml "$dir"/*.yaml)
[ "${#files[@]}" -gt 0 ] || { echo "check-workflows: no workflow files in $dir" >&2; exit 1; }

awk '
function err(msg) { printf "%s:%d: %s\n", file, FNR, msg; bad++ }
function endjob(   j) {
  if (job == "") return
  if (release && !(job in perm)) err("job " job " has no permissions block")
  job = ""
}
BEGIN { bad = 0 }
FNR == 1 {
  endjob()
  file = FILENAME; sub(/.*\//, "", file)
  release = (file == "release.yml"); if (release) releaseSeen = 1
  injobs = 0; inon = 0; inrun = 0; instep = 0; job = ""
}
{
  line = $0
  indent = match(line, /[^ ]/) - 1
  if (indent < 0) { if (inrun) next; indent = 0 }
  code = line; sub(/^[ ]+/, "", code)
  if (code ~ /^#/) next
  sub(/[ ]+#.*$/, "", code)
  if (code == "") next

  # Leaving a run script: a line that is not indented deeper than the key.
  if (inrun && indent <= runindent) inrun = 0
  if (inrun) {
    if (release && code ~ /\$\{\{/) err("an expression inside a run script (pass it through env)")
  }

  if (code ~ /uses:/ && !inrun) {
    v = code; sub(/.*uses:[ ]*/, "", v)
    n = split(v, parts, "@")
    if (n != 2 || length(parts[2]) != 40 || parts[2] !~ /^[0-9a-f]+$/ || parts[1] !~ /^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.\/-]+$/) err("uses: is not pinned to a full commit SHA: " v)
    if (release) {
      if (v ~ /^actions\/cache/) err("actions/cache in the release workflow")
      if (v ~ /^actions\/checkout@/) checkouts++
      if (v ~ /^actions\/setup-go@/) setupgo++
    }
  }
  if (code ~ /pull_request_target/) err("pull_request_target")
  if (code ~ /persist-credentials: false/ && release) persist++
  if (code ~ /^cache: false/ && release) nocache++
  if (code ~ /^environment:/) {
    if (!(release && job == "sign" && code == "environment: release")) err("environment is only allowed as `environment: release` on job sign of release.yml")
    else envrelease++
  }
  if (!inrun && (code ~ /secrets\./ || code ~ /FINORA_UPDATE_SIGNING_KEY/)) {
    if (code ~ /secrets\./) nsecret++
    if (!release || job != "sign") err("a secret outside job sign of release.yml")
    else if (!instep || line != "          FINORA_UPDATE_SIGNING_KEY: ${{ secrets.FINORA_UPDATE_SIGNING_KEY }}") err("the signing key must be exactly the step-level env line of a step of job sign")
    else secretstep = 1
  }

  if (release) {
    if (code ~ /allow-untrusted/) err("-allow-untrusted in the release workflow")
    if (code ~ /github\.event|head_ref|inputs\./) err("an event or input value in the release workflow")
    if (indent == 0 && code ~ /^permissions:/) { if (line == "permissions: {}") topperm = 1; else err("top-level permissions must be {}") }
    if (indent == 0 && code ~ /^on:/) { inon = 1; onkeys = 0; next }
    if (indent == 0 && code !~ /^on:/) inon = 0
    if (inon) {
      if (indent == 2 && code != "push:") err("trigger " code ": only push of tags is allowed")
      if (indent == 4 && code != "tags:") err("push may only filter tags")
      if (indent == 2 && code == "push:") pushseen = 1
    }
  }

  if (indent == 0) { injobs = (code == "jobs:") ; endjob() }
  if (injobs && indent == 2 && code ~ /^[A-Za-z0-9_-]+:$/) {
    endjob(); instep = 0
    job = code; sub(/:$/, "", job); jobs[job] = 1
  }
  if (release && injobs && job != "") {
    if (indent == 4 && code ~ /^permissions:/) perm[job] = 1
    if (indent == 4 && code ~ /^needs:/) { needs[job] = code; sub(/^needs:[ ]*/, "", needs[job]) }
    if (code ~ /: write$/ && !(job == "publish" && code == "contents: write")) err("a write permission outside publish contents")
    if (indent == 6 && code ~ /^- /) instep = 1
    if (indent == 4 && code !~ /^steps:/) instep = 0
  }
  if (release && code ~ /^run:|^- run:/ && !inrun) {
    v = code; sub(/^(- )?run:[ ]*/, "", v)
    if (v ~ /^[|>]/) { inrun = 1; runindent = indent + (code ~ /^- / ? 2 : 0) }
    else if (v ~ /\$\{\{/) err("an expression inside a run script (pass it through env)")
  }
  if (release && instep && job == "sign" && code ~ /finora-sign/ && code ~ / sign / ) { signline = 1 }
  if (release && job == "sign" && code ~ /^set \+x$/) setplus = 1
}
END {
  endjob()
  if (!releaseSeen) { print "release.yml is missing"; bad++ }
  if (releaseSeen) {
    if (!topperm) { print "release.yml: no top-level `permissions: {}`"; bad++ }
    if (!pushseen) { print "release.yml: no push trigger"; bad++ }
    if (envrelease != 1) { print "release.yml: `environment: release` must be on exactly one job (sign)"; bad++ }
    if (nsecret != 1 || !secretstep) { print "release.yml: the signing secret must be referenced exactly once, in a step of job sign"; bad++ }
    if (!signline || !setplus) { print "release.yml: the sign job must run finora-sign sign with set +x"; bad++ }
    if (persist != checkouts) { print "release.yml: every actions/checkout needs persist-credentials: false"; bad++ }
    if (nocache != setupgo) { print "release.yml: every actions/setup-go needs cache: false"; bad++ }
    split("notices build sign verify publish", want, " ")
    for (i in want) if (!(want[i] in jobs)) { print "release.yml: job " want[i] " is missing"; bad++ }
    if (needs["build"] != "notices" || needs["sign"] != "build" || needs["verify"] != "sign" || needs["publish"] != "[sign, verify]") { print "release.yml: the needs chain must be notices -> build -> sign -> verify -> publish"; bad++ }
  }
  if (nsecret > 1) { print "secrets. is used more than once"; bad++ }
  exit bad > 0
}' "${files[@]}"
echo "check-workflows: ok (${#files[@]} files)"
