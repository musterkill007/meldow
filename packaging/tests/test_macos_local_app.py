"""Offline tests of the local Mac assembler. No application is launched or registered."""
import json
import os
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path[:0] = [str(ROOT / 'packaging/macos'), str(ROOT / 'build-support')]
import local_app as local
from provenance import digest, source_inventory, source_tree_sha256

COMMIT = 'a' * 40
TREE = 'b' * 64
BUILD = 37
VERSION = local.release_version(local.I['version'], COMMIT, BUILD)


class LocalMacApp(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(suffix='.noindex')
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.app = self.root / 'Meldow.app'
        target = self.root / 'target'
        env = patch.dict(os.environ, {'CARGO_TARGET_DIR': str(target)})
        env.start()
        self.addCleanup(env.stop)
        self.binaries = target / local.TARGET / 'release'
        self.binaries.mkdir(parents=True)
        self.receipt = self.binaries / 'release-build.json'
        for role in local.ROLES:
            binary = self.binaries / local.I['binaries'][role]
            binary.write_bytes(role.encode())
            binary.chmod(0o755)
        self.record = dict(schema=1, provenance='source-tree', source_commit=COMMIT, source_tree_sha256=TREE,
                           target=local.TARGET, build=BUILD, version=VERSION, sparkle=True, collector_included=True,
                           updater_included=False, worker_static_crt=False, update_test_feed=None,
                           update_test_fail_health=False, team_configured=False, report_configured=False,
                           sponsor_configured=False, identity_sha256=digest(ROOT / 'packaging/identity.json'),
                           files={p.name: digest(p) for p in self.binaries.iterdir()})
        self.receipt.write_text(json.dumps(self.record))

    def verify(self):
        return local.verify_binaries(self.binaries, COMMIT, TREE, VERSION, BUILD)

    def test_only_the_matching_offline_arm64_build_is_accepted(self):
        self.assertEqual(self.verify(), self.record['files'])
        for key, value in (
                ('build', BUILD + 1), ('source_commit', 'c' * 40), ('source_tree_sha256', 'c' * 64),
                ('target', 'x86_64-apple-darwin'), ('version', local.I['version']), ('identity_sha256', '0' * 64),
                ('team_configured', True), ('report_configured', True), ('sponsor_configured', True),
                ('update_test_feed', 'test'), ('update_test_fail_health', True), ('sparkle', False),
                ('collector_included', False), ('files', {}), ('files', {'../other': 'f' * 64})):
            with self.subTest(key=key, value=value), self.assertRaises((ValueError, RuntimeError)):
                self.receipt.write_text(json.dumps({**self.record, key: value}))
                self.verify()
        for missing in ('team_configured', 'report_configured', 'sponsor_configured'):
            with self.subTest(missing=missing), self.assertRaises(ValueError):
                self.receipt.write_text(json.dumps({k: v for k, v in self.record.items() if k != missing}))
                self.verify()

    def test_unknown_directory_links_and_changed_binaries_are_rejected(self):
        with self.assertRaisesRegex(ValueError, 'release directory'):
            local.verify_binaries(self.root, COMMIT, TREE, VERSION, BUILD)
        binary = self.binaries / local.I['binaries']['backend']
        binary.write_bytes(b'changed')
        with self.assertRaisesRegex(RuntimeError, 'Binary changed'):
            self.verify()
        original = self.root / 'external'
        binary.rename(original)
        binary.symlink_to(original)
        with self.assertRaisesRegex(ValueError, 'regular executable'):
            self.verify()

    def test_archive_requires_its_original_revision_modes_and_bytes(self):
        source = self.root / 'source'
        source.mkdir()
        file = source / 'Cargo.toml'
        file.write_text('fixture')
        inventory = self.root / 'source-inventory.json'
        tree = source_tree_sha256(source)
        manifest = dict(schema=1, product='Meldow', version=local.I['version'], built_commit=COMMIT,
                        source_tree_sha256=tree, files=source_inventory(source))
        with self.assertRaisesRegex(ValueError, 'adjacent'):
            local.verify_source(COMMIT, tree, None, source)
        inventory.write_text(json.dumps(manifest))
        local.verify_source(COMMIT, tree, inventory, source)
        with self.assertRaisesRegex(ValueError, 'commit'):
            local.verify_source('c' * 40, tree, inventory, source)
        file.chmod(0o755)
        with self.assertRaisesRegex(RuntimeError, 'mode changed'):
            local.verify_source(COMMIT, tree, inventory, source)
        file.chmod(0o644)
        file.write_text('changed')
        with self.assertRaisesRegex(RuntimeError, 'Source changed'):
            local.verify_source(COMMIT, tree, inventory, source)

    def test_existing_outputs_and_install_paths_are_never_used(self):
        previous = self.root / 'previous'
        previous.mkdir()
        sentinel = previous / 'Meldow.app'
        sentinel.write_text('untouched')
        link = self.root / 'redirect'
        link.symlink_to(self.root / 'new', target_is_directory=True)
        with patch.object(local, 'assemble') as assemble:
            for output in (previous, link, self.root / 'Applications/local', self.app / 'Contents/Resources'):
                with self.subTest(output=output), self.assertRaises((FileExistsError, ValueError)):
                    local.package(SimpleNamespace(output=output))
            assemble.assert_not_called()
        self.assertEqual(sentinel.read_text(), 'untouched')
        self.assertFalse(link.exists())
        self.assertTrue(link.is_symlink())

    def test_common_payload_preserves_ids_notices_and_localization(self):
        helper, host_info, ui_info = local.assemble_base(self.app, self.binaries, VERSION, BUILD)
        self.assertEqual(helper, self.app / 'Contents/Helpers/Meldow.app')
        self.assertEqual(host_info['CFBundleIdentifier'], 'app.meldow.workspace')
        self.assertEqual(ui_info['CFBundleIdentifier'], 'app.meldow.workspace.ui')
        windows = json.loads((ROOT / 'apps/oink/src-tauri/tauri.conf.json').read_text(encoding='utf-8'))['bundle']
        self.assertEqual(windows['publisher'], local.I['publisher'])
        self.assertEqual(windows['copyright'], f"© 2026 {local.I['publisher']}. Based on Oink © 2026 Hachiwii.")
        for bundle, info in ((self.app, host_info), (helper, ui_info)):
            self.assertEqual(info['NSHumanReadableCopyright'], windows['copyright'])
            self.assertNotIn('MeldowLocalBuild', info)
            self.assertNotIn('MeldowAppGroup', info)
            self.assertNotIn('SUFeedURL', info)
            local.verify_localizations(bundle, info, permissions=bundle == self.app)
            self.assertTrue((bundle / 'Contents/Resources/icon.icns').is_file())
        for name in ['LICENSE', 'NOTICE', 'LICENSE-ADDITIONAL-TERMS.md', 'third-party-licenses.json']:
            self.assertEqual(digest(self.app / 'Contents/Resources' / name), digest(ROOT / name))
        with self.assertRaises(FileExistsError):
            local.assemble_base(self.app, self.binaries, VERSION, BUILD)

    def test_only_verified_executable_copies_can_proceed_to_signing(self):
        local.stage_app(self.app, self.binaries, VERSION, BUILD)
        for bundle in [self.app, self.app / 'Contents/Helpers/Meldow.app']:
            info = plistlib.loads((bundle / 'Contents/Info.plist').read_bytes())
            self.assertIs(info['MeldowLocalBuild'], True)
            self.assertIs(info['SUEnableAutomaticChecks'], False)
            self.assertNotIn('SUPublicEDKey', info)
            self.assertNotIn('SUFeedURL', info)
            self.assertNotIn('MeldowAppGroup', info)
        with patch.object(local, 'run') as command:
            with self.assertRaisesRegex(ValueError, 'Mach-O'):
                local.strip_verified_copies(self.app, self.record['files'])
            local.staged_images(self.app)['backend'].write_bytes(b'tampered')
            with self.assertRaisesRegex(RuntimeError, 'differs'):
                local.strip_verified_copies(self.app, self.record['files'])
            command.assert_not_called()

    def test_missing_or_modified_sparkle_archive_never_triggers_a_download(self):
        cache = self.root / 'cache'
        cache.mkdir()
        with patch('urllib.request.urlretrieve') as fetch:
            with self.assertRaisesRegex(ValueError, 'offline'):
                local.offline_sparkle(cache, self.root)
            (cache / f'Sparkle-{local.VERSION}.tar.xz').write_bytes(b'changed')
            with self.assertRaisesRegex(RuntimeError, 'hash mismatch'):
                local.offline_sparkle(cache, self.root)
            fetch.assert_not_called()

    def test_configured_update_channel_cannot_be_inherited(self):
        policy = json.loads((ROOT / 'packaging/update-trust.json').read_bytes())
        location = self.root / 'packaging/update-trust.json'
        location.parent.mkdir()
        with patch.dict(local.I['binaries'], {'agent': '../external-program'}):
            with self.assertRaisesRegex(ValueError, 'executable names'):
                local.verify_policy()
        with patch.object(local, 'ROOT', self.root):
            for field, value in [('enabled', True), ('public_key', 'key'), ('sparkle_archive_sha256', '0' * 64)]:
                with self.subTest(field=field), self.assertRaisesRegex(ValueError, 'disabled updates'):
                    location.write_text(json.dumps({**policy, 'mac': {**policy['mac'], field: value}}))
                    local.verify_policy()

    def test_rejected_input_cannot_leave_a_partial_application(self):
        args = SimpleNamespace(output=self.root / 'fresh', source_commit=COMMIT, source_tree_sha256=TREE,
                               source_inventory=None, build=BUILD)
        with patch.object(local, 'verify_source', side_effect=ValueError('dirty checkout')), \
                patch.object(local, 'sign_local') as signer:
            with self.assertRaisesRegex(ValueError, 'dirty checkout'):
                local.package(args)
            signer.assert_not_called()
        self.assertFalse(args.output.exists())

    @unittest.skipUnless(sys.platform == 'darwin', 'requires macOS codesign, clang and ditto')
    def test_adhoc_signatures_survive_zip_on_inert_example_images(self):
        # These executables do nothing, have isolated example identifiers and
        # are never launched. No private signing credentials are required.
        image = self.root / 'test-image'
        subprocess.run(['xcrun', 'clang', '-arch', 'arm64', '-mmacosx-version-min=14.2', '-x', 'c', '-',
                        '-Wl,-rpath,@executable_path/../Frameworks', '-o', image],
                       input=b'int main(void) { return 0; }\n', check=True)
        for role in local.ROLES:
            shutil.copyfile(image, self.binaries / local.I['binaries'][role])
        files = {local.I['binaries'][role]: digest(image) for role in local.ROLES}
        mac = {**local.I['macos'], 'ui_id': 'org.example.meldow.ui', 'agent_id': 'org.example.meldow.agent'}
        with patch.dict(local.I, {'bundle_id': 'org.example.meldow', 'macos': mac}):
            local.stage_app(self.app, self.binaries, VERSION, BUILD)
            if cache := os.environ.get('MELDOW_TEST_SPARKLE_CACHE'):
                distribution = local.offline_sparkle(Path(cache), self.root)
                framework = local.embed_sparkle(self.app, distribution)
                local.run('/usr/bin/codesign', '--verify', '--deep', '--strict', framework)
            local.strip_verified_copies(self.app, files)
            local.sign_local(self.app, self.root)
            local.verify_local(self.app)
            archive = local.verified_zip(self.app, self.root, VERSION)
            self.assertTrue(archive.name.endswith('-local.zip'))
            self.assertFalse((self.app / 'Contents/PlugIns').exists())
            self.assertFalse((self.app / 'Contents/Resources/AudioPlugin').exists())
            self.assertTrue(all(digest(self.binaries / name) == checksum for name, checksum in files.items()))
