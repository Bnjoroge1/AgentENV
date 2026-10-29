"""Tracker, gate, report-PR, and provisioning checks.

Merge ancestry, conflict, and publication assertions run against real temporary
Git object databases and a local bare remote. GitHub is replaced by an in-memory
route table. The only sockets are local HTTP servers started by these tests.
"""
import base64
import copy
import gzip
import hashlib
import importlib.util
import io
import json
import subprocess
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import tarfile
import tempfile
import threading
from types import SimpleNamespace
import unittest
import urllib.error
from unittest.mock import patch
import uuid


def load(name, filename):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(filename))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


tracker = load("tracker", "track-upstream.py")
provision = load("provision", "provision-lifecycle.py")
CONFIG = json.loads(tracker.CONFIG.read_text())
TARGET = "preloopdev/AgentENV-private"
WORKFLOW = ".github/workflows/runtime-lifecycle.yml"
BASE = "b" * 40
HEAD = "c" * 40
UPSTREAM = "d" * 40
UPSTREAM_OFFICIAL = "e" * 40
PATCH_SOURCE = "9" * 40
FORK_COMMIT = "f" * 40
LIFECYCLE_JOB = tracker.LIFECYCLE_JOB
FORK_RELEASE_ID = 9100
TAG = "v1.17.0-preloop.1"
ARTIFACT = f"firecracker-{TAG}-x86_64.tgz"
ROOT_DIR = f"release-{TAG}-x86_64"
TARGET_TRIPLE = "x86_64-unknown-linux-musl"
BINARY_NAMES = ("firecracker", "jailer", "cpu-template-helper")
FORK_CONTRACT = {
    "schema_version": 4, "runtime_version": TAG, "source_repository": "preloopdev/firecracker",
    "source_branch": "preloop/runtime-v1.17.0", "upstream_repository": "firecracker-microvm/firecracker",
    "upstream_tag": "v1.17.0", "upstream_commit": UPSTREAM_OFFICIAL,
    "patch_source_repository": "kvcache-ai/firecracker", "patch_source_commit": PATCH_SOURCE,
    "architectures": {"x86_64": {"target": TARGET_TRIPLE, "elf_machine": 62,
                                 "seccomp": "resources/seccomp/x86_64-unknown-linux-musl.json"},
                      "aarch64": {"target": "aarch64-unknown-linux-musl", "elf_machine": 183,
                                  "seccomp": "resources/seccomp/aarch64-unknown-linux-musl.json"}},
    "binaries": list(BINARY_NAMES),
}
CONTRACT_BYTES = (json.dumps(FORK_CONTRACT, indent=2) + "\n").encode()
KVCACHE_TAG = "v1.15.1-patch-v2"
NESTED_RELEASE_ID = 376855414
NESTED = "95c9c9653ae3ed1517a312fd39a22bedc6586e01"
PATCH_LABEL = "patch-v2"
PINNED = CONFIG["sources"]["firecracker-fork"]["identity_pins"][PATCH_LABEL]["commit"]
PATCH_EARLY, PORT_EARLY, PORT_LATE = "5" * 40, "1" * 40, "2" * 40
LINEAGE_CONTRACT = dict(FORK_CONTRACT, patch_source_commit=PINNED, patch_commits=[
    {"commit": PATCH_EARLY, "port_commit": PORT_EARLY, "status": "adapted"},
    {"commit": PINNED, "port_commit": PORT_LATE, "status": "adapted"}])


class LocalRepository(tracker.Repository):
    """Real Git object database. fetch() only verifies that the object already exists locally."""

    def fetch(self, repository, sha):
        self.git("cat-file", "-e", sha + "^{commit}")
        return self.git("rev-parse", sha + "^{commit}").stdout.strip()


def commit_tree(repo, tree, parents, message="test commit\n"):
    arguments = ["commit-tree", tree]
    for parent in parents:
        arguments += ["-p", parent]
    return repo.git(*arguments, data=message).stdout.strip()


def commit_files(repo, parents, files):
    """Commit whose tree is the first parent's tree plus `files` (path -> text)."""
    env = repo.env | {"GIT_INDEX_FILE": str(Path(repo.directory) / f"index-{uuid.uuid4().hex}")}
    if parents:
        repo.git("read-tree", parents[0], env=env)
    else:
        repo.git("read-tree", "--empty", env=env)
    for path, text in files.items():
        blob = repo.git("hash-object", "-w", "--stdin", data=text).stdout.strip()
        repo.git("update-index", "--add", "--cacheinfo", "100644", blob, path, env=env)
    tree = repo.git("write-tree", env=env).stdout.strip()
    return commit_tree(repo, tree, parents)


class FakeAPI:
    """Route table keyed by full path, then by path without query. Unknown routes fail the test."""

    def __init__(self, routes=None, pages=None, commits=None):
        self.routes = dict(routes or {})
        self.page_routes = dict(pages or {})
        self.commits = dict(commits or {})
        self.token = None
        self.posts = []

    def request(self, path, method="GET", data=None):
        if method != "GET":
            self.posts.append((path, data))
            return {"html_url": f"https://github.com/{TARGET}/pull/1"}
        for key in (path, path.split("?", 1)[0]):
            if key in self.routes:
                value = self.routes[key]
                if isinstance(value, BaseException):
                    raise value
                return value
        raise AssertionError("no fake route for " + path)

    def pages(self, path, key=None):
        base = path.split("?", 1)[0]
        if base not in self.page_routes:
            raise AssertionError("no fake page route for " + path)
        value = self.page_routes[base]
        if isinstance(value, BaseException):
            raise value
        yield from value

    def commit(self, repository, tag):
        value = self.commits[f"{repository}@{tag}"]
        if isinstance(value, BaseException):
            raise value
        return value


def sha256_hex(data):
    return hashlib.sha256(data).hexdigest()


def asset_id(name):
    """Deterministic live asset id, so fixtures and pins agree without ordering assumptions."""
    return 100 + int(sha256_hex(name.encode())[:8], 16) % 1_000_000


def release_fixture(release_id, tag, published="2026-10-23T06:14:15Z", assets=()):
    return {"id": release_id, "tag_name": tag, "html_url": f"https://github.com/example/releases/{tag}",
            "published_at": published, "draft": False, "prerelease": False, "assets": list(assets)}


def asset_fixture(identifier, name, digest, url="https://example.invalid/asset", state="uploaded", size=1):
    return {"id": identifier, "name": name, "size": size, "digest": digest,
            "updated_at": "2026-10-23T06:14:12Z", "browser_download_url": url, "url": url, "state": state}


def json_content(value):
    return {"content": base64.b64encode(json.dumps(value).encode()).decode()}


def text_content(text):
    return {"content": base64.b64encode(text.encode()).decode()}


def pull_fixture(ref, repo=TARGET):
    return {"number": 7, "html_url": f"https://github.com/{TARGET}/pull/7",
            "head": {"sha": HEAD, "ref": ref, "repo": {"full_name": repo}},
            "base": {"sha": BASE, "ref": "main"}}


def lifecycle_routes(head_blob="w" * 40, checks=None):
    routes = {
        f"repos/{TARGET}/contents/{WORKFLOW}?ref={HEAD}": {"sha": head_blob},
        f"repos/{TARGET}/contents/{WORKFLOW}?ref={BASE}": {"sha": "w" * 40},
    }
    pages = {
        f"repos/{TARGET}/commits/{HEAD}/check-runs": checks if checks is not None else [
            {"name": LIFECYCLE_JOB, "status": "completed", "conclusion": "success"}],
    }
    return routes, pages


def agentenv_case():
    source = CONFIG["sources"]["agentenv"]
    release = release_fixture(7001, "v0.2.4", assets=[asset_fixture(9001, "aenv-linux-x86_64.tar.gz", "sha256:" + "1" * 64)])
    api = FakeAPI(commits={"kvcache-ai/AgentENV@v0.2.4": UPSTREAM})
    claimed = tracker.provenance(api, source, release)
    record = {"schema": 1, "source_key": "agentenv", "source": claimed, "base_sha": BASE,
              "integration": "integrated", "conflicts": [], "paths": [], "reason": None}
    path = f"{tracker.PREFIX}agentenv/7001-{tracker.fingerprint(claimed)}.json"
    routes, pages = lifecycle_routes()
    routes.update({
        f"repos/{TARGET}/contents/{path}": json_content(record),
        "repos/kvcache-ai/AgentENV/releases/7001": release,
        f"repos/{TARGET}/compare/{BASE}...{HEAD}": {"status": "ahead"},
        f"repos/{TARGET}/compare/{UPSTREAM}...{HEAD}": {"status": "ahead"},
    })
    api.routes, api.page_routes = routes, pages
    return SimpleNamespace(api=api, config=CONFIG, path=path, record=record, release=release,
                           pull=pull_fixture(f"upstream-release/agentenv/7001-{tracker.fingerprint(claimed)}"),
                           files=[{"filename": path, "status": "added"}])


@contextmanager
def serve_files(files):
    """Local HTTP server for the given paths; anything else is a 404."""
    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            body = files.get(self.path.lstrip("/"))
            self.send_response(200 if body is not None else 404)
            self.end_headers()
            if body is not None:
                self.wfile.write(body)

        def log_message(self, *_args):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield f"http://127.0.0.1:{server.server_port}"
    finally:
        server.shutdown()
        server.server_close()
        thread.join()


@contextmanager
def asset_server(payload=b"", redirect=None):
    """Local HTTP server that records the Authorization header of each request."""
    received = []

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            received.append(self.headers.get("Authorization"))
            self.send_response(302 if redirect else 200)
            if redirect:
                self.send_header("Location", redirect)
            self.end_headers()
            if not redirect:
                self.wfile.write(payload)

        def log_message(self, *_args):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield f"http://127.0.0.1:{server.server_port}/asset", received
    finally:
        server.shutdown()
        server.server_close()
        thread.join()


