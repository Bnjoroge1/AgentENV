#!/usr/bin/env python3
"""Discover pinned upstream releases and gate tracker pull requests.

Discovery is read-only unless --publish is given. Publication uses only the
workflow's github.token, never pushes changes to protected paths, and refuses
upstream owners.

Provenance-only report PRs carry one record and no code: their tree is the
target base plus that record, and the base is their only parent. They are opened
for release statuses that need a human decision (merge conflicts, protected
paths, no common ancestor, and Firecracker ports). Clean AgentENV integrations
are the only PRs that contain upstream commits.

--safety-check verifies one tracker pull request from GITHUB_EVENT_PATH and must
run from the trusted base checkout.
"""
import argparse
import base64
import fnmatch
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import tomllib
import urllib.error
import urllib.parse
import urllib.request

ROOT = Path(__file__).resolve().parents[2]
CONFIG = ROOT / ".github/upstream-tracker.json"
BASELINES = ROOT / ".github/upstream-tracker-baselines.json"
PREFIX = ".github/upstream-releases/"
BRANCH_PREFIX = "upstream-release/"
FORK_REPOSITORY = "preloopdev/firecracker"
LIFECYCLE_JOB = "coexistence"
LIFECYCLE_CHECK_NAMES = frozenset({LIFECYCLE_JOB, "Firecracker runtime coexistence"})
UPSTREAM_OWNERS = frozenset({"kvcache-ai", "firecracker-microvm"})
REPORT_REVIEW = "requires-manual-review"
# Statuses whose PRs carry only the provenance record. Their tree must equal the base tree.
REPORT_STATUSES = frozenset({"merge-conflicts", REPORT_REVIEW, "requires-fork-integration"})
TITLE_SUFFIX = {
    "integrated": "",
    "merge-conflicts": " [report: merge conflicts, no code]",
    REPORT_REVIEW: " [report: manual review, no code]",
    "requires-fork-integration": " [provenance only, no code]",
}
# Automation never publishes these paths and the gate rejects them. They control
# CI, release automation, or the harness that judges a candidate.
PROTECTED_PATTERNS = (
    ".github/*",
    "scripts/*",
    "Makefile",
    "*/Makefile",
    "tests/*",
    "*/tests/*",
    "e2e/*",
    "*/e2e/*",
    "*/e2e-tests/*",
)
ASSET_FIELDS = ("id", "name", "size", "digest", "updated_at", "browser_download_url")
SHA = re.compile(r"[0-9a-f]{40}")
FORK_RUNTIME_URL = re.compile(
    r"https://github\.com/preloopdev/firecracker/releases/download/([^/]+)/([^/]+\.tgz)")


class GateError(RuntimeError):
    """A tracker pull request or its pinned provenance failed verification."""


def encoded(value):
    return urllib.parse.quote(value, safe="")


def ref_path(value):
    return urllib.parse.quote(value, safe="/")


def is_protected(path):
    return any(fnmatch.fnmatchcase(path, pattern) for pattern in PROTECTED_PATTERNS)


def describe(error):
    return f"{type(error).__name__}: {error}"


def quote(text):
    return "`" + str(text).replace("`", "'") + "`"


class GitHub:
    def __init__(self, token=None):
        self.token = token

    def request(self, path, method="GET", data=None):
        headers = {"Accept": "application/vnd.github+json", "X-GitHub-Api-Version": "2022-11-28"}
        if self.token:
            headers["Authorization"] = "Bearer " + self.token
        body = None
        if data is not None:
            body = json.dumps(data).encode()
            headers["Content-Type"] = "application/json"
        request = urllib.request.Request("https://api.github.com/" + path, body, headers, method=method)
        with urllib.request.urlopen(request, timeout=60) as response:
            return json.load(response)

    def pages(self, path, key=None):
        separator = "&" if "?" in path else "?"
        page = 1
        while True:
            body = self.request(f"{path}{separator}per_page=100&page={page}")
            rows = body[key] if key else body
            yield from rows
            if len(rows) < 100:
                return
            page += 1

    def commit(self, repository, tag):
        obj = self.request(f"repos/{repository}/git/ref/tags/{encoded(tag)}")["object"]
        seen = set()
        while obj["type"] == "tag":
            if obj["sha"] in seen:
                raise ValueError("cyclic annotated tag")
            seen.add(obj["sha"])
            obj = self.request(f"repos/{repository}/git/tags/{obj['sha']}")["object"]
        if obj["type"] != "commit" or not SHA.fullmatch(obj["sha"]):
            raise ValueError("release tag does not resolve to a commit")
        return obj["sha"]


