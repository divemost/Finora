"""Policy check of the workflow files (called by scripts/check-workflows.sh, which supplies the verified PyYAML).

    python3 -I check-workflows.py PYYAML_LIB_DIR WORKFLOW_DIR

The files are parsed with PyYAML (anchors expanded in the data, anchors and aliases themselves refused in release.yml, duplicate keys
refused everywhere) and then checked against an allow-list, not searched for bad words. See docs/release-signing.md.
"""
import os
import re
import sys

sys.path.insert(0, sys.argv[1])
import yaml  # noqa: E402  (the vendored, hash-checked copy)

SHA_USE = re.compile(r"^actions/[A-Za-z0-9_.-]+(/[A-Za-z0-9_./-]+)?@[0-9a-f]{40}$")
SECRETS = re.compile(r"secrets", re.I)
KEY_NAME = "FINORA_UPDATE_SIGNING_KEY"
KEY_LINE = "${{ secrets.FINORA_UPDATE_SIGNING_KEY }}"
RUNS_ON = re.compile(r"^(ubuntu|windows|macos)-[A-Za-z0-9.]+(-[A-Za-z0-9.]+)*$")
TARGETS = ["linux-arm64", "linux-x64", "macos-arm64", "macos-x64", "windows-arm64", "windows-x64"]
RELEASE_ACTIONS = {"actions/checkout", "actions/setup-go", "actions/upload-artifact", "actions/download-artifact"}

problems = []


def err(file, msg):
    problems.append(f"{file}: {msg}")


def strings(data):
    """Every key and every string value of a loaded document."""
    if isinstance(data, dict):
        for k, v in data.items():
            if isinstance(k, str):
                yield k
            yield from strings(v)
    elif isinstance(data, list):
        for v in data:
            yield from strings(v)
    elif isinstance(data, str):
        yield data


def get(node, key):
    if isinstance(node, yaml.MappingNode):
        for k, v in node.value:
            if isinstance(k, yaml.ScalarNode) and k.value == key:
                return v
    return None


def duplicate_keys(file, node):
    if isinstance(node, yaml.MappingNode):
        seen = set()
        for k, v in node.value:
            if isinstance(k, yaml.ScalarNode):
                if k.value in seen:
                    err(file, f"key {k.value!r} twice in one mapping")
                seen.add(k.value)
            duplicate_keys(file, v)
    elif isinstance(node, yaml.SequenceNode):
        for v in node.value:
            duplicate_keys(file, v)


def check_permissions(file, where, node, write_ok):
    """Block style, plain scalars, read or none; `contents: write` only where write_ok. `{}` is accepted when it is empty."""
    if node is None:
        return
    if not isinstance(node, yaml.MappingNode):
        err(file, f"{where}: permissions must be a block mapping of read or none (no read-all, write-all or other scalar)")
        return
    if not node.value:
        return
    if node.flow_style:
        err(file, f"{where}: permissions must be in block style")
    for k, v in node.value:
        ok = isinstance(v, yaml.ScalarNode) and v.style is None and v.tag == "tag:yaml.org,2002:str"
        if not ok:
            err(file, f"{where}: permission {k.value!r} must be a plain read or none")
        elif v.value in ("read", "none"):
            pass
        elif v.value == "write" and k.value == "contents" and write_ok:
            pass
        else:
            err(file, f"{where}: permission {k.value}: {v.value} is not allowed")


def check_uses(file, where, uses, release):
    if not isinstance(uses, str) or not SHA_USE.match(uses):
        err(file, f"{where}: uses: {uses!r} must be an actions/ action pinned to a full 40-hex commit SHA")
        return
    if release and uses.split("@")[0].split("/")[0:2] and "/".join(uses.split("@")[0].split("/")[:2]) not in RELEASE_ACTIONS:
        err(file, f"{where}: {uses.split('@')[0]} is not one of the actions the release workflow may use")


def check_common(file, text, data, root):
    duplicate_keys(file, root)
    for s in strings(data):
        if "FINORA_FIRST_VERSION" in s:
            err(file, "FINORA_FIRST_VERSION in a workflow (it is a test-only override)")
    jobs = data.get("jobs") or {}
    on = data.get(True, data.get("on"))
    if isinstance(on, dict) and "pull_request_target" in on or on == "pull_request_target":
        err(file, "pull_request_target")
    check_permissions(file, "top level", get(root, "permissions"), False)
    jobs_node = get(root, "jobs")
    for name, job in jobs.items():
        if not isinstance(job, dict):
            err(file, f"job {name} is not a mapping")
            continue
        if "uses" in job:
            err(file, f"job {name}: a job with uses: (reusable workflow) is not allowed")
        if "secrets" in job:
            err(file, f"job {name}: secrets: is not allowed")
        check_permissions(file, f"job {name}", get(get(jobs_node, name), "permissions"), file == "release.yml" and name == "publish")
        for i, step in enumerate(job.get("steps") or []):
            if "uses" in step:
                check_uses(file, f"job {name}, step {i + 1}", step["uses"], False)
    return jobs


