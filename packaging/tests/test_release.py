"""Public assembly must bind both platforms and never attach symbols."""
import importlib.util
import json
import os
from pathlib import Path
import sys
import tempfile
import tomllib
import unittest
from unittest.mock import patch
ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'build-support'))
import public_release as R
from update import feed
from provenance import digest

COMMIT = 'a' * 40
TREE = 'b' * 64
DSN = 'https://' + '1' * 32 + '@o1.ingest.de.sentry.io/2'


class PublicRelease(unittest.TestCase):
    def setUp(self):
        identity = patch.object(R, 'IDENTITY', {**R.IDENTITY, 'version': '0.1.0'})
        identity.start()
        self.addCleanup(identity.stop)
        environment = patch.dict(os.environ, {'MELDOW_REPORT_DSN': '', 'MELDOW_REPORT_REGION': ''})
        environment.start()
        self.addCleanup(environment.stop)

        notices = tempfile.TemporaryDirectory()
        self.addCleanup(notices.cleanup)
        self.notices = Path(notices.name)
        source = patch.object(R, 'ROOT', self.notices)
        source.start()
        self.addCleanup(source.stop)
        for name, (contact, retention, unit) in R.REPORT_DISCLOSURES.items():
            (self.notices / name).write_text(
                f'- {contact}privacy@fixture.internal\n- {retention}30{unit}\n', encoding='utf-8')

    def test_reporting_requires_a_visible_contact_and_same_retention_in_every_notice(self):
        env = dict(MELDOW_REPORT_DSN=DSN, MELDOW_REPORT_REGION='eu')
        for name in R.REPORT_DISCLOSURES:
            path = self.notices / name
            original = path.read_text(encoding='utf-8')
            for invalid in ('', original.replace('30', '90'), original.replace('30', '0'),
                            original.replace('privacy@fixture.internal', 'unconfigured'),
                            original.replace('privacy@fixture.internal', 'name@example.com')):
                with self.subTest(name=name):
                    path.write_text(invalid, encoding='utf-8')
                    with self.assertRaisesRegex(ValueError, 'privacy contact'):
                        R.inputs('28', env)
                    self.assertFalse(R.inputs('28', {}))
            path.write_text(original, encoding='utf-8')

    @staticmethod
    def mock_export(output, commit, *, version, tree):
        if (commit, version, tree) != (COMMIT, '0.1.0', TREE):
            raise AssertionError('wrong source binding')
        output.mkdir()
        path = output / (R.source_archive.stem(version, commit) + '.tar.gz')
        path.write_bytes(b'fixture archive')
        (output / 'SHA256SUMS').write_bytes(f'{digest(path)}  {path.name}\n'.encode())
        return dict(name=path.name, sha256=digest(path), size=path.stat().st_size)

    def test_reporting_and_signpath_are_each_optional_but_must_be_valid_if_set(self):
        env = dict(MELDOW_REPORT_DSN=DSN, MELDOW_REPORT_REGION='eu')
        self.assertFalse(R.reporting_configured({'OINK_REPORT_DSN': DSN, 'OINK_REPORT_REGION': 'eu'}))
        self.assertFalse(R.reporting_configured({'MELDOW_REPORT_REGION': 'eu'}))
        self.assertTrue(R.reporting_configured(env))
        self.assertFalse(R.inputs('28', {}))
        self.assertFalse(R.inputs('28', env))
        for build in ['0', '27', 'x', '2147483648']:
            with self.assertRaises(ValueError): R.inputs(build, env)
        for change in [dict(MELDOW_REPORT_DSN='invalid'), dict(MELDOW_REPORT_REGION='us'), dict(SIGNPATH_PROJECT_SLUG='only-one')]:
            with self.assertRaises(ValueError): R.inputs('28', {**env, **change})
        self.assertTrue(R.inputs('28', {**env, 'SIGNPATH_PROJECT_SLUG':'x', 'SIGNPATH_ORGANIZATION_ID':'x', 'SIGNPATH_API_TOKEN':'fixture'}))

    def package(self, root, platform):
        path = root / TREE / ('macos-arm64' if platform == 'macos' else 'windows-x64')
        path.mkdir(parents=True)
        name = 'Meldow-0.1.0-' + ('macos-arm64.dmg' if platform == 'macos' else 'windows-x64.msi')
        f = path / name; f.write_bytes(platform.encode())
        record = dict(product='Meldow', version='0.1.0', build=28, source_commit=None, source_tree_sha256=TREE,
            notarized=True, notarization={k:dict(status='Accepted',stapled=True) for k in ['app','dmg']},
            launch_smoke=dict(status='passed',signed=True,seconds=10),
            artifacts=[dict(name=name,size=f.stat().st_size,sha256=digest(f))])
        if platform == 'macos':
            archive = path / name.replace('.dmg', '.zip')
            archive.write_bytes(b'Stapled Sparkle archive')
            record['artifacts'].append(dict(name=archive.name, size=archive.stat().st_size, sha256=digest(archive)))
        (path / 'release.json').write_text(json.dumps(record))
        proof = dict(configured=False,report_sent=False,version='0.1.0',build=28)
        (path / 'report-configuration-check.json').write_text(json.dumps(proof))
        (path / 'symbols.noindex').mkdir(); (path / 'symbols.noindex/private.pdb').write_bytes(b'private')
        return path,record

    @patch.object(R, 'source_tree_sha256', return_value=TREE)
    def test_both_platforms_assemble_without_update_notes_and_with_package_hashes(self, _hash):
        with tempfile.TemporaryDirectory() as tmp:
            p=Path(tmp)
            for platform in ['macos','windows']:
                self.package(p/'packages',platform)
                R.stage(p/'packages',p/'download'/platform,platform,28,COMMIT)
            # An empty working directory has no .github/update-notes.json.
            previous = Path.cwd()
            try:
                os.chdir(p)
                with patch.object(R.source_archive, 'export', self.mock_export):
                    assets=R.assemble(p/'download',p/'final',28,COMMIT)
            finally:
                os.chdir(previous)
            self.assertEqual({x.suffix for x in assets},{'.dmg','.zip','.msi','.json','.gz',''})
            self.assertEqual(len(list((p/'final').iterdir())),6)
            self.assertFalse((p/'final/update.json').exists())
            release=json.loads((p/'final/release.json').read_text())
            self.assertEqual({a['name'] for a in release['artifacts']},
                             {a.name for a in assets if a.suffix in ('.dmg','.zip','.msi')})
            self.assertEqual(release['source_archive']['name'], next(a.name for a in assets if a.suffix=='.gz'))
            self.assertIn(release['source_archive']['name'], (p/'final/SHA256SUMS').read_text())
            self.assertNotIn('update.json', (p/'final/SHA256SUMS').read_text())
            for line in (p/'final/SHA256SUMS').read_text().splitlines():
                sha,name=line.split('  ');self.assertEqual(sha,digest(p/'final'/name))
            record=json.loads((p/'download/windows/release-windows.json').read_text());record['built_commit']='c'*40
            (p/'download/windows/release-windows.json').write_text(json.dumps(record))
            with self.assertRaisesRegex(ValueError,'share'):R.assemble(p/'download',p/'bad',28,COMMIT)

    @patch.object(R, 'source_tree_sha256', return_value=TREE)
    def test_tampered_package_and_unnotarized_mac_rejected(self,_hash):
        with tempfile.TemporaryDirectory() as tmp:
            p=Path(tmp);directory,record=self.package(p/'packages','macos')
            record['notarized']=False;(directory/'release.json').write_text(json.dumps(record))
            with self.assertRaisesRegex(ValueError,'Accepted'):R.stage(p/'packages',p/'out','macos',28,COMMIT)
            record['notarized']=True;(directory/'release.json').write_text(json.dumps(record));(directory/record['artifacts'][0]['name']).write_bytes(b'bad')
            with self.assertRaisesRegex(ValueError,'hash'):R.stage(p/'packages',p/'out','macos',28,COMMIT)

    @patch.object(R, 'source_tree_sha256', return_value=TREE)
    def test_reporting_must_match_build_and_each_platform(self, _hash):
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp)
            self.package(p / 'packages', 'macos')
            R.stage(p / 'packages', p / 'download/macos', 'macos', 28, COMMIT)
            path, _ = self.package(p / 'packages', 'windows')
            with patch.dict(os.environ, dict(MELDOW_REPORT_DSN=DSN, MELDOW_REPORT_REGION='eu')):
                with self.assertRaisesRegex(ValueError, 'mismatch'):
                    R.stage(p / 'packages', p / 'download/windows', 'windows', 28, COMMIT)
                proof = path / 'report-configuration-check.json'
                proof.write_text(json.dumps({**json.loads(proof.read_text()), 'configured': True}))
                R.stage(p / 'packages', p / 'download/windows', 'windows', 28, COMMIT)
            with self.assertRaisesRegex(ValueError, 'platform reporting'):
                R.assemble(p / 'download', p / 'out', 28, COMMIT)

    def test_unconfigured_or_foreign_repository_fails_before_git(self):
        with patch.object(R.subprocess, 'check_output') as git, patch.object(R.subprocess, 'run') as gh:
            for repo in (None, 'oinkvm/oink', 'example/other'):
                with patch.object(feed, 'configuration', return_value={'repository': repo}), \
                        patch.dict(os.environ, GITHUB_REPOSITORY='example/meldow'), self.assertRaises(ValueError):
                    R.publish(Path('absent'), COMMIT, Path('notes'))
            git.assert_not_called()
            gh.assert_not_called()

    @patch.dict(os.environ, GITHUB_REPOSITORY='example/meldow')
    @patch.object(feed, 'configuration', return_value={'repository': 'example/meldow'})
    @patch.object(R, 'source_tree_sha256', return_value=TREE)
    def test_publish_is_draft_targeted_and_refuses_different_existing_tag(self, _hash, _config):
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp)
            for platform in ('macos','windows'):
                self.package(p/'packages', platform)
                R.stage(p/'packages', p/'download'/platform, platform, 28, COMMIT)
            final = p/'final'
            with patch.object(R.source_archive, 'export', self.mock_export):
                assets = R.assemble(p/'download', final, 28, COMMIT)
            source = next(a for a in assets if a.suffix == '.gz')
            with patch.object(R.source_archive, 'verify') as verify, \
                    patch.object(R.subprocess, 'check_output', return_value='') as remote, \
                    patch.object(R.subprocess, 'run') as run:
                R.publish(final, COMMIT, Path('notes.txt'))
                verify.assert_called_once_with(source, COMMIT, '0.1.0', TREE)
                cmd = run.call_args.args[0]
                self.assertIn('--draft', cmd)
                self.assertEqual(cmd[cmd.index('--target')+1], COMMIT)
                self.assertEqual(cmd[cmd.index('--repo')+1], 'example/meldow')
                self.assertEqual(cmd[-len(assets):], list(map(str, assets)))
                run.reset_mock()
                remote.return_value = 'c'*40 + '\trefs/tags/v0.1.0\n'
                with self.assertRaisesRegex(ValueError,'different'):
                    R.publish(final, COMMIT, Path('notes.txt'))
                run.assert_not_called()
                remote.reset_mock()
                for path in (source, final / 'SHA256SUMS', next(a for a in assets if a.suffix=='.msi')):
                    previous = path.read_bytes()
                    path.write_bytes(b'changed')
                    with self.assertRaisesRegex(ValueError, 'mismatch'):
                        R.publish(final, COMMIT, Path('notes.txt'))
                    path.write_bytes(previous)
                source.unlink()
                with self.assertRaisesRegex(ValueError, 'mismatch'):
                    R.publish(final, COMMIT, Path('notes.txt'))
                remote.assert_not_called()
                run.assert_not_called()

    def test_notarization_secrets_missing_fail_before_keychain_commands(self):
        spec=importlib.util.spec_from_file_location('ci_keychain',ROOT/'packaging/macos/ci-keychain.py');module=importlib.util.module_from_spec(spec);spec.loader.exec_module(module)
        with tempfile.TemporaryDirectory() as tmp,patch.dict(os.environ,dict(GITHUB_ACTIONS='true',RUNNER_OS='macOS',RUNNER_TEMP=tmp,GITHUB_OUTPUT=str(Path(tmp)/'out')),clear=True),patch.object(sys,'argv',['ci-keychain.py']),patch.object(module,'run') as run:
            with self.assertRaisesRegex(RuntimeError,'notarization'):module.main()
            run.assert_not_called()

    def test_imported_identity_is_searchable_before_selection_and_notary_uses_keychain(self):
        spec=importlib.util.spec_from_file_location('ci_keychain',ROOT/'packaging/macos/ci-keychain.py');module=importlib.util.module_from_spec(spec);spec.loader.exec_module(module)
        sys.path.insert(0,str(ROOT/'packaging/macos'))
        import signing
        with tempfile.TemporaryDirectory() as tmp:
            env=dict(GITHUB_ACTIONS='true',RUNNER_OS='macOS',RUNNER_TEMP=tmp,GITHUB_OUTPUT=str(Path(tmp)/'out'),
                MELDOW_APPLE_TEAM_ID='ABCDE12345',MACOS_CERTIFICATE_P12='Zml4dHVyZQ==',MACOS_CERTIFICATE_PASSWORD='fixture',MACOS_SIGNING_FINGERPRINT='A'*40,
                APPLE_NOTARY_KEY_P8='fixture',APPLE_NOTARY_KEY_ID='fixture',APPLE_NOTARY_ISSUER='fixture')
            calls=[]
            def run(*args,**kwargs):
                calls.append(args)
                return '"original.keychain-db"' if kwargs.get('capture') else None
            def select(team,fingerprint):
                self.assertEqual(team,'ABCDE12345');self.assertEqual(fingerprint,'A'*40)
                self.assertEqual(calls[-1][:5],('security','list-keychains','-d','user','-s'))
                self.assertEqual(calls[-1][5],str(Path(tmp)/'release-signing/signing.keychain-db'))
            with patch.dict(os.environ,env,clear=True),patch.object(sys,'argv',['ci-keychain.py']),patch.object(module,'run',side_effect=run),patch.object(signing,'select_identity',side_effect=select):
                module.main()
            notary=next(c for c in calls if c[:3]==('xcrun','notarytool','store-credentials'))
            self.assertEqual(notary[-2:],('--keychain',str(Path(tmp)/'release-signing/signing.keychain-db')))
            self.assertFalse((Path(tmp)/'release-signing/notary.p8').exists())
            self.assertFalse((Path(tmp)/'release-signing/certificate.p12').exists())