def identity_pin(source, label):
    """The reviewed commit that trusted config pins for a fork patch line, or None when none is pinned."""
    return (source.get("identity_pins") or {}).get(label)


def is_full_sha(value):
    return isinstance(value, str) and SHA.fullmatch(value) is not None


def identity_provenance(api, source, label):
    """A pinned patch line is its trusted commit and nothing else. Release metadata is never identity."""
    pin = identity_pin(source, label)
    if pin is None:
        raise ValueError(f"no identity is pinned for {label}")
    commit = pin["commit"]
    if not is_full_sha(commit) or api.request(f"repos/{source['repository']}/commits/{commit}")["sha"] != commit:
        raise ValueError(f"pinned commit for {label} does not exist in {source['repository']}")
    return {"repository": source["repository"], "identity": label, "sha": commit}


def record_name(source_key, pin):
    """The record and branch name: a release id and fingerprint, or the label and fingerprint for a patch line."""
    if "identity" in pin:
        return f"{source_key}/identity-{pin['identity']}-{fingerprint(pin)}"
    return f"{source_key}/{pin['release_id']}-{fingerprint(pin)}"


def provenance(api, source, release):
    assets = sorted(({field: asset.get(field) for field in ASSET_FIELDS} for asset in release["assets"]),
                    key=lambda asset: asset["id"])
    return {
        "repository": source["repository"],
        "release_id": release["id"],
        "tag": release["tag_name"],
        "published_at": release["published_at"],
        "url": release["html_url"],
        "sha": api.commit(source["repository"], release["tag_name"]),
        "assets": assets,
    }


def fingerprint(record):
    canonical = json.dumps(record, sort_keys=True, separators=(",", ":"))
    return hashlib.sha256(canonical.encode()).hexdigest()[:20]


class Repository:
    """Git object plumbing only: nothing is checked out, built, or hook-executed."""

    def __init__(self, directory, token):
        self.directory = directory
        self.env = os.environ.copy()
        self.env.update({
            "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull, "GIT_TERMINAL_PROMPT": "0",
            "GIT_AUTHOR_NAME": "Upstream release tracker", "GIT_COMMITTER_NAME": "Upstream release tracker",
            "GIT_AUTHOR_EMAIL": "upstream-tracker@users.noreply.github.com",
            "GIT_COMMITTER_EMAIL": "upstream-tracker@users.noreply.github.com",
        })
        if token:
            # The credential is scoped to github.com and never placed in a URL or argv.
            credential = base64.b64encode(f"x-access-token:{token}".encode()).decode()
            self.env.update({"GIT_CONFIG_COUNT": "1", "GIT_CONFIG_KEY_0": "http.https://github.com/.extraheader",
                             "GIT_CONFIG_VALUE_0": "AUTHORIZATION: basic " + credential})
        self.git("init", "--bare", ".")

    def git(self, *args, data=None, check=True, env=None):
        result = subprocess.run(["git", "-c", "core.hooksPath=/dev/null", *args], cwd=self.directory,
                                env=env or self.env, input=data, text=True, capture_output=True)
        if check and result.returncode:
            # stderr is omitted on purpose: transport diagnostics may echo credentials.
            raise RuntimeError(f"git {args[0]} failed (exit {result.returncode})")
        return result

    def fetch(self, repository, sha):
        self.git("fetch", "--no-tags", f"https://github.com/{repository}.git", sha)
        return self.git("rev-parse", "FETCH_HEAD").stdout.strip()

    def record(self, tree, path, record, parents):
        env = self.env | {"GIT_INDEX_FILE": str(Path(self.directory) / "tracker-index")}
        self.git("read-tree", tree, env=env)
        blob = self.git("hash-object", "-w", "--stdin",
                        data=json.dumps(record, indent=2, sort_keys=True) + "\n").stdout.strip()
        self.git("update-index", "--add", "--cacheinfo", "100644", blob, path, env=env)
        new_tree = self.git("write-tree", env=env).stdout.strip()
        arguments = ["commit-tree", new_tree]
        for parent in parents:
            arguments += ["-p", parent]
        return self.git(*arguments, data="Track pinned upstream release\n").stdout.strip()