class GitHubTests(unittest.TestCase):
    def test_fingerprint_ignores_dictionary_order(self):
        self.assertEqual(tracker.fingerprint({"a": 1, "b": 2}), tracker.fingerprint({"b": 2, "a": 1}))

    def test_retag_and_asset_replacement_change_identity(self):
        original = {"release_id": 4, "sha": "a" * 40, "assets": [{"id": 7, "digest": "sha256:old"}]}
        self.assertNotEqual(tracker.fingerprint(original), tracker.fingerprint(original | {"sha": "b" * 40}))
        self.assertNotEqual(tracker.fingerprint(original), tracker.fingerprint(original | {"assets": [{"id": 8}]}))

    def test_annotated_tag_is_peeled(self):
        api = tracker.GitHub()
        with patch.object(api, "request", side_effect=[{"object": {"type": "tag", "sha": "a" * 40}},
                                                       {"object": {"type": "commit", "sha": "b" * 40}}]):
            self.assertEqual(api.commit("owner/repo", "tag"), "b" * 40)

    def test_non_commit_tag_fails_closed(self):
        api = tracker.GitHub()
        with patch.object(api, "request", return_value={"object": {"type": "tree", "sha": "a" * 40}}):
            with self.assertRaises(ValueError):
                api.commit("owner/repo", "tag")

    def test_cyclic_tag_fails_closed(self):
        api = tracker.GitHub()
        with patch.object(api, "request", return_value={"object": {"type": "tag", "sha": "a" * 40}}):
            with self.assertRaisesRegex(ValueError, "cyclic"):
                api.commit("owner/repo", "tag")

    def test_pagination_reads_all_pages(self):
        api = tracker.GitHub()
        with patch.object(api, "request", side_effect=[list(range(100)), [100]]) as request:
            self.assertEqual(list(api.pages("releases?state=all")), list(range(101)))
            self.assertIn("&per_page=100&page=2", request.call_args.args[0])

    def test_wrapped_pages_use_the_named_key(self):
        api = tracker.GitHub()
        with patch.object(api, "request", return_value={"jobs": [{"name": "test"}]}):
            self.assertEqual(list(api.pages("jobs", "jobs")), [{"name": "test"}])


class ProtectedPathTests(unittest.TestCase):
    def test_policy_blocks_ci_release_and_harness_paths(self):
        for path in (".github/workflows/runtime-lifecycle.yml", ".github/upstream-tracker.json",
                     "scripts/release/track-upstream.py", "scripts/tests/firecracker-runtime-coexistence.sh",
                     "Makefile", "crates/aenv/Makefile", "tests/integration.rs", "crates/aenv/tests/x.rs",
                     "e2e/run_e2e.sh", "crates/e2e-tests/src/lib.rs"):
            with self.subTest(path=path):
                self.assertTrue(tracker.is_protected(path))

    def test_ordinary_product_paths_are_allowed(self):
        for path in ("src/main.rs", "config/deps_manifest.toml", "docs/src/x.md", "Cargo.lock",
                     "crates/aenv/src/lib.rs"):
            with self.subTest(path=path):
                self.assertFalse(tracker.is_protected(path))