class WorkflowContract(unittest.TestCase):
    def test_product_versions_are_aligned_for_public_and_local_labels(self):
        version = R.IDENTITY['version']
        cargo = tomllib.loads((ROOT / 'Cargo.toml').read_text(encoding='utf-8'))
        self.assertEqual(cargo['workspace']['package']['version'], version)
        for member in cargo['workspace']['members']:
            package = tomllib.loads((ROOT / member / 'Cargo.toml').read_text(encoding='utf-8'))['package']
            self.assertEqual(package['version'], {'workspace': True})
        for path in ('apps/oink/package.json', 'apps/oink/src-tauri/tauri.conf.json'):
            self.assertEqual(json.loads((ROOT / path).read_text(encoding='utf-8'))['version'], version)
        lock = json.loads((ROOT / 'package-lock.json').read_text(encoding='utf-8'))
        self.assertEqual(lock['packages']['apps/oink']['version'], version)
        rust_lock = tomllib.loads((ROOT / 'Cargo.lock').read_text(encoding='utf-8'))
        workspace = [p for p in rust_lock['package'] if p['name'].startswith('oink-')]
        self.assertEqual(len(workspace), len(cargo['workspace']['members']))
        self.assertTrue(all(p['version'] == version for p in workspace))

    def test_workflow_contract_and_only_draft_can_write_contents(self):
        workflow=(ROOT/'.github/workflows/release.yml').read_text()
        self.assertEqual(workflow.count('contents: write'),1)
        self.assertIn('  draft:\n    needs: package',workflow)
        self.assertIn('--public-version',workflow)
        self.assertIn("vars.MELDOW_RELEASE_ENABLED == 'true'", workflow)
        self.assertIn("github.repository == vars.MELDOW_RELEASE_REPOSITORY", workflow)
        self.assertIn("vars.MELDOW_UPLOAD_SYMBOLS == 'true'", workflow)
        self.assertIn('MELDOW_REPORT_REGION: eu',workflow)
        self.assertIn('MELDOW_SENTRY_ORG:',workflow)
        self.assertIn('MELDOW_SENTRY_AUTH_TOKEN:',workflow)
        self.assertNotIn('OINK_REPORT_BUILD_MANIFEST',workflow)
        self.assertNotIn('MACOS_SIGNING_IDENTITY',workflow)
        self.assertIn('MELDOW_APPLE_TEAM_ID:',workflow)
        self.assertNotIn('SPARKLE_PUBLIC_ED_KEY',workflow)
        self.assertIn('github.event.repository.default_branch',workflow)
        self.assertIn('steps.inputs.outputs.sign_windows',workflow)
        self.assertIn("runner.os == 'macOS' && runner.environment == 'github-hosted'", workflow)
        self.assertIn('proto udp from any to any port 443', workflow)
        for filename in ['ci.yml', 'release.yml']:
            self.assertIn('cargo install cargo-about --version 0.9.2 --locked --features cli',
                          (ROOT / '.github/workflows' / filename).read_text())