def _review(base, paths, reason, conflicts=()):
    return {"status": REPORT_REVIEW, "tree": base, "parents": [base], "conflicts": list(conflicts),
            "paths": paths, "reason": reason}


def _conflicted_paths(lines):
    # merge-tree output: the tree id, then one conflicted path per line, then a blank line before messages.
    paths = []
    for line in lines[1:]:
        if not line:
            break
        paths.append(line)
    return paths


def plan_release(repo, base, source, pin):
    """Decide how a pinned release may enter the target. Never merges protected paths."""
    if not source["integrate"]:
        return {"status": "requires-fork-integration", "tree": base, "parents": [base],
                "conflicts": [], "paths": []}
    upstream = repo.fetch(source["repository"], pin["sha"])
    if upstream != pin["sha"]:
        raise RuntimeError("fetched source does not match the pinned SHA")
    lookup = repo.git("merge-base", base, upstream, check=False)
    if lookup.returncode == 1:
        return _review(base, [], "no common ancestor with the target base")
    if lookup.returncode != 0:
        raise RuntimeError("git merge-base failed")
    common = lookup.stdout.strip()
    if common == upstream:
        return {"status": "already-integrated", "tree": base, "parents": [base], "conflicts": [], "paths": []}
    touched = repo.git("diff-tree", "-r", "--name-only", "--no-renames", common, upstream).stdout.splitlines()
    protected = sorted(path for path in touched if is_protected(path))
    merged = repo.git("merge-tree", "--write-tree", "--name-only", base, upstream, check=False)
    if merged.returncode not in (0, 1):
        raise RuntimeError("git merge-tree failed")
    lines = merged.stdout.splitlines()
    conflicts = _conflicted_paths(lines) if merged.returncode == 1 else []
    if protected:
        # Conflicts are still reported so the operator sees the full picture; nothing from upstream is pushed.
        return _review(base, protected, "release changes protected paths", conflicts)
    if merged.returncode == 0:
        return {"status": "integrated", "tree": lines[0], "parents": [base, upstream], "conflicts": [], "paths": []}
    return {"status": "merge-conflicts", "tree": base, "parents": [base], "conflicts": conflicts, "paths": []}


def eligible_releases(api, source):
    releases = [release for release in api.pages(f"repos/{source['repository']}/releases")
                if not release["draft"] and not release["prerelease"]
                and release["published_at"] >= source["published_since"]]
    return sorted(releases, key=lambda release: (release["published_at"], release["id"]))


def same_source_identity(saved, record):
    """Branch recovery compares only the upstream identity, never base-dependent fields."""
    return saved.get("source_key") == record["source_key"] and saved.get("source") == record["source"]


def pr_title(record, pin):
    subject = f"identity {pin['identity']}" if "identity" in pin else f"release {pin['release_id']}"
    return (f"Track {record['source_key']} {subject} ({pin['sha'][:12]})"
            + TITLE_SUFFIX.get(record["integration"], ""))


