"""Material exact-source/asset refusal controls; no production API writes."""
import contextlib
import io
import json
import os
from pathlib import Path
import tempfile
import tomllib
import unittest
from unittest.mock import call, patch
from artifacts import Release, git, sha256
from admission import validate_range, validate
from verify_release import observe, observe_assets, retained
import build
from apk_contract import DRIVE_CLIENT_ID_ENV
from build import NAMES
from test_apk_contract import PUBLIC_TEST_ID

class PublicReleaseInput(unittest.TestCase):
    def test_each_target_records_its_sdk_and_optional_public_input(self):
        cases = [('', None), (PUBLIC_TEST_ID, None)]
        cases.extend((PUBLIC_TEST_ID, target) for target in build.TARGETS)
        for client_id, ignored_by in cases:
            with self.subTest(client_id=client_id, ignored_by=ignored_by), tempfile.TemporaryDirectory() as directory:
                repo = Path(directory)
                gitdir = repo / '.git'
                gitdir.mkdir()
                tool = repo / 'cross'
                tool.write_bytes(b'compiler fixture')
                output = repo / 'packages'
                release = Release('v0.4.1', 'a' * 40)
                revisions = ['b' * 40, 'c' * 40 if client_id else None]
                graphs = [{'sdk': {'sha': rev} if rev else None} for rev in revisions]

                def compile(argv, *, cwd, env, check):
                    self.assertTrue(check)
                    self.assertEqual(cwd, repo)
                    self.assertEqual(env.get(DRIVE_CLIENT_ID_ENV), client_id or None)
                    config = tomllib.loads(Path(env['CROSS_CONFIG']).read_text())
                    self.assertIn(DRIVE_CLIENT_ID_ENV, config['build']['env']['passthrough'])
                    target_dir = Path(argv[argv.index('--target-dir') + 1])
                    target = argv[argv.index('--target') + 1]
                    self.assertEqual('installed-resident-output' in argv, target == build.TARGETS[0])
                    binary = repo / target_dir / target / 'release' / 'reader-buddy'
                    binary.parent.mkdir(parents=True)
                    embedded = client_id if target != ignored_by else ''
                    # An embedded ID can span two reads of the executable.
                    binary.write_bytes(b'\0' * 65532 + embedded.encode() + target.encode())

                with patch.dict(os.environ, {DRIVE_CLIENT_ID_ENV: client_id}), \
                     patch('build.source_identity'), patch('build.git', side_effect=[str(gitdir), '']), \
                     patch('build.shutil.which', return_value=str(tool)), \
                     patch('build.subprocess.check_output', return_value='rustc fixture'), \
                     patch('build.cargo_identity', side_effect=graphs) as identity, \
                     patch('build.subprocess.run', side_effect=compile) as cross, \
                     patch('build.qualify', side_effect=lambda _binary, _target: {}):
                    if ignored_by is not None:
                        with self.assertRaisesRegex(ValueError, 'ELF lacks the selected public Google Desktop client ID'):
                            build.build(repo, release, output)
                        self.assertFalse((output / 'provenance.json').exists())
                        continue
                    build.build(repo, release, output)
                self.assertEqual(cross.call_count, 2)
                self.assertEqual(identity.call_args_list, [
                    call(repo, build.TARGETS[0], rm2_resident=True),
                    call(repo, build.TARGETS[1], rm2_resident=False),
                ])
                provenance = build.verify_packages(output, release)
                for target, revision in zip(build.TARGETS, revisions):
                    artifact = provenance['artifacts'][target]
                    self.assertEqual(artifact['remarkable_open_sdk_revision'], revision)
                    self.assertIn('Cargo graph', artifact['build_backend'])
                expected = {DRIVE_CLIENT_ID_ENV: client_id} if client_id else None
                self.assertEqual(provenance['toolchain'].get('build_environment'), expected)