def step_b_candidates(jobs):
    for jname, job in jobs.items():
        for i, step in enumerate(job.get("steps") or []):
            env = step.get("env")
            if isinstance(env, dict) and KEY_NAME in env:
                yield jname, i, step


def check_other(file, data, jobs):
    for s in strings(data):
        if SECRETS.search(s) or KEY_NAME in s:
            err(file, f"secrets or the signing key referenced outside release.yml: {s[:60]!r}")


def check_release(file, text, data, root):
    # No anchors or aliases: the same text must be what it looks like.
    for ev in yaml.parse(text, Loader=yaml.SafeLoader):
        if isinstance(ev, yaml.AliasEvent) or getattr(ev, "anchor", None):
            err(file, "YAML anchors and aliases are not allowed in the release workflow")
            break
    on = data.get(True, data.get("on"))
    if on != {"push": {"tags": ["v*"]}}:
        err(file, "the only trigger is `push: tags: ['v*']`")
    top = get(root, "permissions")
    if not (isinstance(top, yaml.MappingNode) and not top.value):
        err(file, "top-level permissions must be exactly {}")
    if set(data) - {"name", True, "on", "permissions", "concurrency", "env", "jobs"}:
        err(file, "unexpected top-level keys: " + ", ".join(sorted(map(str, set(data) - {"name", True, "on", "permissions", "concurrency", "env", "jobs"}))))
    jobs = data["jobs"]
    jobs_node = get(root, "jobs")
    want = ["notices"] + [f"build-{t}" for t in TARGETS] + ["sign", "verify", "publish"]
    if sorted(jobs) != sorted(want):
        err(file, f"the jobs must be exactly: {', '.join(want)}")
        return
    needs = {j: sorted([v["needs"]] if isinstance(v.get("needs"), str) else v.get("needs", [])) for j, v in jobs.items()}
    chain = {"notices": [], "sign": sorted(f"build-{t}" for t in TARGETS), "verify": ["sign"], "publish": ["sign", "verify"]}
    chain.update({f"build-{t}": ["notices"] for t in TARGETS})
    if needs != chain:
        err(file, "the needs chain must be notices -> build-* (six) -> sign -> verify -> publish")

    secret_steps = list(step_b_candidates(jobs))
    for jname, job in jobs.items():
        w = f"job {jname}"
        if "if" in job:
            err(file, f"{w}: no job-level if")
        if "uses" in job or "secrets" in job or "strategy" in job or "container" in job or "services" in job or "continue-on-error" in job:
            err(file, f"{w}: uses, secrets, strategy (matrix), container, services and continue-on-error are not allowed")
        ro = job.get("runs-on")
        if not isinstance(ro, str) or not RUNS_ON.match(ro):
            err(file, f"{w}: runs-on must be a GitHub-hosted ubuntu-*, windows-* or macos-* label, got {ro!r}")
        perm = get(get(jobs_node, jname), "permissions")
        if perm is None:
            err(file, f"{w}: it needs its own permissions block")
        pdata = job.get("permissions")
        if jname == "publish":
            if pdata != {"contents": "write"}:
                err(file, f"{w}: permissions must be exactly contents: write")
        elif pdata != {"contents": "read"}:
            err(file, f"{w}: permissions must be exactly contents: read")
        if (job.get("environment") == "release") != (jname == "sign") or ("environment" in job and job["environment"] != "release"):
            err(file, f"{w}: `environment: release` belongs on sign and nowhere else")
        if jname != "notices" and (job.get("env") or {}).get("RELEASE_TAG") != "${{ github.ref_name }}":
            err(file, f"{w}: env RELEASE_TAG must be ${{{{ github.ref_name }}}}")
        steps = job.get("steps") or []
        if not steps or steps[0].get("name") != "Check the tag name":
            err(file, f"{w}: the first step must be `Check the tag name`")
        for i, step in enumerate(steps):
            sw = f"{w}, step {i + 1}"
            if "if" in step or "continue-on-error" in step:
                err(file, f"{sw}: if: and continue-on-error: are not allowed")
            if "run" in step and "${{" in step["run"]:
                err(file, f"{sw}: ${{{{ }}}} inside a run script (pass the value through env)")
            for s in strings(step):
                if re.search(r"always\(\)|failure\(\)|cancelled\(\)|github\.event|head_ref|inputs\.", s):
                    err(file, f"{sw}: always()/failure()/cancelled(), event values and inputs are not allowed")
            uses = step.get("uses")
            if uses is None:
                continue
            check_uses(file, sw, uses, True)
            action = uses.split("@")[0]
            with_ = step.get("with") or {}
            if action == "actions/checkout" and with_.get("persist-credentials") is not False:
                err(file, f"{sw}: every actions/checkout needs `persist-credentials: false` in its own with:")
            if action == "actions/setup-go" and with_.get("cache") is not False:
                err(file, f"{sw}: every actions/setup-go needs `cache: false`")
            if action == "actions/download-artifact" and (not isinstance(with_.get("name"), str) or set(with_) - {"name", "path"}):
                err(file, f"{sw}: download-artifact by exact name only (no pattern, no merge-multiple)")
    # The artifacts: each build job uploads its own name; sign downloads exactly those six by name and compares each job's output.
    for t in TARGETS:
        job = jobs[f"build-{t}"]
        if job.get("outputs") != {"digests": "${{ steps.digests.outputs.digests }}"}:
            err(file, f"build-{t}: the only output must be digests from steps.digests")
        names = [(s.get("with") or {}).get("name") for s in job["steps"] if str(s.get("uses", "")).startswith("actions/upload-artifact@")]
        if names != [f"build-{t}"]:
            err(file, f"build-{t}: it must upload exactly one artifact, build-{t}")
        if (job.get("env") or {}).get("FINORA_DIST") != "1" or (job.get("env") or {}).get("TARGET") != t:
            err(file, f"build-{t}: env FINORA_DIST must be '1' and TARGET {t}")
        if job.get("environment") or any("dev-start" in str(s.get("run", "")) for s in job["steps"]):
            err(file, f"build-{t}: no environment and no dev-start build")
    sign = jobs["sign"]
    downs = [(s.get("with") or {}).get("name") for s in sign["steps"] if str(s.get("uses", "")).startswith("actions/download-artifact@")]
    if sorted(map(str, downs)) != sorted(f"build-{t}" for t in TARGETS):
        err(file, "sign must download exactly the six build artifacts, each by its name")
    expected = [s for s in sign["steps"] if (s.get("env") or {}).get("EXPECTED_DIGESTS")]
    want_lines = sorted(f"${{{{ needs.build-{t}.outputs.digests }}}}" for t in TARGETS)
    if len(expected) != 1 or sorted(x.strip() for x in expected[0]["env"]["EXPECTED_DIGESTS"].split("\n") if x.strip()) != want_lines:
        err(file, "sign must compare the artifacts with the digests output of each of the six build jobs")
    for jn in ("verify", "publish"):
        d = [(s.get("with") or {}).get("name") for s in jobs[jn]["steps"] if str(s.get("uses", "")).startswith("actions/download-artifact@")]
        if sorted(map(str, d)) != sorted(["signed-release"] if jn == "verify" else ["signed-release", "release-notes"]):
            err(file, f"{jn}: it downloads the wrong artifacts")

    # The one secret: step B of sign.
    if len(secret_steps) != 1 or secret_steps[0][0] != "sign":
        err(file, "the signing key must be in exactly one step, in job sign")
    for jname, i, step in secret_steps[:1]:
        where = f"job {jname}, step {i + 1} (step B)"
        if set(step) != {"name", "env", "run"} or step["env"] != {KEY_NAME: KEY_LINE}:
            err(file, f"{where}: it may have only name, run and env with exactly {KEY_NAME}: {KEY_LINE}")
        run = step.get("run", "")
        if not re.search(r"finora-sign\"? sign ", run) or not re.search(r"^set \+x$", run, re.M):
            err(file, f"{where}: it must run finora-sign sign after `set +x`")
        if re.search(r"\b(echo|printf|tee|cat|env|printenv|declare|export|set -x|xtrace)\b|GITHUB_(ENV|OUTPUT|STEP_SUMMARY|PATH)|allow-untrusted|" + KEY_NAME, run):
            err(file, f"{where}: it must not print, export or write the key, nor use -allow-untrusted")
    # The key and the word secrets appear nowhere else.
    for jname, job in jobs.items():
        for i, step in enumerate(job.get("steps") or []):
            is_b = (jname, i) in [(j, k) for j, k, _ in secret_steps]
            for k, v in (step.items() if isinstance(step, dict) else []):
                if is_b and k == "env":
                    continue
                for s in strings({k: v}):
                    if SECRETS.search(s) or KEY_NAME in s:
                        err(file, f"job {jname}, step {i + 1}: secrets or the signing key outside step B ({s[:50]!r})")
    for s in strings({k: v for k, v in data.items() if k != "jobs"}):
        if SECRETS.search(s) or KEY_NAME in s:
            err(file, "secrets or the signing key outside the jobs")
    for jname, job in jobs.items():
        for k, v in job.items():
            if k != "steps":
                for s in strings({k: v}):
                    if SECRETS.search(s) or KEY_NAME in s:
                        err(file, f"job {jname}: secrets or the signing key outside a step ({s[:50]!r})")


def main():
    folder = sys.argv[2]
    names = sorted(n for n in os.listdir(folder) if n.endswith((".yml", ".yaml")))
    if "release.yml" not in names:
        err(folder, "release.yml is missing")
    for name in names:
        text = open(os.path.join(folder, name), encoding="utf-8").read()
        try:
            root = yaml.compose(text, Loader=yaml.SafeLoader)
            data = yaml.safe_load(text)
        except yaml.YAMLError as e:
            err(name, f"not valid YAML: {e}")
            continue
        if not isinstance(data, dict) or not isinstance(data.get("jobs"), dict):
            err(name, "no jobs")
            continue
        jobs = check_common(name, text, data, root)
        if name == "release.yml":
            check_release(name, text, data, root)
        else:
            check_other(name, data, jobs)
    for p in problems:
        print(p)
    if problems:
        sys.exit(1)
    print(f"check-workflows: ok ({len(names)} files)")


main()