def pr_body(record, path):
    pin = record["source"]
    integration = record["integration"]
    if "identity" in pin:
        source_line = (f"Source: {quote(pin['repository'])} pinned patch line {quote(pin['identity'])}, "
                       f"commit {quote(pin['sha'])}")
    else:
        source_line = (f"Source: {quote(pin['repository'])} release {quote(pin['tag'])} (id {pin['release_id']}), "
                       f"commit {quote(pin['sha'])}")
    lines = [
        f"Provenance: {quote(path)}",
        source_line,
        f"Integration: **{integration}**",
        "",
    ]
    if integration == "integrated":
        lines.append("This branch integrates the pinned upstream commit as a merge parent. Review it, then run the "
                     "lifecycle gate on this exact head.")
    else:
        lines.append("**No code included.** This branch adds one provenance record and nothing else. Upstream "
                     "content is not in this PR.")
        if record["paths"]:
            lines += ["", "Protected paths touched by the release (not merged here):"]
            lines += [f"- {quote(item)}" for item in record["paths"]]
        if record["conflicts"]:
            lines += ["", "Conflicts with the target base (not merged here):"]
            lines += [f"- {quote(item)}" for item in record["conflicts"]]
        if record.get("reason"):
            lines += ["", f"Reason: {record['reason']}."]
        lines.append("")
        if integration == REPORT_REVIEW:
            lines.append("Integrate by a separate, reviewed change from the target base. The safety gate rejects "
                         "any change beyond this provenance record in this PR.")
        elif integration == "merge-conflicts":
            lines.append("To resolve, merge the pinned commit into this branch, resolve each conflict, then set "
                         "`integration` to `integrated`.")
        else:
            lines.append("To resolve, port the required fork changes to preloopdev/firecracker, publish a "
                         "checksum-verified runtime, pin it, then set `integration` to `integrated`.")
    lines += ["", "Merging requires the Upstream release safety and Firecracker runtime coexistence checks to pass "
                  "on this exact head."]
    return "\n".join(lines) + "\n"


class Tracker:
    """Plans, and when publishing creates, one deterministic draft PR per pinned release."""

    def __init__(self, api, repo, target, base_ref, base_sha, existing, baselines, publish):
        self.api = api
        self.repo = repo
        self.target = target
        self.base_ref = base_ref
        self.base_sha = base_sha
        self.existing = existing
        self.baselines = baselines
        self.publish = publish

    def remote_url(self):
        return f"https://github.com/{self.target}.git"

    def release(self, name, source, release):
        if release["tag_name"] in (source.get("excluded_tags") or {}):
            # The tag names a line that is not a pinned identity (the nested-KVM build). It is never recorded.
            return {"source": name, "release_id": release["id"], "tag": release["tag_name"], "action": "excluded"}
        pin = provenance(self.api, source, release)
        if pin == self.baselines.get(name):
            return {"source": name, "release_id": pin["release_id"], "action": "deployed-baseline"}
        return self.plan(name, source, pin)

    def identity(self, name, source, label):
        return self.plan(name, source, identity_provenance(self.api, source, label))

    def plan(self, name, source, pin):
        key = record_name(name, pin)
        branch = BRANCH_PREFIX + key
        path = PREFIX + key + ".json"
        for pull in self.existing:
            head_repository = (pull["head"].get("repo") or {}).get("full_name", "")
            if pull["head"]["ref"] == branch and head_repository.lower() == self.target.lower():
                return {"source": name, "branch": branch, "action": "already-tracked", "pr": pull["html_url"]}
        if self.repo.git("cat-file", "-e", self.base_sha + ":" + path, check=False).returncode == 0:
            return {"source": name, "branch": branch, "action": "already-recorded"}
        result = plan_release(self.repo, self.base_sha, source, pin)
        status = result["status"]
        item = {"source": name, "branch": branch, "sha": pin["sha"], "integration": status,
                "conflicts": result["conflicts"], "paths": result["paths"]}
        item.update({field: pin[field] for field in ("release_id", "tag", "identity") if field in pin})
        if "reason" in result:
            item["reason"] = result["reason"]
        if status == "already-integrated":
            item["action"] = status
            return item
        if status in REPORT_STATUSES and (result["tree"] != self.base_sha or result["parents"] != [self.base_sha]):
            # Defense in depth: a report must never carry upstream content.
            raise RuntimeError("report PR would carry more than its provenance record")
        record = {"schema": 1, "source_key": name, "source": pin, "base_sha": self.base_sha,
                  "integration": status, "conflicts": result["conflicts"], "paths": result["paths"],
                  "reason": result.get("reason")}
        report = status in REPORT_STATUSES
        item["action"] = "create-report-pr" if report else "create-pr"
        if not self.publish:
            return item
        item["pr"] = self.publish_branch(branch, path, record, result, pin)
        item["action"] = "opened-report-pr" if report else "opened-pr"
        return item

    def publish_branch(self, branch, path, record, result, pin):
        commit = self.repo.record(result["tree"], path, record, result["parents"])
        remote = self.remote_url()
        try:
            current = self.api.request(f"repos/{self.target}/git/ref/heads/{ref_path(branch)}")["object"]["sha"]
        except urllib.error.HTTPError as error:
            if error.code != 404:
                raise
            current = None
        if current is None:
            # Create-only push: a branch created by anyone else makes this fail instead of being overwritten.
            self.repo.git("push", remote, commit + ":refs/heads/" + branch)
        else:
            # Recovery after a push without a PR: the branch must describe the same upstream release.
            self.repo.fetch(self.target, current)
            saved = json.loads(self.repo.git("show", current + ":" + path).stdout)
            if not same_source_identity(saved, record):
                raise RuntimeError("existing branch records a different upstream source identity")
        pull = self.api.request(f"repos/{self.target}/pulls", "POST", {
            "title": pr_title(record, pin), "head": branch, "base": self.base_ref, "draft": True,
            "body": pr_body(record, path)})
        return pull["html_url"]


