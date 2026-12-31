"""Mac packaging tests. Only the hosted DMG check downloads pinned tools. No app is launched."""
import contextlib
import io
import json
import os
from pathlib import Path
import plistlib
import re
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
import release_dmg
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
        if os.name != 'nt':  # Windows keeps no executable bit to change.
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

    def test_only_the_host_of_an_enabled_channel_names_the_feed(self):
        feed, key = 'https://updates.example/mac/v1/1/stable/appcast.xml', 'A' * 43 + '='
        public = self.root / 'public/Meldow.app'
        public.parent.mkdir()
        local.stage_app(public, self.binaries, local.I['version'], BUILD, (feed, key), public=True)
        host = plistlib.loads((public / 'Contents/Info.plist').read_bytes())
        self.assertEqual((host['SUFeedURL'], host['SUPublicEDKey']), (feed, key))
        for name in ('SUEnableAutomaticChecks', 'SURequireSignedFeed', 'SUVerifyUpdateBeforeExtraction'):
            self.assertIs(host[name], True)
        self.assertIs(host['SUAutomaticallyUpdate'], False)
        self.assertEqual(host['CFBundleShortVersionString'], local.I['version'])
        helper = plistlib.loads((public / 'Contents/Helpers/Meldow.app/Contents/Info.plist').read_bytes())
        self.assertIs(helper['SUEnableAutomaticChecks'], False)
        for info in (host, helper):
            # The marker would keep a released package from opening at login.
            self.assertNotIn('MeldowLocalBuild', info)
            self.assertNotIn('MeldowAppGroup', info)
        self.assertFalse({'SUFeedURL', 'SUPublicEDKey'} & set(helper))
        local.verify_update_transport(host, feed)
        with self.assertRaisesRegex(RuntimeError, 'feed URL'):
            local.verify_update_transport(host)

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

    def test_package_follows_the_feed_only_with_a_complete_channel(self):
        policy = json.loads((ROOT / 'packaging/update-trust.json').read_bytes())
        location = self.root / 'packaging/update-trust.json'
        location.parent.mkdir()
        with patch.dict(local.I['binaries'], {'agent': '../external-program'}):
            with self.assertRaisesRegex(ValueError, 'executable names'):
                local.verify_policy()
        key = 'A' * 43 + '='
        enabled = {**policy, 'repository': 'example/meldow', 'feed_origin': 'https://updates.example',
                   'mac': {**policy['mac'], 'enabled': True, 'public_key': key}}

        def channel(changed):
            location.write_text(json.dumps(changed))
            return local.verify_policy()
        with patch.object(local, 'ROOT', self.root):
            self.assertIsNone(channel({**policy, 'mac': {**policy['mac'], 'enabled': False}}))
            self.assertEqual(channel(enabled), (
                f"https://updates.example/mac/v1/{policy['mac']['epoch']}/stable/appcast.xml", key))
            self.assertEqual(channel({**enabled, 'feed_origin': 'https://example.github.io/meldow'})[0],
                             f"https://example.github.io/meldow/mac/v1/{policy['mac']['epoch']}/stable/appcast.xml")
            for field, value in [('sparkle_archive_sha256', '0' * 64), ('enabled', 'yes')]:
                with self.subTest(field=field), self.assertRaisesRegex(ValueError, 'pinned Sparkle'):
                    channel({**policy, 'mac': {**policy['mac'], field: value}})
            for value in (None, 'key', 'A' * 44, 7):
                with self.subTest(public_key=value), self.assertRaisesRegex(ValueError, 'public key'):
                    channel({**enabled, 'mac': {**enabled['mac'], 'public_key': value}})
            for field in ('repository', 'feed_origin'):
                with self.subTest(missing=field), self.assertRaises(ValueError):
                    channel({**enabled, field: None})

    def test_public_package_needs_the_certificate_and_names_no_commit(self):
        arguments = ['local_app.py', '--binaries', str(self.binaries), '--source-tree-sha256', TREE,
                     '--build', str(BUILD), '--sparkle-cache', str(self.root), '--output', str(self.root / 'fresh')]
        with patch.object(local, 'package') as package, patch.object(sys, 'platform', 'darwin'), \
                contextlib.redirect_stderr(io.StringIO()):
            for extra in ([], ['--public-version'], ['--public-version', '--source-commit', COMMIT]):
                with self.subTest(extra=extra), patch.object(sys, 'argv', arguments + extra), \
                        self.assertRaises(SystemExit):
                    local.main()
            package.assert_not_called()
        self.assertEqual(local.archive_name('1.2.3', public=True), 'Meldow-1.2.3-macos-arm64.zip')
        self.assertEqual(local.archive_name(VERSION), f'Meldow-{VERSION}-macos-arm64-local.zip')
        channel = ('https://updates.example/appcast.xml', 'A' * 43 + '=')
        test = local.local_metadata(COMMIT, TREE, VERSION, BUILD, 'AB' * 20, channel)
        public = local.local_metadata(None, TREE, local.I['version'], BUILD, 'AB' * 20, channel)
        self.assertEqual((test['distribution'], test['update_policy']), ('local-test', 'sparkle'))
        self.assertEqual((public['distribution'], public['source_commit']), ('public', None))
        self.assertIs(public['sparkle']['public_key_configured'], True)
        self.assertEqual(set(local.DISABLED) - set(test['disabled_features']), {'automatic_updates'})
        self.assertEqual(set(local.DISABLED) - set(public['disabled_features']),
                         {'automatic_updates', 'launch_at_login'})
        offline = local.local_metadata(COMMIT, TREE, VERSION, BUILD)
        self.assertEqual((offline['update_policy'], offline['disabled_features']), ('disabled', local.DISABLED))

    def test_rejected_input_cannot_leave_a_partial_application(self):
        args = SimpleNamespace(output=self.root / 'fresh', source_commit=COMMIT, public_version=False,
                               source_tree_sha256=TREE, source_inventory=None, build=BUILD, signing_certificate=None)
        with patch.object(local, 'verify_source', side_effect=ValueError('dirty checkout')), \
                patch.object(local, 'sign_local') as signer:
            with self.assertRaisesRegex(ValueError, 'dirty checkout'):
                local.package(args)
            signer.assert_not_called()
        self.assertFalse(args.output.exists())

    def test_signing_kind_is_recorded_with_the_certificate(self):
        adhoc = local.local_metadata(COMMIT, TREE, VERSION, BUILD)
        self.assertEqual(adhoc['signing'], 'ad-hoc')
        self.assertNotIn('signing_certificate_sha1', adhoc)
        signed = local.local_metadata(COMMIT, TREE, VERSION, BUILD, 'AB' * 20)
        self.assertEqual((signed['signing'], signed['signing_certificate_sha1']), ('self-signed', 'AB' * 20))
        self.assertEqual({k: v for k, v in signed.items() if not k.startswith('signing')},
                         {k: v for k, v in adhoc.items() if k != 'signing'})

    def test_certificate_needs_an_existing_file_and_its_password(self):
        certificate = self.root / 'identity.p12'
        arguments = ['local_app.py', '--binaries', str(self.binaries), '--source-commit', COMMIT,
                     '--source-tree-sha256', TREE, '--build', str(BUILD), '--sparkle-cache', str(self.root),
                     '--output', str(self.root / 'fresh'), '--signing-certificate', str(certificate)]
        environment = {k: v for k, v in os.environ.items() if k != local.PASSWORD}
        with patch.object(local, 'package') as package, patch.object(sys, 'platform', 'darwin'), \
                patch.object(sys, 'argv', arguments), contextlib.redirect_stderr(io.StringIO()):
            for exists, password in ((False, 'secret'), (True, None)):
                if exists:
                    certificate.write_bytes(b'fixture')
                supplied = {local.PASSWORD: password} if password else {}
                with self.subTest(exists=exists, password=password), \
                        patch.dict(os.environ, {**environment, **supplied}, clear=True), \
                        self.assertRaises(SystemExit):
                    local.main()
            package.assert_not_called()

    def inert_images(self):
        # These executables do nothing, have isolated example identifiers and
        # are never launched.
        image = self.root / 'test-image'
        subprocess.run(['xcrun', 'clang', '-arch', 'arm64', '-mmacosx-version-min=14.2', '-x', 'c', '-',
                        '-Wl,-rpath,@executable_path/../Frameworks', '-o', image],
                       input=b'int main(void) { return 0; }\n', check=True)
        for role in local.ROLES:
            shutil.copyfile(image, self.binaries / local.I['binaries'][role])
        return {local.I['binaries'][role]: digest(image) for role in local.ROLES}

    def throwaway_identity(self):
        # A throwaway certificate made here. Apple's LibreSSL writes a PKCS #12
        # file that every supported macOS imports.
        password = 'throwaway'
        key, certificate, identity = (self.root / name for name in ('key.pem', 'certificate.pem', 'identity.p12'))
        (self.root / 'request.cnf').write_text(
            '[req]\ndistinguished_name=dn\nx509_extensions=ext\nprompt=no\n[dn]\nCN=Meldow test signing\n'
            '[ext]\nbasicConstraints=critical,CA:false\nkeyUsage=critical,digitalSignature\n'
            'extendedKeyUsage=critical,codeSigning\n')
        quiet = dict(check=True, capture_output=True)
        subprocess.run(['/usr/bin/openssl', 'req', '-x509', '-newkey', 'rsa:2048', '-sha256', '-days', '2', '-nodes',
                        '-keyout', key, '-out', certificate, '-config', self.root / 'request.cnf'], **quiet)
        subprocess.run(['/usr/bin/openssl', 'pkcs12', '-export', '-inkey', key, '-in', certificate, '-out', identity,
                        '-passout', 'pass:' + password], **quiet)
        return identity, password

    @unittest.skipUnless(sys.platform == 'darwin' and os.environ.get('MELDOW_TEST_SELF_SIGNING') == '1',
                         'changes the keychain search list while it runs; set MELDOW_TEST_SELF_SIGNING=1')
    def test_self_signed_builds_share_one_stable_requirement(self):
        identity, password = self.throwaway_identity()
        search_list = subprocess.check_output(['security', 'list-keychains', '-d', 'user'])
        files = self.inert_images()
        mac = {**local.I['macos'], 'ui_id': 'org.example.meldow.ui', 'agent_id': 'org.example.meldow.agent'}
        builds = []
        with patch.dict(local.I, {'bundle_id': 'org.example.meldow', 'macos': mac}):
            for name in ('first', 'second'):
                scratch = self.root / name
                scratch.mkdir()
                app = scratch / 'Meldow.app'
                local.stage_app(app, self.binaries, VERSION, BUILD)
                local.strip_verified_copies(app, files)
                # Different content gives each build its own code hash.
                (app / 'Contents/Resources/build-marker').write_text(name)
                with local.self_signed_identity(identity, password, scratch) as fingerprint:
                    local.sign_local(app, scratch, fingerprint)
                self.assertFalse((scratch / 'signing.keychain-db').exists())
                local.verify_local(app, fingerprint)
                with self.assertRaisesRegex(RuntimeError, 'ad-hoc'):
                    local.verify_local(app)
                described = subprocess.run(['/usr/bin/codesign', '-d', '--verbose=4', '-r-', app],
                                           check=True, capture_output=True, text=True)
                builds.append((described.stdout, re.search(r'^CDHash=(\w+)$', described.stderr, re.M)[1]))
            local.verified_zip(app, scratch, VERSION, fingerprint)
        (first, first_hash), (second, second_hash) = builds
        self.assertEqual(first, second)
        self.assertIn('certificate leaf = H"' + fingerprint.lower(), first)
        self.assertNotEqual(first_hash, second_hash)
        self.assertEqual(subprocess.check_output(['security', 'list-keychains', '-d', 'user']), search_list)
        with self.assertRaises(RuntimeError), local.self_signed_identity(identity, 'wrong', self.root):
            self.fail('a wrong password must not yield an identity')
        self.assertFalse((self.root / 'signing.keychain-db').exists())
        self.assertEqual(subprocess.check_output(['security', 'list-keychains', '-d', 'user']), search_list)

    def test_public_dmg_rejects_mismatched_inputs_before_extracting(self):
        version = local.I['version']
        archive = self.root / local.archive_name(version, public=True)
        archive.write_bytes(b'original')
        record = local.local_metadata(None, TREE, version, BUILD, local.I['macos']['signing_certificate_sha1'])
        record['archive'] = dict(name=archive.name, size=archive.stat().st_size, sha256=digest(archive))
        receipt = self.root / 'local-build.json'
        with patch.object(subprocess, 'run') as command:
            for change in ({'distribution': 'local-test', 'source_commit': COMMIT},
                           {'signing_certificate_sha1': '00' * 20},
                           {'archive': {**record['archive'], 'sha256': '0' * 64}}):
                with self.subTest(change=change), self.assertRaises(ValueError):
                    receipt.write_text(json.dumps({**record, **change}))
                    release_dmg.package(self.root)
            command.assert_not_called()
        self.assertFalse(archive.with_suffix('.dmg').exists())

    @unittest.skipUnless(sys.platform == 'darwin' and os.environ.get('MELDOW_TEST_SELF_SIGNING') == '1'
                         and os.environ.get('RUNNER_ENVIRONMENT') == 'github-hosted',
                         'requires a hosted Mac with throwaway signing and pinned DMG tools')
    def test_public_dmg_mounts_the_same_signed_app_as_the_update_zip(self):
        identity, password = self.throwaway_identity()
        files = self.inert_images()
        version = local.I['version']
        mac = {**local.I['macos'], 'ui_id': 'org.example.meldow.ui', 'agent_id': 'org.example.meldow.agent'}
        scratch = self.root / 'signing'
        scratch.mkdir()
        with patch.dict(local.I, {'bundle_id': 'org.example.meldow', 'macos': mac}):
            app = scratch / mac['app']
            local.stage_app(app, self.binaries, version, BUILD, public=True)
            local.strip_verified_copies(app, files)
            with local.self_signed_identity(identity, password, scratch) as fingerprint:
                mac['signing_certificate_sha1'] = fingerprint
                record = local.local_metadata(None, TREE, version, BUILD, fingerprint)
                (app / 'Contents/Resources' / local.I['metadata_file']).write_text(json.dumps(record))
                local.sign_local(app, scratch, fingerprint)
            archive = local.verified_zip(app, scratch, version, fingerprint, public=True)
            packages = self.root / 'packages'
            packages.mkdir()
            archive = archive.rename(packages / archive.name)
            record['archive'] = dict(name=archive.name, size=archive.stat().st_size, sha256=digest(archive))
            receipt = packages / 'local-build.json'
            receipt.write_text(json.dumps(record))
            original = json.loads(receipt.read_bytes())
            with patch.object(sys, 'path', sys.path.copy()):
                release_dmg.package(packages)
            image = archive.with_suffix('.dmg')
            self.assertGreater(image.stat().st_size, 0)
            # Compare the delivered image with the original signed bundle, before the ZIP round trip.
            release_dmg.dmg.verify_image(image, app)
            self.assertEqual(digest(archive), original['archive']['sha256'])
            expected = dict(name=image.name, size=image.stat().st_size, sha256=digest(image))
            self.assertEqual(json.loads(receipt.read_bytes()), {**original, 'disk_image': expected})
            with self.assertRaises(FileExistsError):
                release_dmg.package(packages)

    @unittest.skipUnless(sys.platform == 'darwin', 'requires macOS codesign, clang and ditto')
    def test_adhoc_signatures_survive_zip_on_inert_example_images(self):
        # No private signing credentials are required.
        files = self.inert_images()
        mac = {**local.I['macos'], 'ui_id': 'org.example.meldow.ui', 'agent_id': 'org.example.meldow.agent'}
        channel = ('https://updates.example/mac/v1/1/stable/appcast.xml', 'A' * 43 + '=')
        kinds = dict(test=(VERSION, {}), public=(local.I['version'], dict(channel=channel, public=True)))
        with patch.dict(local.I, {'bundle_id': 'org.example.meldow', 'macos': mac}):
            for kind, (version, package) in kinds.items():
                with self.subTest(kind=kind):
                    scratch = self.root / kind
                    scratch.mkdir()
                    app = scratch / 'Meldow.app'
                    local.stage_app(app, self.binaries, version, BUILD, **package)
                    if cache := os.environ.get('MELDOW_TEST_SPARKLE_CACHE'):
                        distribution = local.offline_sparkle(Path(cache), scratch)
                        framework = local.embed_sparkle(app, distribution)
                        local.run('/usr/bin/codesign', '--verify', '--deep', '--strict', framework)
                    local.strip_verified_copies(app, files)
                    local.sign_local(app, scratch)
                    local.verify_local(app, **package)
                    # A package is never accepted as the other kind.
                    other = next(options for name, (_, options) in kinds.items() if name != kind)
                    with self.assertRaises(RuntimeError):
                        local.verify_local(app, **other)
                    archive = local.verified_zip(app, scratch, version, **package)
                    self.assertEqual(archive.name, local.archive_name(version, kind == 'public'))
                    self.assertFalse((app / 'Contents/PlugIns').exists())
                    self.assertFalse((app / 'Contents/Resources/AudioPlugin').exists())
        self.assertTrue(all(digest(self.binaries / name) == checksum for name, checksum in files.items()))