class AdmissionAndAssets(unittest.TestCase):
    def test_squash_merge_identity_and_direct_push_refusal(self):
        sha = "a" * 40
        event = {"ref": "refs/heads/main", "after": sha, "forced": False, "created": False,
                 "deleted": False, "repository": {"full_name": "s116821/ReMarkableBuddies"}}
        observation = {"repository": {"object": {"oid": sha, "associatedPullRequests": {"nodes": [
            {"merged": True, "baseRefName": "main", "mergeCommit": {"oid": sha}}]}}}}
        validate(event, "push", sha, "s116821/ReMarkableBuddies", observation)
        observation["repository"]["object"]["associatedPullRequests"]["nodes"] = []
        with self.assertRaises(ValueError):
            validate(event, "push", sha, "s116821/ReMarkableBuddies", observation)

    def test_batch_edit_revert_and_zero_baseline_refuse_before_build(self):
        with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as temp:
            repo = Path(temp)
            git(repo, "init", "-b", "main")
            git(repo, "config", "user.name", "Owned Fixture")
            git(repo, "config", "user.email", "fixture@example.invalid")
            file = repo / "app.txt"
            file.write_text("base"); git(repo, "add", "."); git(repo, "commit", "-m", "fix(REM-56): base")
            before = git(repo, "rev-parse", "HEAD")
            file.write_text("edit"); git(repo, "add", "."); git(repo, "commit", "-m", "fix(REM-56): edit")
            edit = git(repo, "rev-parse", "HEAD")
            validate_range(repo, before, edit)
            file.write_text("base"); git(repo, "add", "."); git(repo, "commit", "-m", "revert(REM-56): restore")
            after = git(repo, "rev-parse", "HEAD")
            self.assertEqual(git(repo, "diff", "--name-only", before, after), "")
            for base in (before, "0" * 40):
                with self.assertRaises(ValueError):
                    validate_range(repo, base, after)

    def test_malformed_exact_release_observations_refuse(self):
        valid = {"id": 55, "tag_name": "v0.4.1", "draft": True, "assets": []}
        self.assertEqual(observe_assets(valid, "v0.4.1")["databaseId"], 55)
        for field, bad in (("id", True), ("id", "55"), ("draft", "true"), ("assets", None), ("tag_name", "v0.4.2")):
            with self.subTest(field=field, bad=bad), self.assertRaises((ValueError, TypeError)):
                observe_assets(dict(valid, **{field: bad}), "v0.4.1")
        for data in ({}, {"repository": {}}, {"repository": {"release": False}}):
            with self.assertRaises(ValueError):
                observe(data, "v0.4.1")

    def test_partial_bytes_checked_and_only_missing_files_selected(self):
        with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as temp:
            root = Path(temp)
            packages = root / "packages"; packages.mkdir()
            candidate = Release("v0.4.1", "a" * 40)
            for name in NAMES:
                (packages / name).write_bytes(("owned " + name).encode())
            manifest = dict(tag=candidate.tag, sha=candidate.sha, version="0.4.1",
                            packages={name: sha256(packages / name) for name in NAMES})
            (packages / "provenance.json").write_text(json.dumps(manifest))
            # This control targets retained-byte selection. Actual ZIP/ELF consumers
            # run separately against real built artifacts in the integration job.
            observation = {"id": 55, "tag_name": candidate.tag, "draft": True, "assets": [
                {"id": 90, "name": NAMES[0], "size": (packages / NAMES[0]).stat().st_size}]}
            calls = []
            def download(repo, asset, size, digest, token):
                calls.append(asset)
                self.assertEqual(digest, sha256(packages / NAMES[0]))
            with patch("verify_release.verify_packages", return_value=manifest), patch("verify_release.Path") as path_class:
                # Keep the optional notes file in the owned temporary directory.
                path_class.return_value = root / "notes"
                with contextlib.redirect_stdout(io.StringIO()):
                    retained(packages, candidate, observation, "fixture/owned", "not-a-credential",
                             root / "missing", downloader=download)
            self.assertEqual(calls, [90])
            self.assertEqual({p.name for p in (root / "missing").iterdir()},
                             set(NAMES[1:]) | {"provenance.json"})
            self.assertEqual((packages / NAMES[0]).read_bytes(), ("owned " + NAMES[0]).encode())
            def corrupt(*_args):
                raise ValueError("retained bytes differ")
            with patch("verify_release.verify_packages", return_value=manifest), self.assertRaises(ValueError):
                retained(packages, candidate, observation, "fixture/owned", "not-a-credential",
                         root / "not-created", downloader=corrupt)
            self.assertFalse((root / "not-created").exists())

if __name__ == "__main__":
    unittest.main()