def track(args):
    config = json.loads(CONFIG.read_text())
    baselines = json.loads(BASELINES.read_text())
    target = args.repository or config["repository"]
    if target.split("/", 1)[0].lower() in UPSTREAM_OWNERS:
        raise ValueError("publishing into an upstream owner is forbidden")
    base_ref = args.base or config["base"]
    api = GitHub(os.environ.get("GH_TOKEN") or os.environ.get("GITHUB_TOKEN"))
    base_sha = api.request(f"repos/{target}/commits/{encoded(base_ref)}")["sha"]
    existing = list(api.pages(f"repos/{target}/pulls?state=all"))
    plan = []
    with tempfile.TemporaryDirectory(prefix="upstream-tracker-") as directory:
        repo = Repository(directory, api.token)
        if repo.fetch(target, base_sha) != base_sha:
            raise RuntimeError("target base changed while planning")
        tracker = Tracker(api, repo, target, base_ref, base_sha, existing, baselines, args.publish)
        for name in ([args.source] if args.source else sorted(config["sources"])):
            source = config["sources"][name]
            try:
                releases = eligible_releases(api, source)
            except Exception as error:  # one source must never stop the others
                plan.append({"source": name, "action": "error", "error": describe(error)})
                releases = []
            for release in releases:
                try:
                    plan.append(tracker.release(name, source, release))
                except Exception as error:  # one release must never stop the others
                    plan.append({"source": name, "release_id": release["id"], "action": "error",
                                 "error": describe(error)})
            for label in sorted(source.get("identity_pins") or {}):
                try:
                    plan.append(tracker.identity(name, source, label))
                except Exception as error:  # one patch line must never stop the others
                    plan.append({"source": name, "identity": label, "action": "error", "error": describe(error)})
    return {"publish": args.publish, "repository": target, "base_sha": base_sha, "plan": plan}


def is_ancestor(api, target, ancestor, head):
    return api.request(f"repos/{target}/compare/{ancestor}...{head}")["status"] in {"ahead", "identical"}