class MergeTests(unittest.TestCase):
    """Real Git: ancestry, clean integration, conflict naming, and protected-path refusal."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.repo = LocalRepository(self.tmp.name, None)
        self.source = {"integrate": True, "repository": "kvcache-ai/AgentENV"}

    def tearDown(self):
        self.tmp.cleanup()

    def plan(self, base, upstream):
        return tracker.plan_release(self.repo, base, self.source, {"sha": upstream})

    def test_clean_release_becomes_second_parent_with_both_changes(self):
        base = commit_files(self.repo, [], {"README": "base\n"})
        local = commit_files(self.repo, [base], {"README": "base\n", "local.txt": "local\n"})
        upstream = commit_files(self.repo, [base], {"README": "base\n", "upstream.txt": "upstream\n"})
        plan = self.plan(local, upstream)
        self.assertEqual((plan["status"], plan["parents"]), ("integrated", [local, upstream]))
        integration = commit_tree(self.repo, plan["tree"], plan["parents"])
        for parent in plan["parents"]:
            self.assertEqual(self.repo.git("merge-base", "--is-ancestor", parent, integration, check=False).returncode, 0)
        self.assertEqual(set(self.repo.git("ls-tree", "-r", "--name-only", plan["tree"]).stdout.split()),
                         {"README", "local.txt", "upstream.txt"})

    def test_conflicts_name_only_the_conflicted_paths_and_keep_base(self):
        base = commit_files(self.repo, [], {"shared.txt": "base\n", "other.txt": "same\n"})
        local = commit_files(self.repo, [base], {"shared.txt": "local\n", "other.txt": "same\n"})
        upstream = commit_files(self.repo, [base], {"shared.txt": "upstream\n", "other.txt": "same\n"})
        plan = self.plan(local, upstream)
        self.assertEqual(plan["status"], "merge-conflicts")
        self.assertEqual(plan["conflicts"], ["shared.txt"])
        self.assertEqual((plan["tree"], plan["parents"]), (local, [local]))

    def test_release_already_in_base_is_already_integrated(self):
        first = commit_files(self.repo, [], {"a": "1\n"})
        upstream = commit_files(self.repo, [first], {"a": "1\n", "b": "2\n"})
        base = commit_files(self.repo, [upstream], {"a": "1\n", "b": "2\n", "c": "3\n"})
        self.assertEqual(self.plan(base, upstream)["status"], "already-integrated")

    def test_protected_paths_from_upstream_require_manual_review_without_merge(self):
        for path in (".github/workflows/ci.yml", "Makefile", "scripts/tests/run.sh"):
            with self.subTest(path=path):
                base = commit_files(self.repo, [], {"README": "base\n"})
                upstream = commit_files(self.repo, [base], {"README": "base\n", path: "changed\n"})
                plan = self.plan(base, upstream)
                self.assertEqual(plan["status"], "requires-manual-review")
                self.assertEqual(plan["paths"], [path])
                self.assertEqual((plan["tree"], plan["parents"]), (base, [base]))

    def test_review_still_reports_conflicts_and_never_merges(self):
        base = commit_files(self.repo, [], {"README": "base\n"})
        target = commit_files(self.repo, [base], {"README": "target\n"})
        upstream = commit_files(self.repo, [base], {"README": "upstream\n", "Makefile": "all:\n"})
        plan = tracker.plan_release(self.repo, target, self.source, {"sha": upstream})
        self.assertEqual((plan["status"], plan["paths"], plan["conflicts"]),
                         ("requires-manual-review", ["Makefile"], ["README"]))
        self.assertEqual((plan["tree"], plan["parents"]), (target, [target]))

    def test_unrelated_history_requires_manual_review(self):
        base = commit_files(self.repo, [], {"README": "base\n"})
        upstream = commit_files(self.repo, [], {"other": "x\n"})
        plan = self.plan(base, upstream)
        self.assertEqual((plan["status"], plan["reason"]),
                         ("requires-manual-review", "no common ancestor with the target base"))

    def test_firecracker_fork_is_never_merged(self):
        plan = tracker.plan_release(None, "base", {"integrate": False}, {"sha": "source"})
        self.assertEqual((plan["status"], plan["tree"], plan["parents"]), ("requires-fork-integration", "base", ["base"]))


class ForgedProvenanceAndGateTests(unittest.TestCase):
    def verify(self, case):
        return tracker.verify_tracker_pull_request(case.api, case.config, TARGET, case.pull, case.files)

    def report_case(self, **extra):
        case = agentenv_case()
        report = dict(case.record, integration="requires-manual-review", paths=[".github/workflows/ci.yml"],
                      conflicts=[], reason="release changes protected paths", **extra)
        case.api.routes[f"repos/{TARGET}/contents/{case.path}"] = json_content(report)
        return case

    def test_well_formed_tracker_pull_request_passes(self):
        self.assertEqual(self.verify(agentenv_case()), f"verified agentenv release 7001 at {UPSTREAM}")

    def test_forged_source_sha_is_rejected(self):
        case = agentenv_case()
        forged = dict(case.record, source=dict(case.record["source"], sha="a" * 40))
        case.api.routes[f"repos/{TARGET}/contents/{case.path}"] = json_content(forged)
        with self.assertRaisesRegex(tracker.GateError, "does not match the live upstream release"):
            self.verify(case)

    def test_replaced_live_asset_makes_recorded_provenance_stale(self):
        case = agentenv_case()
        release = copy.deepcopy(case.release)
        release["assets"][0]["digest"] = "sha256:" + "2" * 64
        case.api.routes["repos/kvcache-ai/AgentENV/releases/7001"] = release
        with self.assertRaisesRegex(tracker.GateError, "does not match the live upstream release"):
            self.verify(case)

    def test_unknown_release_fails_closed(self):
        case = agentenv_case()
        case.api.routes["repos/kvcache-ai/AgentENV/releases/7001"] = urllib.error.HTTPError(
            "https://api.github.com/x", 404, "Not Found", None, io.BytesIO(b""))
        with self.assertRaises(urllib.error.HTTPError):
            self.verify(case)

    def test_draft_release_is_rejected(self):
        case = agentenv_case()
        case.api.routes["repos/kvcache-ai/AgentENV/releases/7001"] = dict(case.release, draft=True)
        with self.assertRaisesRegex(tracker.GateError, "draft or prerelease"):
            self.verify(case)

    def test_protected_paths_in_the_pull_request_are_rejected(self):
        for path in (WORKFLOW, "Makefile", "scripts/tests/firecracker-runtime-coexistence.sh",
                     "tests/integration.rs", "crates/aenv/tests/x.rs"):
            with self.subTest(path=path):
                case = agentenv_case()
                case.files.append({"filename": path, "status": "modified"})
                with self.assertRaisesRegex(tracker.GateError, "protected paths changed"):
                    self.verify(case)

    def test_exactly_one_provenance_record_is_required(self):
        case = agentenv_case()
        case.files.append({"filename": tracker.PREFIX + "agentenv/1-" + "0" * 20 + ".json", "status": "added"})
        with self.assertRaisesRegex(tracker.GateError, "exactly one"):
            self.verify(case)

    def test_provenance_record_must_not_be_modified_in_place(self):
        case = agentenv_case()
        case.files = [{"filename": case.path, "status": "modified"}]
        with self.assertRaisesRegex(tracker.GateError, "exactly one newly added"):
            self.verify(case)

    def test_record_identity_must_match_its_path(self):
        case = agentenv_case()
        alternate = f"{tracker.PREFIX}agentenv/7001-{'0' * 20}.json"
        case.api.routes[f"repos/{TARGET}/contents/{alternate}"] = json_content(case.record)
        case.files = [{"filename": alternate, "status": "added"}]
        with self.assertRaisesRegex(tracker.GateError, "identity was modified"):
            self.verify(case)

    def test_record_base_must_be_ancestor_of_head(self):
        case = agentenv_case()
        case.api.routes[f"repos/{TARGET}/compare/{BASE}...{HEAD}"] = {"status": "diverged"}
        with self.assertRaisesRegex(tracker.GateError, "record base is not an ancestor"):
            self.verify(case)

    def test_pinned_upstream_must_be_ancestor_of_head_for_an_integration(self):
        case = agentenv_case()
        case.api.routes[f"repos/{TARGET}/compare/{UPSTREAM}...{HEAD}"] = {"status": "diverged"}
        with self.assertRaisesRegex(tracker.GateError, "pinned upstream commit is not an ancestor"):
            self.verify(case)

    def test_unresolved_integration_is_rejected(self):
        case = agentenv_case()
        case.api.routes[f"repos/{TARGET}/contents/{case.path}"] = json_content(dict(case.record, integration="merge-conflicts"))
        with self.assertRaisesRegex(tracker.GateError, "integration is unresolved"):
            self.verify(case)

    def test_report_pr_with_only_its_provenance_record_is_accepted_as_no_code(self):
        case = self.report_case()
        self.assertIn("no code included", self.verify(case))

    def test_report_pr_that_carries_any_other_file_is_rejected(self):
        case = self.report_case()
        case.files.append({"filename": "src/x.rs", "status": "added"})
        with self.assertRaisesRegex(tracker.GateError, "carry only their provenance record"):
            self.verify(case)

    def test_report_record_cannot_claim_integration_without_the_upstream_ancestor(self):
        case = agentenv_case()
        case.api.routes[f"repos/{TARGET}/compare/{UPSTREAM}...{HEAD}"] = {"status": "diverged"}
        with self.assertRaisesRegex(tracker.GateError, "pinned upstream commit is not an ancestor"):
            self.verify(case)

    def test_lifecycle_workflow_must_match_the_trusted_base(self):
        case = agentenv_case()
        case.api.routes[f"repos/{TARGET}/contents/{WORKFLOW}?ref={HEAD}"] = {"sha": "x" * 40}
        with self.assertRaisesRegex(tracker.GateError, "differs from the trusted base"):
            self.verify(case)

    def test_lifecycle_check_must_match_the_job_name(self):
        case = agentenv_case()
        case.api.page_routes[f"repos/{TARGET}/commits/{HEAD}/check-runs"] = [
            {"name": "unrelated", "status": "completed", "conclusion": "success"}]
        with self.assertRaisesRegex(tracker.GateError, "no successful lifecycle check run"):
            self.verify(case)

    def test_lifecycle_display_name_check_is_accepted(self):
        case = agentenv_case()
        case.api.page_routes[f"repos/{TARGET}/commits/{HEAD}/check-runs"] = [
            {"name": "Firecracker runtime coexistence", "status": "completed", "conclusion": "success"}]
        self.assertIn("verified", self.verify(case))

    def test_lifecycle_check_on_the_merge_ref_is_accepted(self):
        case = agentenv_case()
        merge = "m" * 40
        case.pull["merge_commit_sha"] = merge
        case.api.page_routes[f"repos/{TARGET}/commits/{HEAD}/check-runs"] = []
        case.api.page_routes[f"repos/{TARGET}/commits/{merge}/check-runs"] = [
            {"name": LIFECYCLE_JOB, "status": "completed", "conclusion": "success"}]
        self.assertIn("verified", self.verify(case))

    def test_failing_lifecycle_check_is_rejected(self):
        case = agentenv_case()
        case.api.page_routes[f"repos/{TARGET}/commits/{HEAD}/check-runs"] = [
            {"name": LIFECYCLE_JOB, "status": "completed", "conclusion": "failure"}]
        with self.assertRaisesRegex(tracker.GateError, "no successful lifecycle check run"):
            self.verify(case)

    def test_fork_head_is_rejected(self):
        case = agentenv_case()
        case.pull = pull_fixture(case.pull["head"]["ref"], repo="someone/else")
        with self.assertRaisesRegex(tracker.GateError, "must come from the target repository"):
            self.verify(case)

    def test_non_tracker_pull_request_is_not_gated(self):
        case = agentenv_case()
        case.pull = pull_fixture("feature/unrelated")
        case.files = []
        self.assertEqual(self.verify(case), "not an upstream release pull request")


def elf(name):
    return b"\x7fELF" + f"{name}-body".encode()


def default_entries(contract_bytes=CONTRACT_BYTES):
    entries = [(ROOT_DIR, "dir", None)]
    for name in BINARY_NAMES:
        entries.append((f"{ROOT_DIR}/{name}-{TAG}-x86_64", "file", elf(name)))
    entries.append((f"{ROOT_DIR}/LICENSE", "file", b"license\n"))
    entries.append((f"{ROOT_DIR}/preloop-runtime-contract.json", "file", contract_bytes))
    return entries


def build_archive(entries):
    """Deterministic gzip-compressed tar: entries are (name, kind, payload) with kind file, dir, or symlink."""
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w") as archive:
        for name, kind, payload in entries:
            info = tarfile.TarInfo(name)
            if kind == "dir":
                info.type = tarfile.DIRTYPE
                archive.addfile(info)
            elif kind == "symlink":
                info.type = tarfile.SYMTYPE
                info.linkname = payload
                archive.addfile(info)
            else:
                info.size = len(payload)
                archive.addfile(info, io.BytesIO(payload))
    return gzip.compress(raw.getvalue(), mtime=0)


def fork_bundle(entries=None, origin="github-actions", both_arches=True, contract=None,
                contract_digest=None, index_binaries=None, sums_archive=None, index_complete=None,
                index_contract_digest=None, source_commit=FORK_COMMIT, pins=False, pins_overrides=None,
                extra=None, member_contract=None, evidence=False, evidence_overrides=None):
    """Release files for one architecture, built the way the index contract describes them.

    both_arches=False models the lifecycle run's index: complete:false, with aarch64 listed as missing.
    """
    contract_bytes = (json.dumps(contract if contract is not None else FORK_CONTRACT, indent=2) + "\n").encode()
    member = member_contract if member_contract is not None else contract_bytes
    archive = build_archive(entries if entries is not None else default_entries(member))
    intended = {name: sha256_hex(elf(name)) for name in BINARY_NAMES}
    contract_sha = contract_digest or sha256_hex(contract_bytes)
    per_arch_bytes = json.dumps({
        "build_origin": origin, "arch": "x86_64", "target": TARGET_TRIPLE, "source_commit": source_commit,
        "source_branch": "main", "artifact": ARTIFACT, "artifact_sha256": sha256_hex(archive),
        "binary_sha256": intended, "contract_sha256": contract_sha, "builder": "test-builder"}, indent=2).encode()
    assets = {"x86_64": {"archive": ARTIFACT, "archive_sha256": sha256_hex(archive),
                         "provenance": "provenance-x86_64.json", "provenance_sha256": sha256_hex(per_arch_bytes),
                         "binary_sha256": index_binaries or intended}}
    files = {ARTIFACT: archive, "provenance-x86_64.json": per_arch_bytes}
    if both_arches:
        arm_archive, arm_provenance = b"aarch64-archive-placeholder", b'{"placeholder": "aarch64"}\n'
        assets["aarch64"] = {"archive": f"firecracker-{TAG}-aarch64.tgz", "archive_sha256": sha256_hex(arm_archive),
                             "provenance": "provenance-aarch64.json", "provenance_sha256": sha256_hex(arm_provenance),
                             "binary_sha256": intended}
        files[assets["aarch64"]["archive"]] = arm_archive
        files["provenance-aarch64.json"] = arm_provenance
    sums = {name: sha256_hex(content) for name, content in files.items()}
    sums[ARTIFACT] = sums_archive or sums[ARTIFACT]
    index_bytes = json.dumps({
        "complete": both_arches if index_complete is None else index_complete,
        "missing_architectures": [] if both_arches else ["aarch64"],
        "build_origin": origin, "source_commit": source_commit,
        "contract_sha256": index_contract_digest or contract_sha, "assets": assets}, indent=2).encode()
    files["provenance.json"] = index_bytes
    sums["provenance.json"] = sha256_hex(index_bytes)
    files["SHA256SUMS"] = "".join(f"{digest}  {name}\n" for name, digest in sums.items()).encode()
    files.update(extra or {})
    if pins:
        pinned = {name: files[name] for name in (ARTIFACT, "provenance-x86_64.json")}
        if isinstance(pins, dict):
            pins_object = pins
        else:
            pins_object = {"schema_version": 1, "runtime_version": TAG, "tag": TAG, "tag_commit": source_commit,
                           "release_id": FORK_RELEASE_ID, "prerelease": True,
                           "generated_in_actions": origin == "github-actions",
                           "assets": [{"name": name, "asset_id": asset_id(name), "bytes": len(content),
                                       "sha256": sha256_hex(content)} for name, content in pinned.items()]}
            pins_object.update(pins_overrides or {})
        files["release-pins.json"] = json.dumps(pins_object, indent=2).encode()
    if evidence:
        record = {"schema_version": 1, "runtime_version": TAG, "tag_commit": source_commit,
                  "release_id": FORK_RELEASE_ID, "architectures": ["x86_64"],
                  "archives": [{"architecture": "x86_64", "archive": ARTIFACT, "asset_id": asset_id(ARTIFACT),
                                "sha256": sha256_hex(archive)}],
                  "suites": [{"name": "lifecycle", "result": "pass"}],
                  "index_sha256": sha256_hex(index_bytes),
                  "pins_sha256": sha256_hex(files["release-pins.json"]) if "release-pins.json" in files else None}
        record.update(evidence_overrides or {})
        files["validation-evidence.json"] = (json.dumps(record, indent=2) + "\n").encode()
    return SimpleNamespace(files=files, contract_bytes=contract_bytes)


def lineage_routes(contract, candidate=FORK_COMMIT):
    """Ancestry answers for a patch series: patches under the pinned commit, ports under upstream and the candidate."""
    routes = {}
    pinned, upstream = contract["patch_source_commit"], contract["upstream_commit"]
    for patch in contract["patch_commits"]:
        port = patch["port_commit"]
        routes[f"repos/kvcache-ai/firecracker/compare/{patch['commit']}...{pinned}"] = {"status": "ahead"}
        routes[f"repos/preloopdev/firecracker/compare/{upstream}...{port}"] = {"status": "ahead"}
        routes[f"repos/preloopdev/firecracker/compare/{port}...{candidate}"] = {"status": "ahead"}
    return routes


@contextmanager
def fork_release(bundle, *, prerelease=False, source_commit=FORK_COMMIT):
    """A fork release whose assets are served locally; the contract is served by the contents route."""
    with serve_files(bundle.files) as base:
        assets = [asset_fixture(asset_id(name), name, "sha256:" + sha256_hex(content),
                                url=f"{base}/{name}", size=len(content))
                  for name, content in bundle.files.items()]
        release = release_fixture(FORK_RELEASE_ID, TAG, assets=assets)
        release["prerelease"] = prerelease
        api = FakeAPI(
            commits={f"preloopdev/firecracker@{TAG}": source_commit},
            routes={f"repos/preloopdev/firecracker/contents/resources/preloop-runtime.json?ref={source_commit}":
                    {"content": base64.b64encode(bundle.contract_bytes).decode()}})
        yield api, release


class FirecrackerGateTests(unittest.TestCase):
    """The merge gate uses production rules: published, github-actions, pinned, and with evidence."""

    def run_case(self, bundle, *, manifest_url=None, prerelease=False, source_commit=FORK_COMMIT):
        url = manifest_url or f"https://github.com/preloopdev/firecracker/releases/download/{TAG}/{ARTIFACT}"
        manifest = f'[firecracker.kvm]\nversion = "{TAG}"\nurl = "{url}"\n'
        source = CONFIG["sources"]["firecracker-official"]
        release = release_fixture(8001, "v1.17.0", assets=[])
        with fork_release(bundle, prerelease=prerelease, source_commit=source_commit) as (api, fork):
            api.commits["firecracker-microvm/firecracker@v1.17.0"] = UPSTREAM_OFFICIAL
            claimed = tracker.provenance(api, source, release)
            record = {"schema": 1, "source_key": "firecracker-official", "source": claimed, "base_sha": BASE,
                      "integration": "integrated", "conflicts": [], "paths": [], "reason": None}
            path = f"{tracker.PREFIX}firecracker-official/8001-{tracker.fingerprint(claimed)}.json"
            routes, pages = lifecycle_routes()
            routes.update({
                f"repos/{TARGET}/contents/{path}": json_content(record),
                "repos/firecracker-microvm/firecracker/releases/8001": release,
                f"repos/{TARGET}/compare/{BASE}...{HEAD}": {"status": "ahead"},
                f"repos/{TARGET}/contents/config/deps_manifest.toml?ref={HEAD}": text_content(manifest),
                f"repos/preloopdev/firecracker/releases/tags/{TAG}": fork,
            })
            api.routes.update(routes)
            api.page_routes = pages
            pull = pull_fixture(f"upstream-release/firecracker-official/8001-{tracker.fingerprint(claimed)}")
            return tracker.verify_tracker_pull_request(api, CONFIG, TARGET, pull,
                                                       [{"filename": path, "status": "added"}])

    def test_published_github_actions_runtime_with_pins_and_evidence_passes(self):
        self.assertIn("verified firecracker-official", self.run_case(fork_bundle(evidence=True, pins=True)))

    def test_runtime_must_be_ported_from_the_tracked_release(self):
        contract = dict(FORK_CONTRACT, upstream_commit="9" * 40)
        with self.assertRaisesRegex(tracker.GateError, "not ported from the tracked release"):
            self.run_case(fork_bundle(contract=contract, evidence=True, pins=True))

    def test_stock_or_foreign_runtime_is_rejected(self):
        with self.assertRaisesRegex(tracker.GateError, "published preloopdev/firecracker"):
            self.run_case(fork_bundle(evidence=True, pins=True),
                          manifest_url="https://github.com/kvcache-ai/firecracker/releases/download/aenv-deps/"
                                       "firecracker-1.15.1-patch-v1-x86_64.tgz")

    def test_runtime_index_must_name_the_tracked_source_commit(self):
        with self.assertRaisesRegex(tracker.GateError, "source commit differs"):
            self.run_case(fork_bundle(source_commit="1" * 40, evidence=True, pins=True))

    def test_prerelease_runtime_is_not_yet_published_for_the_merge_gate(self):
        with self.assertRaisesRegex(tracker.GateError, "still a prerelease"):
            self.run_case(fork_bundle(evidence=True, pins=True), prerelease=True)

    def test_published_runtime_without_validation_evidence_is_rejected(self):
        with self.assertRaisesRegex(tracker.GateError, "validation-evidence.json"):
            self.run_case(fork_bundle(pins=True))

    def test_published_runtime_must_be_pinned_for_the_merge_gate(self):
        with self.assertRaisesRegex(tracker.GateError, "release-pins.json is required"):
            self.run_case(fork_bundle(evidence=True))

    def test_local_build_cannot_pass_the_merge_gate(self):
        with self.assertRaisesRegex(tracker.GateError, "production runtimes must be built by github-actions"):
            self.run_case(fork_bundle(origin="local-build-record", evidence=True, pins=True))

    def test_validation_evidence_must_name_this_release(self):
        archives = [{"architecture": "x86_64", "archive": ARTIFACT, "asset_id": asset_id(ARTIFACT), "sha256": "0" * 64}]
        with self.assertRaisesRegex(tracker.GateError, r"does not match the release: archives\[x86_64\]"):
            self.run_case(fork_bundle(evidence=True, pins=True, evidence_overrides={"archives": archives}))

    def test_pins_and_index_must_bind_the_evidence(self):
        for key in ("pins_sha256", "index_sha256"):
            with self.subTest(key=key):
                with self.assertRaisesRegex(tracker.GateError, f"does not match the release: .*{key}"):
                    self.run_case(fork_bundle(evidence=True, pins=True, evidence_overrides={key: "0" * 64}))

    def test_unknown_evidence_keys_are_refused(self):
        with self.assertRaisesRegex(tracker.GateError, "unknown keys: extra_key"):
            self.run_case(fork_bundle(evidence=True, pins=True, evidence_overrides={"extra_key": "x"}))

    def test_architectures_must_match_the_archives(self):
        with self.assertRaisesRegex(tracker.GateError, "archives must match its architectures exactly"):
            self.run_case(fork_bundle(evidence=True, pins=True,
                                      evidence_overrides={"architectures": ["x86_64", "aarch64"]}))

    def test_production_requires_a_complete_index(self):
        with self.assertRaisesRegex(tracker.GateError, "production runtime index must be complete"):
            self.run_case(fork_bundle(both_arches=False, evidence=True, pins=True))

    def test_every_lifecycle_suite_must_pass(self):
        with self.assertRaisesRegex(tracker.GateError, "every lifecycle suite"):
            self.run_case(fork_bundle(evidence=True, pins=True,
                                      evidence_overrides={"suites": [{"name": "lifecycle", "result": "fail"}]}))

    def test_evidence_must_carry_a_schema_version(self):
        with self.assertRaisesRegex(tracker.GateError, "omits schema_version"):
            self.run_case(fork_bundle(evidence=True, pins=True, evidence_overrides={"schema_version": None}))

    def run_fork_case(self, bundle, contract, *, record_overrides=None):
        """A fork candidate verified against the pinned patch-line commit. The nested tag is never consulted."""
        source = CONFIG["sources"]["firecracker-fork"]
        url = f"https://github.com/preloopdev/firecracker/releases/download/{TAG}/{ARTIFACT}"
        manifest = f'[firecracker.kvm]\nversion = "{TAG}"\nurl = "{url}"\n'
        with fork_release(bundle) as (api, fork):
            api.routes[f"repos/kvcache-ai/firecracker/commits/{PINNED}"] = {"sha": PINNED}
            claimed = dict(tracker.identity_provenance(api, source, PATCH_LABEL), **(record_overrides or {}))
            name = tracker.record_name("firecracker-fork", claimed)
            record = {"schema": 1, "source_key": "firecracker-fork", "source": claimed, "base_sha": BASE,
                      "integration": "integrated", "conflicts": [], "paths": [], "reason": None}
            path = f"{tracker.PREFIX}{name}.json"
            routes, pages = lifecycle_routes()
            routes.update({
                f"repos/{TARGET}/contents/{path}": json_content(record),
                f"repos/{TARGET}/compare/{BASE}...{HEAD}": {"status": "ahead"},
                f"repos/{TARGET}/contents/config/deps_manifest.toml?ref={HEAD}": text_content(manifest),
                f"repos/preloopdev/firecracker/releases/tags/{TAG}": fork,
            })
            routes.update(lineage_routes(contract))
            api.routes.update(routes)
            api.page_routes = pages
            pull = pull_fixture(f"{tracker.BRANCH_PREFIX}{name}")
            return tracker.verify_tracker_pull_request(api, CONFIG, TARGET, pull,
                                                       [{"filename": path, "status": "added"}])

    def test_fork_candidate_is_verified_by_its_pinned_patch_commit(self):
        bundle = fork_bundle(contract=LINEAGE_CONTRACT, evidence=True, pins=True)
        self.assertEqual(self.run_fork_case(bundle, LINEAGE_CONTRACT),
                         f"verified firecracker-fork identity {PATCH_LABEL} at {PINNED}")

    def test_fork_candidate_from_another_patch_source_is_refused(self):
        contract = dict(LINEAGE_CONTRACT, patch_source_commit="1" * 40)
        with self.assertRaisesRegex(tracker.GateError, "not ported from the pinned patch identity"):
            self.run_fork_case(fork_bundle(contract=contract, evidence=True, pins=True), contract)

    def test_identity_record_that_names_another_commit_is_refused(self):
        bundle = fork_bundle(contract=LINEAGE_CONTRACT, evidence=True, pins=True)
        with self.assertRaisesRegex(tracker.GateError, "does not match the trusted pin"):
            self.run_fork_case(bundle, LINEAGE_CONTRACT, record_overrides={"sha": "8" * 40})

    def test_release_metadata_cannot_be_the_patch_identity(self):
        bundle = fork_bundle(contract=LINEAGE_CONTRACT, evidence=True, pins=True)
        with self.assertRaisesRegex(tracker.GateError, "does not match the trusted pin"):
            self.run_fork_case(bundle, LINEAGE_CONTRACT, record_overrides={"release_id": NESTED_RELEASE_ID})


class PatchIdentityTests(unittest.TestCase):
    """The pinned patch-line commit is the identity. Release metadata never is, and the nested tag is excluded."""

    def setUp(self):
        self.source = CONFIG["sources"]["firecracker-fork"]
        self.claimed = {"repository": "kvcache-ai/firecracker", "identity": PATCH_LABEL, "sha": PINNED}

    def verify(self, *, routes=None, contract=LINEAGE_CONTRACT, claimed=None, source=None):
        answers = lineage_routes(LINEAGE_CONTRACT)
        answers.update(routes or {})
        tracker.verify_patch_lineage(FakeAPI(routes=answers), source or self.source, claimed or self.claimed,
                                     {"sha": FORK_COMMIT, "contract": contract})

    def test_complete_lineage_passes(self):
        self.verify()

    def test_each_lineage_check_refuses(self):
        patch_key = f"repos/kvcache-ai/firecracker/compare/{PATCH_EARLY}...{PINNED}"
        port_key = f"repos/preloopdev/firecracker/compare/{UPSTREAM_OFFICIAL}...{PORT_EARLY}"
        candidate_key = f"repos/preloopdev/firecracker/compare/{PORT_EARLY}...{FORK_COMMIT}"
        diverged = {"status": "diverged"}
        cherry_picked = [dict(patch, status="cherry-picked") if patch["port_commit"] == PORT_EARLY else patch
                         for patch in LINEAGE_CONTRACT["patch_commits"]]
        short_series = dict(LINEAGE_CONTRACT, patch_commits=LINEAGE_CONTRACT["patch_commits"][:1])
        cases = [
            ("patch source", {"contract": dict(LINEAGE_CONTRACT, patch_source_commit="1" * 40)},
             "not ported from the pinned patch identity"),
            ("series end", {"contract": short_series}, "must end at the pinned patch commit"),
            ("status", {"contract": dict(LINEAGE_CONTRACT, patch_commits=cherry_picked)},
             "is not an adapted commit"),
            ("patch ancestry", {"routes": {patch_key: diverged}},
             "is not an ancestor of the pinned patch identity"),
            ("port descent", {"routes": {port_key: diverged}},
             "does not descend from the upstream commit"),
            ("port inclusion", {"routes": {candidate_key: diverged}},
             "is not an ancestor of the candidate source commit"),
            ("unpinned label", {"claimed": dict(self.claimed, identity="patch-v9")},
             "is not pinned in trusted config"),
            ("pinned sha", {"claimed": dict(self.claimed, sha="8" * 40)}, "is not pinned in trusted config"),
            ("upstream", {"contract": dict(LINEAGE_CONTRACT, upstream_commit="nope")},
             "names no full upstream commit"),
        ]
        for label, overrides, message in cases:
            with self.subTest(label):
                with self.assertRaisesRegex(tracker.GateError, message):
                    self.verify(**overrides)

    def test_identity_provenance_is_the_pinned_commit_only(self):
        api = FakeAPI(routes={f"repos/kvcache-ai/firecracker/commits/{PINNED}": {"sha": PINNED}})
        self.assertEqual(tracker.identity_provenance(api, self.source, PATCH_LABEL),
                         {"repository": "kvcache-ai/firecracker", "identity": PATCH_LABEL, "sha": PINNED})

    def test_identity_commit_must_exist_in_the_source(self):
        api = FakeAPI(routes={f"repos/kvcache-ai/firecracker/commits/{PINNED}": {"sha": NESTED}})
        with self.assertRaisesRegex(ValueError, "does not exist"):
            tracker.identity_provenance(api, self.source, PATCH_LABEL)

    def test_unpinned_label_has_no_identity(self):
        with self.assertRaisesRegex(ValueError, "no identity is pinned"):
            tracker.identity_provenance(FakeAPI(), self.source, "patch-v9")

    def test_nested_tag_is_excluded_without_any_api_call(self):
        planner = tracker.Tracker(FakeAPI(), None, TARGET, "main", BASE, [], {}, publish=False)
        item = planner.release("firecracker-fork", self.source,
                               release_fixture(NESTED_RELEASE_ID, KVCACHE_TAG, assets=[]))
        self.assertEqual(item["action"], "excluded")

    def test_patch_line_is_planned_as_a_commit_record(self):
        with tempfile.TemporaryDirectory() as directory:
            repo = LocalRepository(directory, None)
            base = commit_files(repo, [], {"README": "base\n"})
            api = FakeAPI(routes={f"repos/kvcache-ai/firecracker/commits/{PINNED}": {"sha": PINNED}})
            planner = tracker.Tracker(api, repo, TARGET, "main", base, [], {}, publish=False)
            item = planner.identity("firecracker-fork", self.source, PATCH_LABEL)
        self.assertEqual((item["sha"], item["identity"], item["integration"], item["action"]),
                         (PINNED, PATCH_LABEL, "requires-fork-integration", "create-report-pr"))
        self.assertNotIn("release_id", item)
        self.assertTrue(item["branch"].startswith(f"{tracker.BRANCH_PREFIX}firecracker-fork/identity-{PATCH_LABEL}-"))

    def test_config_pins_only_the_patch_commit_and_excludes_the_nested_tag(self):
        source = CONFIG["sources"]["firecracker-fork"]
        self.assertEqual(PINNED, "9fbc98e4dc05d03e1f00902ba4bb796395465099")
        self.assertNotIn("release_id", source["identity_pins"][PATCH_LABEL])
        self.assertEqual(set(source["excluded_tags"]), {KVCACHE_TAG})


class ForkProvisionTests(unittest.TestCase):
    """Validation tier used by lifecycle provisioning."""

    def provision(self, bundle, output, *, attest=None, prerelease=False, mutate=None):
        with fork_release(bundle, prerelease=prerelease) as (api, release):
            if mutate:
                mutate(release)
            with patch.object(provision, "verify_attestation", side_effect=attest) as verify:
                evidence = provision.fork_runtime(api, release, TAG, ARTIFACT, output)
        return evidence, verify

    def test_verified_release_materializes_firecracker_and_helper(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "candidate"
            evidence, verify = self.provision(fork_bundle(), output)
            self.assertEqual((output / "firecracker").read_bytes(), elf("firecracker"))
            self.assertEqual((output / "cpu-template-helper").read_bytes(), elf("cpu-template-helper"))
            self.assertEqual(evidence["executable_sha256"], sha256_hex(elf("firecracker")))
            self.assertEqual(evidence["contract"]["upstream_commit"], UPSTREAM_OFFICIAL)
            self.assertEqual(evidence["build_origin"], "github-actions")
            self.assertEqual(verify.call_count, 4)

    def test_prerelease_with_matching_pins_is_accepted_for_validation(self):
        with tempfile.TemporaryDirectory() as directory:
            evidence, _verify = self.provision(fork_bundle(pins=True), Path(directory) / "c", prerelease=True)
            self.assertTrue(evidence["prerelease"])
            self.assertTrue(evidence["pinned"])

    def test_prerelease_without_pins_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(ValueError, "release-pins.json is required"):
                self.provision(fork_bundle(), Path(directory) / "c", prerelease=True)

    def test_pins_must_name_this_release_and_tag_commit(self):
        pins = {"release_id": 1, "tag_commit": FORK_COMMIT, "generated_in_actions": True, "assets": []}
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(ValueError, "release id, tag, or tag commit"):
                self.provision(fork_bundle(pins=pins), Path(directory) / "c", prerelease=True)

    def test_pins_must_match_the_live_asset_identity(self):
        pins = json.loads(fork_bundle(pins=True).files["release-pins.json"])
        for entry in pins["assets"]:
            if entry["name"] == ARTIFACT:
                entry["asset_id"] += 1
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(ValueError, "does not match the live asset"):
                self.provision(fork_bundle(pins=pins), Path(directory) / "c", prerelease=True)

    def test_pins_must_agree_with_the_build_origin(self):
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(ValueError, "generated_in_actions disagrees"):
                self.provision(fork_bundle(pins=True, pins_overrides={"generated_in_actions": False}),
                               Path(directory) / "c", prerelease=True)

    def test_local_build_is_accepted_only_as_a_prerelease_with_local_pins(self):
        with tempfile.TemporaryDirectory() as directory:
            evidence, verify = self.provision(fork_bundle(origin="local-build-record", pins=True),
                                              Path(directory) / "c", prerelease=True)
            self.assertEqual(evidence["build_origin"], "local-build-record")
            verify.assert_not_called()

    def test_local_build_cannot_be_a_published_release(self):
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(ValueError, "accepted only as a prerelease"):
                self.provision(fork_bundle(origin="local-build-record"), Path(directory) / "c")

    def test_complete_flag_must_agree_with_missing_architectures(self):
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(ValueError, "complete flag disagrees"):
                self.provision(fork_bundle(both_arches=False, index_complete=True), Path(directory) / "c")

    def test_validation_accepts_an_incomplete_index_that_lists_its_gaps(self):
        with tempfile.TemporaryDirectory() as directory:
            evidence, verify = self.provision(fork_bundle(both_arches=False), Path(directory) / "c")
            self.assertEqual(evidence["build_origin"], "github-actions")
            self.assertEqual(verify.call_count, 4)

    def test_index_and_per_arch_contract_digests_must_agree(self):
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(ValueError, "contract digests differ"):
                self.provision(fork_bundle(index_contract_digest="0" * 64), Path(directory) / "c")

    def test_index_and_per_arch_binary_digests_must_agree(self):
        tampered = dict({name: sha256_hex(elf(name)) for name in BINARY_NAMES}, firecracker="0" * 64)
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(ValueError, "binary_sha256"):
                self.provision(fork_bundle(index_binaries=tampered), Path(directory) / "c")

    def test_sha256sums_must_authenticate_the_archive(self):
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(ValueError, "does not authenticate"):
                self.provision(fork_bundle(sums_archive="0" * 64), Path(directory) / "c")

    def test_contract_bytes_must_match_the_provenance_digest(self):
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(ValueError, "contract bytes differ"):
                self.provision(fork_bundle(contract_digest="0" * 64), Path(directory) / "c")

    def test_contract_must_declare_the_x86_64_target_under_its_architecture(self):
        without_target = dict(FORK_CONTRACT, architectures={"aarch64": FORK_CONTRACT["architectures"]["aarch64"]})
        top_level_only = {key: value for key, value in FORK_CONTRACT.items() if key != "architectures"}
        top_level_only["target"] = TARGET_TRIPLE
        for label, contract in (("no x86_64 target", without_target), ("top-level target only", top_level_only)):
            with self.subTest(label):
                with tempfile.TemporaryDirectory() as directory:
                    with self.assertRaisesRegex(ValueError, "runtime contract does not describe this release"):
                        self.provision(fork_bundle(contract=contract), Path(directory) / "c")

    def test_contract_member_must_match_contract_sha256(self):
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(ValueError, "preloop-runtime-contract.json does not match"):
                self.provision(fork_bundle(member_contract=b"{}\n"), Path(directory) / "c")

    def test_contract_member_is_required(self):
        entries = [entry for entry in default_entries() if not entry[0].endswith("preloop-runtime-contract.json")]
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(ValueError, "exactly one preloop-runtime-contract.json"):
                self.provision(fork_bundle(entries=entries), Path(directory) / "c")

    def test_binary_content_must_match_its_digest(self):
        entries = default_entries()
        entries[1] = (entries[1][0], "file", elf("firecracker") + b"tampered")
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(ValueError, "does not match the runtime build provenance"):
                self.provision(fork_bundle(entries=entries), Path(directory) / "c")

    def test_symlinks_are_refused(self):
        entries = default_entries() + [(f"{ROOT_DIR}/link", "symlink", "/etc/passwd")]
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(ValueError, "link or special file"):
                self.provision(fork_bundle(entries=entries), Path(directory) / "c")

    def test_members_outside_the_release_layout_are_refused(self):
        entries = default_entries() + [("../escape", "file", b"x")]
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(ValueError, "outside the release layout"):
                self.provision(fork_bundle(entries=entries), Path(directory) / "c")

    def test_unlisted_executables_are_refused(self):
        entries = default_entries() + [(f"{ROOT_DIR}/seccompiler-bin-{TAG}-x86_64", "file", elf("seccompiler-bin"))]
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(ValueError, "does not list"):
                self.provision(fork_bundle(entries=entries), Path(directory) / "c")

    def test_failed_attestation_refuses_the_runtime(self):
        def refuse(*_args):
            raise ValueError("build attestation verification failed")
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(ValueError, "attestation"):
                self.provision(fork_bundle(), Path(directory) / "c", attest=refuse)

    def test_archive_must_match_the_github_asset_digest(self):
        def corrupt(release):
            next(asset for asset in release["assets"] if asset["name"] == ARTIFACT)["digest"] = "sha256:" + "0" * 64
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(ValueError, "checksum mismatch"):
                self.provision(fork_bundle(), Path(directory) / "c", mutate=corrupt)

    def test_draft_release_is_not_downloadable(self):
        def draft(release):
            release["draft"] = True
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(ValueError, "draft"):
                self.provision(fork_bundle(), Path(directory) / "c", mutate=draft)


class AttestationTests(unittest.TestCase):
    """gh verifies the signer and the source digest; any failure refuses the file."""

    def run_verify(self, returncode=0, commit=FORK_COMMIT):
        completed = subprocess.CompletedProcess(args=[], returncode=returncode, stdout="", stderr="")
        with patch.object(provision.subprocess, "run", return_value=completed) as run:
            provision.verify_attestation(Path("runtime.tgz"), commit)
        return run

    def test_gh_checks_the_signer_workflow_and_the_source_digest(self):
        command = self.run_verify().call_args.args[0]
        self.assertEqual(command[command.index("--source-digest") + 1], FORK_COMMIT)
        self.assertEqual(command[command.index("--signer-workflow") + 1], provision.ATTESTATION_SIGNER)

    def test_failed_gh_verification_is_rejected(self):
        with self.assertRaisesRegex(ValueError, "verification failed"):
            self.run_verify(returncode=1)


class LegacyProvisionTests(unittest.TestCase):
    def legacy_world(self):
        raw = io.BytesIO()
        with tarfile.open(fileobj=raw, mode="w") as tar:
            for name, content in (("firecracker", elf("firecracker")), ("cpu-template-helper", elf("cpu-template-helper"))):
                info = tarfile.TarInfo(name)
                info.size = len(content)
                tar.addfile(info, io.BytesIO(content))
        archive = gzip.compress(raw.getvalue(), mtime=0)
        baseline = {"release_id": 1, "asset_id": 2, "tag_commit": "a" * 40,
                    "artifact_sha256": sha256_hex(archive), "executable_sha256": sha256_hex(elf("firecracker"))}
        return archive, baseline

    def run_legacy(self, archive, baseline, output):
        with serve_files({"legacy.tgz": archive}) as base:
            api = FakeAPI(commits={"kvcache-ai/firecracker@tag": "a" * 40}, routes={
                "repos/kvcache-ai/firecracker/releases/tags/tag": release_fixture(1, "tag", assets=[
                    asset_fixture(2, "runtime.tgz", "sha256:" + sha256_hex(archive), url=f"{base}/legacy.tgz")])})
            return provision.runtime(api, "kvcache-ai/firecracker", "tag", "runtime.tgz", output, baseline)

    def test_pinned_legacy_runtime_is_materialized(self):
        archive, baseline = self.legacy_world()
        with tempfile.TemporaryDirectory() as directory:
            evidence = self.run_legacy(archive, baseline, Path(directory) / "legacy")
            self.assertEqual(evidence["executable_sha256"], baseline["executable_sha256"])
            self.assertEqual((Path(directory) / "legacy" / "firecracker").read_bytes(), elf("firecracker"))

    def test_mutated_legacy_identity_is_rejected_before_download(self):
        archive, baseline = self.legacy_world()
        api = FakeAPI(commits={"kvcache-ai/firecracker@tag": "a" * 40}, routes={
            "repos/kvcache-ai/firecracker/releases/tags/tag": release_fixture(1, "tag", assets=[
                asset_fixture(2, "runtime.tgz", "sha256:" + sha256_hex(archive))])})
        with self.assertRaisesRegex(ValueError, "independently pinned baseline"):
            provision.runtime(api, "kvcache-ai/firecracker", "tag", "runtime.tgz", Path("unused"),
                              dict(baseline, asset_id=999))

    def test_legacy_executable_must_match_the_recorded_digest(self):
        archive, baseline = self.legacy_world()
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(ValueError, "deployed build"):
                self.run_legacy(archive, dict(baseline, executable_sha256="0" * 64), Path(directory) / "legacy")


class DownloadTests(unittest.TestCase):
    def test_redirect_strips_the_credential(self):
        data = b"verified-asset-data"
        with asset_server(data) as (destination, received), asset_server(redirect=destination) as (source, sent):
            result = provision.download_asset(tracker.GitHub("test-only-token"), {
                "url": source, "digest": "sha256:" + sha256_hex(data)})
        self.assertEqual(result, data)
        self.assertEqual(sent, ["Bearer test-only-token"])
        self.assertEqual(received, [None])

    def test_wrong_sha256_is_rejected(self):
        with asset_server(b"changed-asset") as (url, _received):
            with self.assertRaisesRegex(ValueError, "checksum mismatch"):
                provision.download_asset(tracker.GitHub(), {"url": url, "digest": "sha256:" + "0" * 64})

    def test_missing_digest_is_rejected_before_download(self):
        with self.assertRaisesRegex(ValueError, "no usable"):
            provision.download_asset(tracker.GitHub(), {"url": "http://127.0.0.1:9/never", "digest": None})


class ManifestPinTests(unittest.TestCase):
    def test_archive_pin_must_match_when_present(self):
        provision.check_manifest_archive_pin({}, "b" * 64)
        provision.check_manifest_archive_pin({"sha256": {"x86_64": "b" * 64}}, "b" * 64)
        with self.assertRaisesRegex(ValueError, "sha256 differs"):
            provision.check_manifest_archive_pin({"sha256": {"x86_64": "a" * 64}}, "b" * 64)

    def test_archive_pin_must_be_keyed_by_architecture(self):
        with self.assertRaisesRegex(ValueError, "keyed by architecture"):
            provision.check_manifest_archive_pin({"sha256": "b" * 64}, "b" * 64)

    def test_executable_pin_must_match_when_present(self):
        provision.check_manifest_executable_pin({}, "b" * 64)
        provision.check_manifest_executable_pin({"executable_sha256": {"x86_64": "b" * 64}}, "b" * 64)
        with self.assertRaisesRegex(ValueError, "executable_sha256 differs"):
            provision.check_manifest_executable_pin({"executable_sha256": {"x86_64": "a" * 64}}, "b" * 64)

    def test_executable_pin_must_be_keyed_by_architecture(self):
        with self.assertRaisesRegex(ValueError, "keyed by architecture"):
            provision.check_manifest_executable_pin({"executable_sha256": "b" * 64}, "b" * 64)


class TrackFlowTests(unittest.TestCase):
    """Planning through the public track() entry point, with real Git and a fake GitHub. Never publishes."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.repo = LocalRepository(self.tmp.name, None)
        self.base = commit_files(self.repo, [], {"README": "base\n"})

    def tearDown(self):
        self.tmp.cleanup()

    def api(self, base=None, agent=(), fork=(), official=(), pulls=()):
        api = FakeAPI()
        api.routes = {"repos/local/test/commits/main": {"sha": base or self.base},
                      f"repos/kvcache-ai/firecracker/commits/{PINNED}": {"sha": PINNED}}
        api.page_routes = {
            "repos/local/test/pulls": list(pulls),
            "repos/kvcache-ai/AgentENV/releases": agent,
            "repos/kvcache-ai/firecracker/releases": fork,
            "repos/firecracker-microvm/firecracker/releases": official,
        }
        return api

    def track(self, api, source=None):
        args = SimpleNamespace(repository="local/test", base=None, source=source, publish=False)
        with patch.object(tracker, "GitHub", lambda token=None: api), \
                patch.object(tracker, "Repository", lambda directory, token: self.repo):
            return tracker.track(args)["plan"]

    def test_clean_agentenv_release_is_planned_as_integration(self):
        upstream = commit_files(self.repo, [self.base], {"README": "base\n", "upstream.txt": "u\n"})
        api = self.api(agent=[release_fixture(7001, "v0.2.4")])
        api.commits["kvcache-ai/AgentENV@v0.2.4"] = upstream
        plan = self.track(api, source="agentenv")
        self.assertEqual((plan[0]["action"], plan[0]["integration"]), ("create-pr", "integrated"))

    def test_conflicting_agentenv_release_is_planned_as_a_report_with_conflicted_paths(self):
        target = commit_files(self.repo, [self.base], {"README": "target\n"})
        upstream = commit_files(self.repo, [self.base], {"README": "upstream\n"})
        api = self.api(base=target, agent=[release_fixture(7001, "v0.2.4")])
        api.commits["kvcache-ai/AgentENV@v0.2.4"] = upstream
        plan = self.track(api, source="agentenv")
        self.assertEqual((plan[0]["action"], plan[0]["integration"], plan[0]["conflicts"]),
                         ("create-report-pr", "merge-conflicts", ["README"]))

    def test_release_already_merged_into_base_is_skipped_without_a_pr(self):
        upstream = commit_files(self.repo, [self.base], {"README": "base\n", "u": "1\n"})
        target = commit_files(self.repo, [upstream], {"README": "base\n", "u": "1\n", "x": "2\n"})
        api = self.api(base=target, agent=[release_fixture(7001, "v0.2.4")])
        api.commits["kvcache-ai/AgentENV@v0.2.4"] = upstream
        self.assertEqual(self.track(api, source="agentenv")[0]["action"], "already-integrated")

    def test_manual_review_is_planned_as_a_report_with_protected_paths(self):
        upstream = commit_files(self.repo, [self.base], {"README": "base\n", ".github/workflows/ci.yml": "x\n"})
        api = self.api(agent=[release_fixture(7001, "v0.2.4")])
        api.commits["kvcache-ai/AgentENV@v0.2.4"] = upstream
        plan = self.track(api, source="agentenv")
        self.assertEqual((plan[0]["action"], plan[0]["paths"]), ("create-report-pr", [".github/workflows/ci.yml"]))

    def baseline_release(self, mutate=None):
        pin = json.loads(tracker.BASELINES.read_text())["firecracker-fork"]
        assets = [dict(asset, state="uploaded") for asset in pin["assets"]]
        if mutate:
            mutate(pin, assets)
        release = release_fixture(pin["release_id"], pin["tag"], published=pin["published_at"], assets=assets)
        release["html_url"] = pin["url"]
        return pin, release

    def test_deployed_baseline_is_not_an_update(self):
        pin, release = self.baseline_release()
        api = self.api(fork=[release])
        api.commits["kvcache-ai/firecracker@aenv-deps"] = pin["sha"]
        plan = self.track(api, source="firecracker-fork")
        self.assertEqual(plan[0], {"source": "firecracker-fork", "release_id": pin["release_id"],
                                   "action": "deployed-baseline"})
        self.assertEqual((plan[1]["identity"], plan[1]["action"]), (PATCH_LABEL, "create-report-pr"))

    def test_nested_tag_release_is_excluded_from_the_full_plan(self):
        nested = release_fixture(NESTED_RELEASE_ID, KVCACHE_TAG, assets=[])
        plan = self.track(self.api(fork=[nested]), source="firecracker-fork")
        self.assertEqual([(item["action"], item.get("identity", item.get("release_id"))) for item in plan],
                         [("excluded", NESTED_RELEASE_ID), ("create-report-pr", PATCH_LABEL)])

    def test_retagged_deployed_release_is_reviewed(self):
        pin, release = self.baseline_release()
        api = self.api(fork=[release])
        api.commits["kvcache-ai/firecracker@aenv-deps"] = "9" * 40
        self.assertEqual(self.track(api, source="firecracker-fork")[0]["action"], "create-report-pr")

    def test_replaced_deployed_asset_is_reviewed(self):
        def replace_digest(pin, assets):
            assets[0]["digest"] = "sha256:" + "9" * 64
        pin, release = self.baseline_release(replace_digest)
        api = self.api(fork=[release])
        api.commits["kvcache-ai/firecracker@aenv-deps"] = pin["sha"]
        self.assertEqual(self.track(api, source="firecracker-fork")[0]["action"], "create-report-pr")

    def test_existing_open_or_closed_pull_request_prevents_duplicates(self):
        release = release_fixture(7001, "v0.2.4")
        for state in ("open", "closed"):
            with self.subTest(state=state):
                upstream = commit_files(self.repo, [self.base], {"README": "base\n", f"u-{state}": "1\n"})
                api = self.api(agent=[release])
                api.commits["kvcache-ai/AgentENV@v0.2.4"] = upstream
                pin = tracker.provenance(api, CONFIG["sources"]["agentenv"], release)
                branch = f"upstream-release/agentenv/7001-{tracker.fingerprint(pin)}"
                api.page_routes["repos/local/test/pulls"] = [{
                    "state": state, "html_url": "https://example.invalid/pull/1",
                    "head": {"ref": branch, "repo": {"full_name": "local/test"}}}]
                self.assertEqual(self.track(api, source="agentenv")[0]["action"], "already-tracked")

    def test_record_already_on_base_is_not_recreated(self):
        release = release_fixture(7001, "v0.2.4")
        api = self.api(agent=[release])
        api.commits["kvcache-ai/AgentENV@v0.2.4"] = UPSTREAM
        pin = tracker.provenance(api, CONFIG["sources"]["agentenv"], release)
        path = f"{tracker.PREFIX}agentenv/7001-{tracker.fingerprint(pin)}.json"
        api.routes["repos/local/test/commits/main"] = {"sha": commit_files(self.repo, [self.base], {path: "{}\n"})}
        self.assertEqual(self.track(api, source="agentenv")[0]["action"], "already-recorded")

    def test_one_source_failure_never_aborts_the_others(self):
        pin, release = self.baseline_release()
        api = self.api(agent=urllib.error.HTTPError("https://api.github.com/x", 500, "boom", None, io.BytesIO(b"")),
                       fork=[release])
        api.commits["kvcache-ai/firecracker@aenv-deps"] = pin["sha"]
        actions = [(item["source"], item["action"]) for item in self.track(api)]
        self.assertIn(("agentenv", "error"), actions)
        self.assertIn(("firecracker-fork", "deployed-baseline"), actions)

    def test_main_exits_nonzero_when_any_item_failed(self):
        with patch.object(tracker, "track", return_value={"publish": False, "plan": [{"action": "error"}]}), \
                patch("sys.stdout"):
            self.assertEqual(tracker.main(["--repository", "local/test"]), 1)

    def test_publishing_into_an_upstream_owner_is_refused(self):
        args = SimpleNamespace(repository="kvcache-ai/AgentENV", base=None, source=None, publish=True)
        with patch.object(tracker, "GitHub", lambda token=None: FakeAPI()):
            with self.assertRaisesRegex(ValueError, "upstream owner"):
                tracker.track(args)

    def test_recovery_compares_only_source_identity(self):
        record = {"schema": 1, "source_key": "agentenv", "source": {"sha": "a" * 40, "release_id": 1},
                  "base_sha": "b" * 40, "integration": "integrated", "conflicts": []}
        saved = dict(record, base_sha="c" * 40, integration="merge-conflicts", conflicts=["x"])
        self.assertTrue(tracker.same_source_identity(saved, record))
        self.assertFalse(tracker.same_source_identity(dict(saved, source={"sha": "d" * 40}), record))


