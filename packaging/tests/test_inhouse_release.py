"""Offline tests of the in-house release collector. No package is built and nothing is published."""
import json
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path[:0] = [str(ROOT / 'packaging/macos'), str(ROOT / 'build-support')]
import inhouse_release as inhouse
import release_dmg
from provenance import digest

COMMIT = 'a' * 40
TREE = 'b' * 64
BUILD = 77
VERSION = inhouse.release_version(inhouse.IDENTITY['version'], COMMIT, BUILD)
CERTIFICATE = inhouse.IDENTITY['macos']['signing_certificate_sha1']
MAC = f'Meldow-Test-{VERSION}-macos-arm64-local'
WINDOWS = f'Meldow-Test-{VERSION}-windows-x64.msi'


class InhouseRelease(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        tree = patch.object(inhouse, 'source_tree_sha256', return_value=TREE)
        tree.start()
        self.addCleanup(tree.stop)
        self.mac = self.root / 'mac'
        self.windows = self.root / 'windows' / TREE / 'windows-x64'
        self.mac.mkdir()
        self.windows.mkdir(parents=True)
        self.common = dict(product='Meldow Test', version=VERSION, build=BUILD, source_commit=COMMIT,
                           source_tree_sha256=TREE)
        self.write_mac()
        self.write_windows()

    def artifact(self, directory, name, data):
        path = directory / name
        path.write_bytes(data)
        return dict(name=name, size=len(data), sha256=digest(path))

    def write_mac(self, **changes):
        record = dict(self.common, signing='self-signed', signing_certificate_sha1=CERTIFICATE, notarized=False,
                      architecture='arm64', minimum_os=inhouse.IDENTITY['macos_minimum'], distribution='local-test',
                      update_policy='sparkle', sparkle=dict(version=inhouse.sparkle.VERSION,
                                                           archive_sha256=inhouse.sparkle.SHA256,
                                                           public_key_configured=True),
                      archive=self.artifact(self.mac, MAC + '.zip', b'mac package'),
                      disk_image=self.artifact(self.mac, MAC + '.dmg', b'disk image'))
        (self.mac / 'local-build.json').write_text(json.dumps({**record, **changes}))

    def write_windows(self, **changes):
        record = dict(self.common, signing='unsigned', update_test_feed=None, update_test_fail_health=False,
                      architecture='x64', minimum_os=inhouse.IDENTITY['windows_minimum'],
                      minimumWindowsBuild=inhouse.IDENTITY['minimumWindowsBuild'], protocol_baseline=1,
                      upgrade_code=inhouse.IDENTITY['windows']['upgrade_code'], updater_included=True,
                      collector_included=True, artifacts=[self.artifact(self.windows, WINDOWS, b'windows package')])
        (self.windows / 'release.json').write_text(json.dumps({**record, **changes}))

    def stage(self, platform):
        packages = self.mac if platform == 'macos' else self.root / 'windows'
        output = self.root / 'staged' / platform
        output.parent.mkdir(exist_ok=True)
        inhouse.stage(platform, packages, output, BUILD, COMMIT)
        return output

    def test_stage_copies_the_package_with_one_shared_record(self):
        for platform, names in [('macos', [MAC + '.zip', MAC + '.dmg']), ('windows', [WINDOWS])]:
            output = self.stage(platform)
            item = json.loads((output / f'package-{platform}.json').read_text())
            self.assertEqual({key: item[key] for key in self.common}, self.common)
            self.assertEqual([asset['name'] for asset in inhouse.installers(item)], names)
            for asset in inhouse.installers(item):
                self.assertEqual(asset['sha256'], digest(output / asset['name']))
            self.assertCountEqual((path.name for path in output.iterdir()), [f'package-{platform}.json', *names])
            if platform == 'macos':
                self.assertEqual(item['update_policy'], 'sparkle')
                self.assertTrue(item['sparkle']['public_key_configured'])
            else:
                self.assertTrue(item['updater_included'] and item['collector_included'])
                self.assertEqual(item['minimumWindowsBuild'], inhouse.IDENTITY['minimumWindowsBuild'])
            with self.assertRaises(FileExistsError):
                inhouse.stage(platform, self.mac if platform == 'macos' else self.root / 'windows', output, BUILD, COMMIT)
        self.assertEqual(item['signing'], 'unsigned')
        self.assertNotIn('signing_certificate_sha1', item)

    def test_only_a_self_signed_mac_package_is_accepted(self):
        for changes in (dict(signing='ad-hoc'), dict(notarized=True)):
            with self.subTest(changes=changes), self.assertRaisesRegex(ValueError, 'self-signed'):
                self.write_mac(**changes)
                inhouse.packaged('macos', self.mac)
        self.write_mac()
        _, item = inhouse.packaged('macos', self.mac)
        self.assertEqual((item['signing'], item['signing_certificate_sha1']), ('self-signed', CERTIFICATE))

    def test_dmg_rejects_non_test_or_changed_zip_before_extraction(self):
        receipt = self.mac / 'local-build.json'
        record = json.loads(receipt.read_bytes())
        record.pop('disk_image')
        (self.mac / (MAC + '.dmg')).unlink()
        with patch.object(release_dmg.subprocess, 'run') as command:
            for change in (dict(product='Meldow'), dict(version='1.0.0'), dict(distribution='public'),
                           dict(source_commit=None), dict(signing_certificate_sha1='CD' * 20),
                           dict(update_policy='disabled'), dict(archive={**record['archive'], 'sha256': '0' * 64})):
                with self.subTest(change=change), self.assertRaises(ValueError):
                    receipt.write_text(json.dumps({**record, **change}))
                    release_dmg.package(self.mac)
            command.assert_not_called()

    def test_dmg_checks_signed_bundle_and_preserves_archive(self):
        receipt = self.mac / 'local-build.json'
        record = json.loads(receipt.read_bytes())
        image = record.pop('disk_image')
        (self.mac / image['name']).unlink()
        receipt.write_text(json.dumps(record))
        archive = self.mac / record['archive']['name']
        channel = ('https://example.test/feed.xml', 'test key')

        def unpack(args, *, check):
            self.assertTrue(check)
            self.assertEqual(args[:-1], ['/usr/bin/ditto', '-x', '-k', archive])
            resources = args[-1] / 'Meldow Test.app/Contents/Resources'
            resources.mkdir(parents=True)
            metadata = {k: v for k, v in record.items() if k != 'archive'}
            (resources / 'meldow-build.json').write_text(json.dumps(metadata))

        def create(app, path, scratch):
            self.assertEqual(app, scratch / 'unpacked/Meldow Test.app')
            self.assertEqual(path, scratch / image['name'])
            path.write_bytes(b'disk image')

        with patch.object(release_dmg, 'verify_policy', return_value=channel), \
                patch.object(release_dmg.subprocess, 'run', side_effect=unpack), \
                patch.object(release_dmg, 'verify_published_app') as signature, \
                patch.object(release_dmg, 'verify_local') as policy, \
                patch.object(release_dmg.dmg, 'create', side_effect=create) as create_image:
            release_dmg.package(self.mac)
            with self.assertRaises(FileExistsError):
                release_dmg.package(self.mac)
            app = create_image.call_args.args[0]
            signature.assert_called_once_with(app, 'app.meldow.test', CERTIFICATE)
            policy.assert_called_once_with(app, CERTIFICATE, channel)
        self.assertEqual(json.loads(receipt.read_bytes()), {**record, 'disk_image': image})
        self.assertEqual(digest(archive), record['archive']['sha256'])
        self.assertEqual(digest(self.mac / image['name']), image['sha256'])

    def test_only_one_plain_unsigned_windows_installer_is_accepted(self):
        for changes in (dict(signing='signed'), dict(update_test_feed='http://127.0.0.1:1/'),
                        dict(update_test_fail_health=True), dict(artifacts=[])):
            with self.subTest(changes=changes), self.assertRaisesRegex(ValueError, 'unsigned Windows installer'):
                self.write_windows(**changes)
                inhouse.packaged('windows', self.root / 'windows')
        second = self.root / 'windows' / ('c' * 64) / 'windows-x64'
        second.mkdir(parents=True)
        (second / 'release.json').write_text('{}')
        with self.assertRaisesRegex(ValueError, 'one Windows package record'):
            inhouse.packaged('windows', self.root / 'windows')

    def test_a_package_of_another_commit_build_or_tree_is_rejected(self):
        directory, item = inhouse.packaged('macos', self.mac)
        self.assertEqual(inhouse.verified_files(item, directory, BUILD, COMMIT),
                         [directory / (MAC + '.zip'), directory / (MAC + '.dmg')])
        for build, commit in ((BUILD + 1, COMMIT), (BUILD, 'c' * 40)):
            with self.subTest(build=build, commit=commit), self.assertRaisesRegex(ValueError, 'checkout, commit or build'):
                inhouse.verified_files(item, directory, build, commit)
        for key, value in (('product', 'Oink'), ('version', inhouse.IDENTITY['version']), ('source_tree_sha256', 'c' * 64)):
            with self.subTest(key=key), self.assertRaisesRegex(ValueError, 'checkout, commit or build'):
                inhouse.verified_files({**item, key: value}, directory, BUILD, COMMIT)

    def test_stage_requires_update_eligible_test_apps(self):
        for change in (dict(distribution='public'), dict(signing_certificate_sha1='CD' * 20),
                       dict(update_policy='disabled'), dict(sparkle={'public_key_configured': False})):
            with self.subTest(change=change), self.assertRaisesRegex(ValueError, 'Sparkle'):
                self.write_mac(**change)
                self.stage('macos')
        for change in (dict(upgrade_code='another'), dict(updater_included=False),
                       dict(collector_included=False), dict(minimumWindowsBuild=0)):
            with self.subTest(change=change), self.assertRaisesRegex(ValueError, 'update worker'):
                self.write_windows(**change)
                self.stage('windows')

    def test_disk_image_is_required_and_rechecked_after_download(self):
        image = self.mac / (MAC + '.dmg')
        image.unlink()
        with self.assertRaisesRegex(ValueError, 'differs from its record'):
            self.stage('macos')
        self.write_mac()
        staged = self.stage('macos')
        self.stage('windows')
        (staged / image.name).write_bytes(b'disk swap!')
        with self.assertRaisesRegex(ValueError, 'differs from its record'):
            inhouse.assemble(self.root / 'staged', self.root / 'release', BUILD, COMMIT, self.root / 'notes.txt')
        self.assertFalse((self.root / 'release').exists())

    def test_a_changed_renamed_or_linked_file_is_rejected(self):
        directory, item = inhouse.packaged('macos', self.mac)
        path = directory / item['artifact']['name']
        for artifact in (dict(item['artifact'], size=1), dict(item['artifact'], sha256='0' * 64),
                         dict(item['artifact'], name='../' + path.name), dict(item['artifact'], name='Meldow.msi')):
            with self.subTest(artifact=artifact), self.assertRaisesRegex(ValueError, 'differs from its record'):
                inhouse.verified_files({**item, 'artifact': artifact}, directory, BUILD, COMMIT)
        with self.assertRaisesRegex(ValueError, 'differs from its record'):
            inhouse.verified_files({**item, 'disk_image': item['artifact']}, directory, BUILD, COMMIT)
        original = self.root / 'elsewhere.zip'
        path.rename(original)
        path.symlink_to(original)
        with self.assertRaisesRegex(ValueError, 'differs from its record'):
            inhouse.verified_files(item, directory, BUILD, COMMIT)

    def export(self, output, commit, *, version, tree):
        output.mkdir()
        archive = self.artifact(output, f'Meldow-{version}-source-{commit[:12]}.tar.gz', b'source archive')
        (output / 'SHA256SUMS').write_text(f"{archive['sha256']}  {archive['name']}\n", encoding='ascii')
        return archive

    def test_draft_assets_list_both_packages_and_the_source(self):
        for platform in inhouse.PLATFORM_FIELDS:
            self.stage(platform)
        notes = self.root / 'notes.txt'
        notes.write_text('## English\n\nInstructions.\n', encoding='utf-8')
        output = self.root / 'release'
        with patch.object(inhouse.source_archive, 'export', side_effect=self.export) as export:
            version, files = inhouse.assemble(self.root / 'staged', output, BUILD, COMMIT, notes)
        export.assert_called_once_with(output, COMMIT, version=inhouse.IDENTITY['version'], tree=TREE)
        self.assertEqual(version, VERSION)
        names = [MAC + '.zip', MAC + '.dmg', WINDOWS,
                 f"Meldow-{inhouse.IDENTITY['version']}-source-{COMMIT[:12]}.tar.gz"]
        self.assertEqual([path.name for path in files], [*names, 'SHA256SUMS'])
        sums = (output / 'SHA256SUMS').read_text(encoding='ascii').splitlines()
        self.assertEqual(sorted(sums), sorted(f'{digest(output / name)}  {name}' for name in names))
        text = (output / 'notes.md').read_text(encoding='utf-8')
        self.assertTrue(text.startswith(f'# Meldow Test {VERSION}\n'))
        self.assertTrue(text.endswith('## English\n\nInstructions.\n'))
        for expected in (COMMIT, CERTIFICATE, *names, *(line[:64] for line in sums)):
            self.assertIn(expected, text)

    def test_a_draft_needs_both_platforms_from_the_same_build(self):
        self.stage('macos')
        with patch.object(inhouse.source_archive, 'export') as export:
            with self.assertRaisesRegex(ValueError, 'both platform packages'):
                inhouse.assemble(self.root / 'staged', self.root / 'release', BUILD, COMMIT, self.root / 'notes.txt')
            output = self.stage('windows')
            record = output / 'package-windows.json'
            record.write_text(json.dumps({**json.loads(record.read_text()), 'platform': 'macos'}))
            with self.assertRaisesRegex(ValueError, 'another platform'):
                inhouse.assemble(self.root / 'staged', self.root / 'release', BUILD, COMMIT, self.root / 'notes.txt')
            export.assert_not_called()
        self.assertFalse((self.root / 'release').exists())

    def test_release_stays_a_draft_and_never_reuses_a_build(self):
        files = [self.root / 'package.zip']
        with patch.object(inhouse.subprocess, 'run', return_value=SimpleNamespace(returncode=0)) as run:
            with self.assertRaisesRegex(ValueError, 'higher build'):
                inhouse.draft(self.root, VERSION, COMMIT, files, 'example/meldow')
            self.assertEqual(run.call_count, 1)
        with patch.object(inhouse.subprocess, 'run', return_value=SimpleNamespace(returncode=1)) as run:
            for repository in ('', 'example', 'example/meldow/extra', 'example/mel dow'):
                with self.subTest(repository=repository), self.assertRaisesRegex(ValueError, 'owner/name'):
                    inhouse.draft(self.root, VERSION, COMMIT, files, repository)
            run.assert_not_called()
            inhouse.draft(self.root, VERSION, COMMIT, files, 'example/meldow')
        view, create = (call.args[0] for call in run.call_args_list)
        self.assertEqual(view, ['gh', 'release', 'view', 'v' + VERSION, '--repo', 'example/meldow'])
        self.assertEqual(create[:5], ['gh', 'release', 'create', 'v' + VERSION, '--repo'])
        for flag in ('--draft', '--prerelease'):
            self.assertIn(flag, create)
        self.assertEqual(create[create.index('--target') + 1], COMMIT)
        self.assertEqual(create[-1], str(files[0]))

    def test_workflow_isolates_packaging_from_draft_and_test_publication(self):
        workflow = (ROOT / '.github/workflows/inhouse-packages.yml').read_text()
        triggers = workflow.split('on:\n', 1)[1].split('permissions:\n', 1)[0]
        self.assertEqual([line for line in triggers.splitlines() if line.startswith('  ') and line[2] != ' '],
                         ['  workflow_dispatch:'])
        self.assertEqual(workflow.count('contents: write'), 2)
        self.assertIn('  draft:\n    needs: package', workflow)
        packaging, publishing = workflow.split('\n  draft:\n', 1)
        self.assertNotIn('contents: write', packaging)
        draft, publish_test = publishing.split('\n  publish-test:\n', 1)
        self.assertIn('contents: write', draft)
        self.assertIn('contents: write', publish_test)
        self.assertLess(packaging.index('rm -f "$RUNNER_TEMP/inhouse-signing.p12"'),
                        packaging.index('packaging/macos/release_dmg.py'))
        self.assertLess(packaging.index('packaging/macos/release_dmg.py'),
                        packaging.index('inhouse_release.py stage'))
        self.assertIn("github.repository_owner != 'oinkvm'", workflow)
        self.assertIn('--signing-certificate', workflow)
        self.assertNotIn('--public-version', workflow)
        self.assertNotIn('MELDOW_APPLE_TEAM_ID', workflow)
        for secret in ('MELDOW_INHOUSE_SIGNING_P12', 'MELDOW_INHOUSE_SIGNING_PASSWORD'):
            self.assertIn('secrets.' + secret, workflow)
        self.assertEqual(workflow.count('persist-credentials: false'), workflow.count('uses: actions/checkout@'))
        instructions = (ROOT / '.github/inhouse-release-notes.txt').read_text(encoding='utf-8')
        for heading in ('## English', '## 简体中文', 'DMG', 'ZIP'):
            self.assertIn(heading, instructions)
        self.assertEqual(instructions.count('xattr -dr com.apple.quarantine "/Applications/Meldow Test.app"'), 2)


if __name__ == '__main__':
    unittest.main()
