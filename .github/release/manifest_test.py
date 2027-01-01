import copy
import hashlib
import importlib.util
import json
from pathlib import Path
import re
import stat
import sys
import tempfile
import unittest


def load_manifest_script():
    path = Path(__file__).with_name("manifest.py")
    spec = importlib.util.spec_from_file_location("cafleet_release_manifest", path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot load the manifest script at {path}")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


manifest = load_manifest_script()
RUST_VERSION = "0.47.9"
GO_VERSION = "0.48.0"
TARGETS = {
    "aarch64-apple-darwin": {"goos": "darwin", "goarch": "arm64"},
    "x86_64-unknown-linux-musl": {"goos": "linux", "goarch": "amd64"},
    "aarch64-unknown-linux-musl": {"goos": "linux", "goarch": "arm64"},
}
POLICY = manifest.ReleasePolicy(
    targets=TARGETS,
    build_options={"CGO_ENABLED": "0", "GOTOOLCHAIN": "local"},
    toolchain_pins={"go": "1.27.5", "bump-my-version": "1.5.0"},
    required_gates=frozenset({"native_acceptance", "cutover_rehearsal", "consumer_checks"}),
    required_artifacts={
        "full": {target: frozenset({"binary"}) for target in TARGETS},
        "stripped": {target: frozenset({"binary", "archive", "bottle"}) for target in TARGETS},
    },
)


class SyntheticTree:
    def __init__(self, files):
        self.files = dict(files)
        self.objects = {}
        self.entries = []
        for ordinal, (path, (mode, data)) in enumerate(files.items(), 1):
            object_id = f"{ordinal:040x}"
            self.objects[object_id] = data
            self.entries.append(manifest.TreeEntry(path=path, mode=mode, object_id=object_id))

    def read_blob(self, object_id):
        return self.objects[object_id]

    def listing(self):
        return b"".join(
            f"{entry.mode} blob {entry.object_id}\t".encode() + entry.path.encode("utf-8") + b"\0"
            for entry in self.entries
        )


def records(spec):
    return {path: ("100644", data) for path, data in spec.items()}


def fixture_files():
    return records(
        {
            "VERSION": b"0.48.0\n",
            "go.mod": b"module example.test/cafleet\n\ngo 1.27.5\n",
            "go.sum": b"pinned dependency sums\n",
            "mise.toml": b'[tools]\ngo = "1.27.5"\n',
            ".bumpversion.toml": b'[tool.bumpversion]\ncurrent_version = "0.48.0"\n',
            "release.go": b"package cafleet\n",
            "cmd/cafleet/main.go": b"package main\n",
            "internal/cmd/genassets/main.go": b"package main\n",
            "internal/terminal/render.go": b"package terminal\n",
            "assets/schema.sql": b"CREATE TABLE example (name TEXT);\n",
            "assets/skills/with space/SKILL.md": b"skill bytes\r\n",
            "assets/skills/_included/nested.md": b"underscore asset\n",
            "assets/presets/agent/agent.txt": b"preset\n",
            "assets/extensions/native.js": b"extension\n",
            ".github/release/manifest.py": b"# checked-in verifier bytes\n",
            ".github/workflows/release.yml": b"name: Release\n",
            ".github/workflows/ci.yml": b"name: CI\n",
            ".github/workflows/bump.yml": b"name: Bump\n",
        }
    ) | {".github/release/package.sh": ("100755", b"#!/bin/sh\nexit 0\n")}


def excluded_files():
    return records(
        {
            ".github/release/go-cutover-inputs.json": b"previous manifest\n",
            ".github/release/go-cutover-acceptance.json": b"independent acceptance\n",
            "cafleet_generated.go": b"old prebuild output\n",
            "internal/terminal/render_test.go": b"native test\n",
            "assets/skills/.private/local.md": b"local-only resource\n",
            "assets/conformance/screens/demo.json": b"saved screen\n",
            "crates/cafleet-terminal/src/lib.rs": b"standalone Rust library\n",
            "lean/Spec.lean": b"proof sources\n",
            "design-docs/private-check.md": b"design progress\n",
            "docs/docs/contributing.md": b"development guide\n",
        }
    )


def create(tree):
    return manifest.create_manifest(
        tree.entries,
        tree.read_blob,
        rust_version=RUST_VERSION,
        go_version=GO_VERSION,
        policy=POLICY,
    )


def acceptance_record(manifest_bytes):
    return {
        "format": 1,
        "manifest_sha256": hashlib.sha256(manifest_bytes).hexdigest(),
        "candidate_tree": "1" * 40,
        "rust_version": RUST_VERSION,
        "go_version": GO_VERSION,
        "gates": {gate: "passed" for gate in POLICY.required_gates},
        "artifacts": {
            mode: {
                target: {
                    kind: hashlib.sha256(f"fixture {mode} {target} {kind}".encode()).hexdigest()
                    for kind in kinds
                }
                for target, kinds in matrix.items()
            }
            for mode, matrix in POLICY.required_artifacts.items()
        },
    }


def json_bytes(value):
    return json.dumps(value, sort_keys=True, ensure_ascii=False).encode("utf-8")


class ShippingManifestTests(unittest.TestCase):
    def setUp(self):
        self.selected = fixture_files()
        self.files = self.selected | excluded_files()
        self.tree = SyntheticTree(self.files)

    def test_inventory_digests_bind_raw_bytes_mode_and_deterministic_order(self):
        parsed = manifest.parse_tree_listing(self.tree.listing())
        self.assertCountEqual(parsed, self.tree.entries)
        output = create(self.tree)
        reverse_tree = SyntheticTree(dict(reversed(list(self.files.items()))))
        self.assertEqual(create(reverse_tree), output)
        expected = [
            {"path": path, "mode": mode, "sha256": hashlib.sha256(data).hexdigest()}
            for path, (mode, data) in sorted(self.selected.items(), key=lambda item: item[0].encode("utf-8"))
        ]
        self.assertEqual(json.loads(output)["files"], expected)
        self.assertEqual(json.loads(output)["targets"], TARGETS)

    def test_excluded_content_and_provenance_can_change_without_invalidating_shipping_inputs(self):
        original = create(self.tree)
        files = dict(self.selected)
        for path in excluded_files():
            files[path] = ("100644", b"independently changed evidence or test inputs")
        files["design-docs/new-report.md"] = ("100644", b"fresh report")
        candidate = SyntheticTree(files)
        self.assertEqual(create(candidate), original)
        evidence = acceptance_record(original)
        evidence["candidate_tree"] = "2" * 40
        self.verify(original, evidence, candidate)

    def test_verify_rejects_selected_byte_mode_and_file_set_drift(self):
        original = create(self.tree)
        path = "internal/terminal/render.go"
        executable = ".github/release/package.sh"
        added = "assets/extensions/extra.js"
        changed_bytes = self.files | {path: ("100644", b"package terminal\n// changed bytes\n")}
        mode_change = self.files | {executable: ("100644", self.files[executable][1])}
        added_file = self.files | {added: ("100644", b"extra shipping asset")}
        removed_file = {name: value for name, value in self.files.items() if name != path}
        for title, files, offending in (
            ("bytes", changed_bytes, path),
            ("mode only", mode_change, executable),
            ("added file", added_file, added),
            ("removed file", removed_file, path),
        ):
            with self.subTest(title=title):
                with self.assertRaisesRegex(manifest.ManifestError, re.escape(offending)):
                    self.verify(original, acceptance_record(original), SyntheticTree(files))

    def test_verify_rejects_wrong_selected_version_and_policy(self):
        original = create(self.tree)
        wrong_version = SyntheticTree(self.files | {"VERSION": ("100644", b"0.47.9\n")})
        with self.assertRaisesRegex(manifest.ManifestError, "VERSION|version"):
            self.verify(original, acceptance_record(original), wrong_version)

        for section, key, wrong in (
            ("targets", "aarch64-apple-darwin", {"goos": "linux", "goarch": "arm64"}),
            ("build_options", "CGO_ENABLED", "1"),
            ("toolchain_pins", "go", "1.27.4"),
        ):
            with self.subTest(section=section):
                document = json.loads(original)
                document[section][key] = wrong
                replacement = json_bytes(document)
                with self.assertRaisesRegex(manifest.ManifestError, section + "|" + key):
                    self.verify(replacement, acceptance_record(replacement))

    def test_create_requires_canonical_single_minor_version(self):
        for version_bytes in (b"0.48.0", b"0.48.0\n\n", b"00.48.0\n", b"0.48.0\r\n"):
            with self.subTest(version_bytes=version_bytes):
                tree = SyntheticTree(self.files | {"VERSION": ("100644", version_bytes)})
                with self.assertRaisesRegex(manifest.ManifestError, "VERSION|version"):
                    create(tree)
        tree = SyntheticTree(self.files | {"VERSION": ("100644", b"0.49.0\n")})
        with self.assertRaisesRegex(manifest.ManifestError, "minor|version"):
            manifest.create_manifest(
                tree.entries,
                tree.read_blob,
                rust_version=RUST_VERSION,
                go_version="0.49.0",
                policy=POLICY,
            )

    def test_materialization_preserves_selected_blob_bytes_and_modes(self):
        expected = {entry.path for entry in manifest.select_inputs(self.tree.entries)}
        self.assertEqual(expected, set(self.selected))
        with tempfile.TemporaryDirectory() as temp:
            target = Path(temp) / "materialized"
            target.mkdir()
            manifest.materialize_inputs(self.tree.entries, self.tree.read_blob, target)
            actual = {p.relative_to(target).as_posix() for p in target.rglob("*") if p.is_file()}
            self.assertEqual(actual, expected)
            for path, (mode, body) in self.selected.items():
                with self.subTest(path=path):
                    file = target / path
                    self.assertEqual(file.read_bytes(), body)
                    self.assertEqual(stat.S_IMODE(file.stat().st_mode), int(mode, 8) & 0o777)

    def test_materialization_rejects_symlink_and_nonempty_destinations(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            intended = root / "intended"
            intended.mkdir()
            alias = root / "alias"
            alias.symlink_to(intended, target_is_directory=True)
            with self.assertRaisesRegex(manifest.ManifestError, "destination|symlink"):
                manifest.materialize_inputs(self.tree.entries, self.tree.read_blob, alias)
            self.assertEqual(list(intended.iterdir()), [])
            sentinel = intended / "sentinel"
            sentinel.write_bytes(b"existing data")
            with self.assertRaisesRegex(manifest.ManifestError, "destination|empty"):
                manifest.materialize_inputs(self.tree.entries, self.tree.read_blob, intended)
            self.assertEqual(list(intended.iterdir()), [sentinel])
            self.assertEqual(sentinel.read_bytes(), b"existing data")

    def test_unsafe_tree_paths_and_selected_modes_fail_before_writing(self):
        for path, mode in (
            ("../outside", "100644"),
            ("/assets/skills/absolute", "100644"),
            ("assets/skills/../outside", "100644"),
            ("assets/skills//duplicate", "100644"),
            ("assets/skills/.git/config", "100644"),
            ("assets/skills/new\nline", "100644"),
            ("assets/skills/back\\slash", "100644"),
            ("assets/skills/link.md", "120000"),
            ("assets/skills/vendor", "160000"),
            ("assets/skills/with space/SKILL.md", "100644"),
            ("assets/skills/with space/SKILL.md/nested", "100644"),
        ):
            with self.subTest(path=path, mode=mode), tempfile.TemporaryDirectory() as temp:
                parent = Path(temp)
                target = parent / "selected"
                target.mkdir()
                outside = parent / "outside"
                outside.write_bytes(b"keep")
                # Reuse an existing independent object to isolate the path or mode failure.
                entry = manifest.TreeEntry(path=path, mode=mode, object_id=self.tree.entries[0].object_id)
                with self.assertRaises(manifest.ManifestError):
                    manifest.materialize_inputs(
                        self.tree.entries + [entry], self.tree.read_blob, target
                    )
                self.assertEqual(list(target.iterdir()), [])
                self.assertEqual(outside.read_bytes(), b"keep")

    def test_git_tree_parser_refuses_damaged_listing_and_invalid_utf8(self):
        prefix = b"100644 blob " + b"f" * 40 + b"\t"
        for listing in (
            prefix + b"assets/skills/bad_\xff.md\0",
            prefix + b"internal/a.go",
            b"100644 blob\tinternal/a.go\0",
            b"100644 blob not-hex\tinternal/a.go\0",
            prefix + b"internal/a.go\0" + prefix + b"internal/a.go\0",
        ):
            with self.subTest(listing=listing):
                with self.assertRaises(manifest.ManifestError):
                    manifest.parse_tree_listing(listing)

    def test_evidence_requires_exact_manifest_digest_and_passing_gates(self):
        original = create(self.tree)
        evidence = acceptance_record(original)
        self.verify(original, evidence)
        with self.assertRaisesRegex(manifest.ManifestError, "digest|manifest"):
            self.verify(original + b" ", evidence)

        for mutation, field in (
            (lambda value: value["gates"].pop("consumer_checks"), "consumer_checks"),
            (lambda value: value["gates"].update(native_acceptance="failed"), "native_acceptance"),
            (lambda value: value.update(go_version=RUST_VERSION), "version"),
            (lambda value: value.update(candidate_tree="not a tree ID"), "candidate_tree|provenance"),
        ):
            with self.subTest(field=field):
                bad = copy.deepcopy(evidence)
                mutation(bad)
                with self.assertRaisesRegex(manifest.ManifestError, field):
                    self.verify(original, bad)

    def test_evidence_requires_targets_build_modes_and_artifact_digests(self):
        original = create(self.tree)
        for name in ("missing build mode", "missing target", "unknown target", "missing bottle", "malformed digest"):
            with self.subTest(name=name):
                evidence = acceptance_record(original)
                artifacts = evidence["artifacts"]
                target = "aarch64-apple-darwin"
                if name == "missing build mode":
                    del artifacts["full"]
                    expected = "full|mode"
                elif name == "missing target":
                    del artifacts["stripped"][target]
                    expected = target + "|target"
                elif name == "unknown target":
                    artifacts["stripped"]["invalid-target"] = artifacts["stripped"][target].copy()
                    expected = "invalid-target|target"
                elif name == "missing bottle":
                    del artifacts["stripped"][target]["bottle"]
                    expected = "bottle|artifact"
                else:
                    artifacts["stripped"][target]["archive"] = "g" * 64
                    expected = "archive|digest"
                with self.assertRaisesRegex(manifest.ManifestError, expected):
                    self.verify(original, evidence)

    def test_verifier_refuses_duplicate_json_keys_and_unsafe_inventory_records(self):
        original = create(self.tree)
        evidence = acceptance_record(original)
        encoded_evidence = json_bytes(evidence)
        duplicate_evidence = b'{"format":1,' + encoded_evidence[1:]
        with self.assertRaisesRegex(manifest.ManifestError, "duplicate"):
            manifest.verify_release(original, duplicate_evidence, self.tree.entries, self.tree.read_blob, policy=POLICY)

        canonical = json_bytes(json.loads(original))
        duplicate_manifest = b'{"format":1,' + canonical[1:]
        with self.assertRaisesRegex(manifest.ManifestError, "duplicate"):
            self.verify(duplicate_manifest, acceptance_record(duplicate_manifest))

        document = json.loads(original)
        document["files"][0]["path"] = "../outside"
        unsafe = json_bytes(document)
        with self.assertRaisesRegex(manifest.ManifestError, "path|outside"):
            self.verify(unsafe, acceptance_record(unsafe))

    def verify(self, manifest_bytes, acceptance, tree=None):
        candidate = self.tree if tree is None else tree
        return manifest.verify_release(
            manifest_bytes,
            json_bytes(acceptance),
            candidate.entries,
            candidate.read_blob,
            policy=POLICY,
        )


if __name__ == "__main__":
    unittest.main()