class PublishTests(unittest.TestCase):
    """Publication against a real bare remote: report PRs carry no code, creates are create-only, nothing is overwritten."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.repo = LocalRepository(self.tmp.name, None)
        self.base = commit_files(self.repo, [], {"README": "base\n"})
        self.remote = str(Path(self.tmp.name) / "remote.git")
        subprocess.run(["git", "init", "--bare", self.remote], check=True, capture_output=True)
        self.release = release_fixture(7001, "v0.2.4")
        self.branch = None

    def tearDown(self):
        self.tmp.cleanup()

    def pin_for(self, upstream):
        api = FakeAPI(commits={"kvcache-ai/AgentENV@v0.2.4": upstream})
        return tracker.provenance(api, CONFIG["sources"]["agentenv"], self.release)

    def branch_for(self, upstream):
        return f"upstream-release/agentenv/7001-{tracker.fingerprint(self.pin_for(upstream))}"

    def record_path_for(self, upstream):
        return f"{tracker.PREFIX}agentenv/7001-{tracker.fingerprint(self.pin_for(upstream))}.json"

    def api(self, upstream, existing_head=None):
        missing = urllib.error.HTTPError("https://api.github.com/x", 404, "Not Found", None, io.BytesIO(b""))
        branch_route = f"repos/local/test/git/ref/heads/{self.branch}"
        return FakeAPI(
            routes={"repos/local/test/commits/main": {"sha": self.base},
                    branch_route: missing if existing_head is None else {"object": {"sha": existing_head}}},
            pages={"repos/local/test/pulls": [],
                   "repos/kvcache-ai/AgentENV/releases": [self.release],
                   "repos/kvcache-ai/firecracker/releases": [],
                   "repos/firecracker-microvm/firecracker/releases": []},
            commits={"kvcache-ai/AgentENV@v0.2.4": upstream})

    def publish(self, api):
        args = SimpleNamespace(repository="local/test", base=None, source="agentenv", publish=True)
        with patch.object(tracker, "GitHub", lambda token=None: api), \
                patch.object(tracker, "Repository", lambda directory, token: self.repo), \
                patch.object(tracker.Tracker, "remote_url", lambda tracker_self: self.remote):
            return tracker.track(args)["plan"]

    def remote_sha(self):
        output = subprocess.run(["git", "ls-remote", self.remote, f"refs/heads/{self.branch}"],
                                check=True, capture_output=True, text=True).stdout.split()
        return output[0] if output else None

    def parents(self, sha):
        return self.repo.git("rev-list", "--parents", "-n", "1", sha).stdout.split()[1:]

    def changed(self, sha):
        return self.repo.git("diff", "--name-only", self.base, sha).stdout.split()

    def test_integrated_release_pushes_a_merge_and_opens_one_draft_pr(self):
        upstream = commit_files(self.repo, [self.base], {"README": "base\n", "upstream.txt": "u\n"})
        self.branch = self.branch_for(upstream)
        api = self.api(upstream)
        plan = self.publish(api)
        self.assertEqual((plan[0]["action"], plan[0]["integration"]), ("opened-pr", "integrated"))
        self.assertEqual(len(api.posts), 1)
        self.assertTrue(api.posts[0][1]["draft"])
        self.assertEqual(self.parents(self.remote_sha()), [self.base, upstream])

    def test_manual_review_publishes_a_provenance_only_report_with_no_upstream_code(self):
        upstream = commit_files(self.repo, [self.base], {"README": "base\n", ".github/workflows/ci.yml": "x\n"})
        self.branch = self.branch_for(upstream)
        api = self.api(upstream)
        plan = self.publish(api)
        self.assertEqual((plan[0]["action"], plan[0]["integration"]), ("opened-report-pr", "requires-manual-review"))
        sha = self.remote_sha()
        self.assertEqual(self.parents(sha), [self.base])
        self.assertEqual(self.changed(sha), [self.record_path_for(upstream)])
        self.assertEqual(self.repo.git("merge-base", "--is-ancestor", upstream, sha, check=False).returncode, 1)
        record = json.loads(self.repo.git("show", f"{sha}:{self.record_path_for(upstream)}").stdout)
        self.assertEqual((record["integration"], record["paths"]), ("requires-manual-review", [".github/workflows/ci.yml"]))
        self.assertIn(".github/workflows/ci.yml", record["paths"][0])
        self.assertIn("No code included", api.posts[0][1]["body"])
        self.assertTrue(api.posts[0][1]["draft"])

    def test_no_common_ancestor_is_also_a_provenance_only_report(self):
        upstream = commit_files(self.repo, [], {"other": "x\n"})
        self.branch = self.branch_for(upstream)
        plan = self.publish(self.api(upstream))
        self.assertEqual((plan[0]["action"], plan[0]["reason"]),
                         ("opened-report-pr", "no common ancestor with the target base"))
        sha = self.remote_sha()
        self.assertEqual(self.parents(sha), [self.base])
        self.assertEqual(self.changed(sha), [self.record_path_for(upstream)])

    def test_conflicts_publish_a_report_that_names_the_conflicted_paths(self):
        root = self.base
        upstream = commit_files(self.repo, [root], {"README": "upstream\n"})
        self.base = commit_files(self.repo, [root], {"README": "target\n"})
        self.branch = self.branch_for(upstream)
        plan = self.publish(self.api(upstream))
        self.assertEqual((plan[0]["action"], plan[0]["integration"], plan[0]["conflicts"]),
                         ("opened-report-pr", "merge-conflicts", ["README"]))
        self.assertEqual(self.parents(self.remote_sha()), [self.base])

    def test_already_integrated_release_publishes_nothing(self):
        upstream = commit_files(self.repo, [self.base], {"README": "base\n", "u": "1\n"})
        self.base = commit_files(self.repo, [upstream], {"README": "base\n", "u": "1\n", "x": "2\n"})
        self.branch = self.branch_for(upstream)
        api = self.api(upstream)
        plan = self.publish(api)
        self.assertEqual(plan[0]["action"], "already-integrated")
        self.assertEqual(api.posts, [])
        self.assertIsNone(self.remote_sha())

    def test_recovery_reopens_an_existing_branch_with_the_same_identity_without_pushing(self):
        upstream = commit_files(self.repo, [self.base], {"README": "base\n", "upstream.txt": "u\n"})
        self.branch = self.branch_for(upstream)
        self.publish(self.api(upstream))
        pushed = self.remote_sha()
        retry = self.api(upstream, existing_head=pushed)
        plan = self.publish(retry)
        self.assertEqual(plan[0]["action"], "opened-pr")
        self.assertEqual(len(retry.posts), 1)
        self.assertEqual(self.remote_sha(), pushed)

    def test_existing_branch_with_a_different_identity_is_refused(self):
        upstream = commit_files(self.repo, [self.base], {"README": "base\n", "upstream.txt": "u\n"})
        self.branch = self.branch_for(upstream)
        forged = json.dumps({"schema": 1, "source_key": "agentenv",
                             "source": dict(self.pin_for(upstream), sha="0" * 40), "base_sha": self.base,
                             "integration": "requires-fork-integration", "conflicts": [], "paths": [], "reason": None})
        other = commit_files(self.repo, [self.base], {self.record_path_for(upstream): forged + "\n"})
        api = self.api(upstream, existing_head=other)
        plan = self.publish(api)
        self.assertEqual(plan[0]["action"], "error")
        self.assertIn("different upstream source identity", plan[0]["error"])
        self.assertEqual(api.posts, [])

    def test_a_branch_created_in_a_race_is_never_overwritten(self):
        upstream = commit_files(self.repo, [self.base], {"README": "base\n", "upstream.txt": "u\n"})
        self.branch = self.branch_for(upstream)
        other = commit_files(self.repo, [self.base], {"unrelated.txt": "human work\n"})
        self.repo.git("push", self.remote, f"{other}:refs/heads/{self.branch}")
        api = self.api(upstream)
        plan = self.publish(api)
        self.assertEqual(plan[0]["action"], "error")
        self.assertEqual(self.remote_sha(), other)
        self.assertEqual(api.posts, [])


class WorkflowPolicyTests(unittest.TestCase):
    def test_tracker_workflow_uses_only_github_token_and_no_workflow_scope(self):
        text = (tracker.ROOT / ".github/workflows/upstream-releases.yml").read_text()
        self.assertNotIn("secrets.", text)
        self.assertIn("GH_TOKEN: ${{ github.token }}", text)
        self.assertNotIn("workflows: write", text)

    def test_lifecycle_workflow_exposes_no_repository_secrets_and_reads_attestations_only(self):
        text = (tracker.ROOT / ".github/workflows/runtime-lifecycle.yml").read_text()
        self.assertNotIn("secrets.", text)
        self.assertNotIn("make -C candidate", text)
        self.assertIn("attestations: read", text)

    def test_lifecycle_workflow_uses_registered_runner_labels(self):
        text = (tracker.ROOT / ".github/workflows/runtime-lifecycle.yml").read_text()
        self.assertNotIn("ubuntu-24.04", text)
        self.assertIn("runs-on: ubuntu-latest", text)

    def test_lifecycle_workflow_uses_runner_temp_context(self):
        text = (tracker.ROOT / ".github/workflows/runtime-lifecycle.yml").read_text()
        self.assertNotIn("$RUNNER_TEMP", text)
        self.assertIn("${{ runner.temp }}/under-test-target", text)

    def test_harness_receives_the_under_test_manifest(self):
        text = (tracker.ROOT / ".github/workflows/runtime-lifecycle.yml").read_text()
        self.assertIn("AENV_TEST_DEPS_MANIFEST", text)
        self.assertIn("candidate/config/deps_manifest.toml", text)


if __name__ == "__main__":
    unittest.main()