def load_provision():
    spec = importlib.util.spec_from_file_location("provision_lifecycle",
                                                  Path(__file__).with_name("provision-lifecycle.py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def verify_firecracker_runtime(api, target, head, claimed, source, source_key):
    manifest = api.request(f"repos/{target}/contents/config/deps_manifest.toml?ref={head}")
    runtime = tomllib.loads(base64.b64decode(manifest["content"]).decode())["firecracker"]["kvm"]
    url = runtime["url"].replace("{version}", runtime["version"]).replace("{arch}", "x86_64")
    match = FORK_RUNTIME_URL.fullmatch(url)
    if match is None:
        raise GateError("candidate runtime must be a published preloopdev/firecracker release")
    tag, artifact = (urllib.parse.unquote(part) for part in match.groups())
    release = api.request(f"repos/{FORK_REPOSITORY}/releases/tags/{encoded(tag)}")
    provision = load_provision()
    try:
        # Production rules: published release, github-actions origin, pins, and attached validation evidence.
        meta = provision.fork_metadata(api, release, tag, artifact, production=True)
        provision.require_validation_evidence(api, release, tag, artifact, meta)
    except ValueError as error:
        raise GateError(f"candidate runtime is not verifiable: {error}") from error
    if source_key == "firecracker-official":
        # The contract is bound by digest to the source commit, so this compares the tracked release to exactly
        # the upstream commit that the candidate was ported from.
        if meta["contract"].get("upstream_commit") != claimed["sha"]:
            raise GateError("runtime was not ported from the tracked release (upstream_commit differs)")
    else:
        verify_patch_lineage(api, source, claimed, meta)


def verify_patch_lineage(api, source, claimed, meta):
    """Fork candidates are checked against the trusted patch identity by ancestry, never by tag or patch-id.

    The series must end at the pinned commit, and every patch must be an ancestor of it in the patch repository.
    Each fork port must be adapted, must descend from the upstream commit, and must be an ancestor of the candidate
    source commit. Ports are adapted rather than cherry-picked, so patch-id equality is not required.
    """
    label = claimed.get("identity")
    pin = identity_pin(source, label) if isinstance(label, str) else None
    if pin is None or pin["commit"] != claimed["sha"]:
        raise GateError("fork patch identity is not pinned in trusted config")
    contract = meta["contract"]
    if contract.get("patch_source_commit") != pin["commit"]:
        raise GateError("runtime was not ported from the pinned patch identity")
    patches, upstream = contract.get("patch_commits"), contract.get("upstream_commit")
    last = patches[-1] if isinstance(patches, list) and patches else None
    if not isinstance(last, dict) or last.get("commit") != pin["commit"]:
        raise GateError("runtime patch series must end at the pinned patch commit")
    if not is_full_sha(upstream):
        raise GateError("runtime contract names no full upstream commit")
    for patch in patches:
        commit = patch.get("commit") if isinstance(patch, dict) else None
        port = patch.get("port_commit") if isinstance(patch, dict) else None
        if not (is_full_sha(commit) and is_full_sha(port) and patch.get("status") == "adapted"):
            raise GateError(f"patch {commit} is not an adapted commit with a full port commit")
        if not is_ancestor(api, claimed["repository"], commit, pin["commit"]):
            raise GateError(f"patch {commit} is not an ancestor of the pinned patch identity")
        if not is_ancestor(api, FORK_REPOSITORY, upstream, port):
            raise GateError(f"port {port} does not descend from the upstream commit")
        if not is_ancestor(api, FORK_REPOSITORY, port, meta["sha"]):
            raise GateError(f"port {port} is not an ancestor of the candidate source commit")


def verify_lifecycle_gate(api, config, target, pull):
    head, base = pull["head"]["sha"], pull["base"]["sha"]
    workflow = ".github/workflows/" + config["lifecycle_workflow"]
    if api.request(f"repos/{target}/contents/{workflow}?ref={head}")["sha"] != \
            api.request(f"repos/{target}/contents/{workflow}?ref={base}")["sha"]:
        raise GateError("lifecycle workflow at the pull request head differs from the trusted base")
    candidates = [head]
    merge_sha = pull.get("merge_commit_sha")
    if merge_sha and merge_sha != head:
        candidates.append(merge_sha)
    for sha in candidates:
        checks = api.pages(f"repos/{target}/commits/{sha}/check-runs?filter=all&per_page=100", "check_runs")
        if any(check.get("name") in LIFECYCLE_CHECK_NAMES
               and check.get("status") == "completed"
               and check.get("conclusion") == "success"
               for check in checks):
            return
    raise GateError("no successful lifecycle check run on the exact head")


def verify_tracker_pull_request(api, config, target, pull, files):
    """Return a verification summary, or raise GateError/any API failure (fail closed)."""
    head, base = pull["head"]["sha"], pull["base"]["sha"]
    records = [file for file in files if file["filename"].startswith(PREFIX)]
    if not records and not pull["head"]["ref"].startswith(BRANCH_PREFIX):
        return "not an upstream release pull request"
    if (pull["head"].get("repo") or {}).get("full_name") != target:
        raise GateError("tracker pull requests must come from the target repository")
    if len(records) != 1 or records[0]["status"] != "added":
        raise GateError("exactly one newly added provenance record is required")
    record_path = records[0]["filename"]
    protected = sorted(file["filename"] for file in files
                       if file["filename"] != record_path and is_protected(file["filename"]))
    if protected:
        raise GateError("protected paths changed: " + ", ".join(protected))
    content = api.request(f"repos/{target}/contents/{urllib.parse.quote(record_path)}?ref={head}")["content"]
    record = json.loads(base64.b64decode(content))
    if record.get("schema") != 1:
        raise GateError("unsupported provenance schema")
    key = record.get("source_key")
    if key not in config["sources"]:
        raise GateError("provenance names an unconfigured source")
    source = config["sources"][key]
    claimed = record.get("source") or {}
    if claimed.get("repository") != source["repository"]:
        raise GateError("provenance repository does not match the configured source")
    if not isinstance(claimed.get("sha"), str) or not SHA.fullmatch(claimed["sha"]):
        raise GateError("provenance source must be a full 40-character commit")
    if not isinstance(record.get("base_sha"), str) or not SHA.fullmatch(record["base_sha"]):
        raise GateError("provenance base must be a full 40-character commit")
    if "identity" in claimed:
        # A pinned patch line is a commit in trusted config. It has no release, so there is nothing to fetch.
        if identity_pin(source, claimed["identity"]) is None:
            raise GateError("identity is not pinned in trusted config")
        if identity_provenance(api, source, claimed["identity"]) != claimed:
            raise GateError("recorded identity does not match the trusted pin")
        subject = f"identity {claimed['identity']}"
    else:
        release_id = claimed.get("release_id")
        if not isinstance(release_id, int):
            raise GateError("provenance release id is missing")
        release = api.request(f"repos/{source['repository']}/releases/{release_id}")
        if release["draft"] or release["prerelease"]:
            raise GateError("provenance names a draft or prerelease")
        if provenance(api, source, release) != claimed:
            raise GateError("recorded provenance does not match the live upstream release")
        subject = f"release {release_id}"
    if record_path != f"{PREFIX}{record_name(key, claimed)}.json":
        raise GateError("provenance record identity was modified")
    integration = record.get("integration")
    report = integration == REPORT_REVIEW
    if report:
        # A report PR may change nothing but its own record: any code, even in the same PR, is refused.
        if [file["filename"] for file in files] != [record_path]:
            raise GateError("report PRs carry only their provenance record and must integrate no code")
    elif integration != "integrated":
        raise GateError("integration is unresolved: " + str(integration))
    if not is_ancestor(api, target, record["base_sha"], head):
        raise GateError("record base is not an ancestor of the pull request head")
    if not report:
        if source["integrate"] and not is_ancestor(api, target, claimed["sha"], head):
            raise GateError("pinned upstream commit is not an ancestor of the pull request head")
        if not source["integrate"]:
            verify_firecracker_runtime(api, target, head, claimed, source, key)
    verify_lifecycle_gate(api, config, target, pull)
    if report:
        return f"report-only provenance for {key} {subject}: no code included"
    return f"verified {key} {subject} at {claimed['sha']}"


def safety():
    config = json.loads(CONFIG.read_text())
    api = GitHub(os.environ.get("GH_TOKEN") or os.environ.get("GITHUB_TOKEN"))
    event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())
    pull = event["pull_request"]
    target = event["repository"]["full_name"]
    files = list(api.pages(f"repos/{target}/pulls/{pull['number']}/files"))
    return verify_tracker_pull_request(api, config, target, pull, files)


def main(argv=None):
    sources = sorted(json.loads(CONFIG.read_text())["sources"])
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--publish", action="store_true", help="create draft PRs (default: read-only plan)")
    parser.add_argument("--dry-run", action="store_true", help="read-only plan; the default")
    parser.add_argument("--repository", help="target owner/repo; upstream owners are refused")
    parser.add_argument("--base", help="integration base branch (default: configured base)")
    parser.add_argument("--source", choices=sources, help="discover one configured source")
    parser.add_argument("--safety-check", action="store_true",
                        help="verify the tracker pull request named by GITHUB_EVENT_PATH")
    args = parser.parse_args(argv)
    if args.publish and args.dry_run:
        parser.error("--publish and --dry-run are mutually exclusive")
    try:
        if args.safety_check:
            print(safety())
            return 0
        result = track(args)
    except GateError as error:
        print(f"gate failed: {error}", file=sys.stderr)
        return 1
    print(json.dumps(result, indent=2, sort_keys=True))
    return 1 if any(item["action"] == "error" for item in result["plan"]) else 0


if __name__ == "__main__":
    sys.exit(main())
