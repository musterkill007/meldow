"""Test the Test-edition feed with the public signing fixture from test_feed."""
import base64
import os
from pathlib import Path
import plistlib
import sys
import tempfile
import unittest
from unittest.mock import patch
import xml.etree.ElementTree as ET

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'build-support/update'))
import mac_trial as trial
from test_feed import PEM, PUB, SEED

NOTES = dict(channel='stable', severity='normal', notes={'en': 'Test update', 'zh-Hans': '测试版更新'})
ORIGIN = 'https://raw.githubusercontent.com/example/meldow/meldow-test-feed'


class TestMacTrial(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.site = self.root / 'site'
        self.config = dict(product='app.meldow.test', repository='example/meldow', feed_origin=ORIGIN,
                           mac=dict(enabled=True, epoch='meldow-mac-1', public_key=PUB))
        self.info = {}
        self.embedded = {}
        self.bad_zip_signature = False
        self.select('0.4.23-test', 21)
        for mock in (
            patch.object(trial.feed, 'configuration', return_value=self.config),
            patch.object(trial, 'prepare', return_value=self.root),
            patch.object(trial, 'verify_published_app'),
            patch.object(trial, 'verify_imports'),
            patch.object(trial.mac_release, 'command', side_effect=self.command),
        ):
            mock.start()
            self.addCleanup(mock.stop)

    def select(self, version, build):
        self.archive = self.root / f'Meldow-Test-{version}-macos-arm64-local.zip'
        self.archive.write_bytes(version.encode())
        archive = dict(name=self.archive.name, size=self.archive.stat().st_size, sha256=trial.digest(self.archive))
        self.record = dict(product='Meldow Test', version=version, build=build, artifact=archive,
                           platform='macos', architecture='arm64', distribution='local-test', notarized=False,
                           source_commit='a' * 40, source_tree_sha256='b' * 64, signing='self-signed',
                           signing_certificate_sha1=trial.mac_release.CERTIFICATE, update_policy='sparkle',
                           sparkle=dict(public_key_configured=True))

    def command(self, argv, **kwargs):
        self.assertNotIn(trial.SECRET, os.environ)
        if argv[0] == '/usr/bin/ditto':
            self.assertEqual(argv[1:4], ['-x', '-k', self.archive])
            app = argv[4] / 'Meldow Test.app/Contents'
            (app / 'Resources').mkdir(parents=True)
            info = dict(CFBundleIdentifier='app.meldow.test', CFBundleVersion=str(self.record['build']),
                        CFBundleShortVersionString=self.record['version'].split('-')[0],
                        CFBundleGetInfoString=self.record['version'], MeldowLocalBuild=True,
                        SUEnableAutomaticChecks=True, SUFeedURL=ORIGIN + '/' + trial.RELATIVE,
                        SUVerifyUpdateBeforeExtraction=True, SUPublicEDKey=PUB, SURequireSignedFeed=True)
            (app / 'Info.plist').write_bytes(plistlib.dumps({**info, **self.info}))
            embedded = dict(self.record, distribution='local-test', notarized=False)
            trial.feed.write(app / 'Resources/meldow-build.json', {**embedded, **self.embedded})
            return b''
        self.assertEqual(argv[:-1], [self.root / 'bin/sign_update', '--ed-key-file', '-', '-p'])
        self.assertEqual(kwargs, dict(input=base64.b64encode(SEED)))
        path = argv[-1]
        body = path.read_bytes()
        # Simulate the pinned native signer's format while exercising actual Ed25519 verification.
        with patch.dict(os.environ, PUBLIC_TEST_KEY=PEM):
            signature = trial.feed.sign(body, 'fixture', PUB, secret_env='PUBLIC_TEST_KEY')
        if path == self.archive:
            return base64.b64encode(bytes(64)) if self.bad_zip_signature else signature.encode()
        self.assertEqual(path.suffix, '.xml')
        trailer = f'<!-- sparkle-signatures:\nedSignature: {signature}\nlength: {len(body)}\n-->\n'
        path.write_bytes(body + trailer.encode())
        return b''

    def write(self):
        with patch.dict(os.environ, {trial.SECRET: base64.b64encode(SEED).decode()}):
            return trial.write_appcast(self.site, self.record, self.archive, NOTES, self.root / 'cache')

    def test_first_and_next_test_updates_are_full_signed_zips(self):
        path = self.write()
        self.assertEqual(path, self.site / trial.RELATIVE)
        self.select('0.4.24-test', 22)
        self.write()
        raw = path.read_bytes()
        selected = trial.verify(raw, self.record, self.archive)
        self.assertEqual(selected['build'], 22)
        self.assertEqual(selected['url'], 'https://github.com/example/meldow/releases/download/'
                         'v0.4.24-test/Meldow-Test-0.4.24-test-macos-arm64-local.zip')
        items = ET.fromstring(raw).findall('./channel/item')
        self.assertEqual(len(items), 1)
        encoded = items[0].findtext(f'{{{trial.feed_site.MELDOW}}}releaseNotes')
        self.assertEqual(trial.feed.loads(encoded.encode()), NOTES['notes'])
        self.archive.write_bytes(b'corrupt')
        with self.assertRaisesRegex(ValueError, 'test_archive_digest'):
            trial.verify(raw, self.record, self.archive)

    def test_bad_archive_signature_does_not_replace_the_signed_feed(self):
        path = self.write()
        previous = path.read_bytes()
        self.select('0.4.24-test', 22)
        self.bad_zip_signature = True
        with self.assertRaisesRegex(ValueError, 'crypto'):
            self.write()
        self.assertEqual(path.read_bytes(), previous)

    def test_signed_previous_version_and_build_must_both_increase(self):
        path = self.write()
        previous = path.read_bytes()
        for version, build in [('0.4.24-test', 21), ('0.4.23-test', 22), ('0.4.9-test', 22)]:
            self.select(version, build)
            with self.subTest(version=version), self.assertRaisesRegex(ValueError, 'test_mac_not_monotonic'):
                self.write()
        self.assertEqual(path.read_bytes(), previous)
        path.write_bytes(previous.replace(b'Test update', b'Fake update'))
        self.select('0.4.24-test', 22)
        with self.assertRaisesRegex(ValueError, 'crypto'):
            self.write()

    def test_bundle_must_use_the_separate_signed_test_feed_and_match_commit(self):
        for change in [dict(CFBundleIdentifier='app.meldow.workspace'), dict(MeldowLocalBuild=False),
                       dict(CFBundleShortVersionString='0.4.23-test'), dict(SURequireSignedFeed=False),
                       dict(SUPublicEDKey='wrong'), dict(SUFeedURL='https://example.github.io/meldow')]:
            self.info = change
            with self.subTest(change=change), self.assertRaises((ValueError, RuntimeError)):
                self.write()
        self.info = {}
        self.embedded = dict(source_commit='c' * 40)
        with self.assertRaisesRegex(ValueError, 'test_mac_provenance'):
            self.write()
        trial.prepare.assert_not_called()

    def test_no_fallback_to_another_secret_or_channel(self):
        with patch.dict(os.environ, {trial.mac_release.SECRET: base64.b64encode(SEED).decode()}, clear=True):
            with self.assertRaisesRegex(ValueError, 'test_sparkle_secret_unavailable'):
                trial.write_appcast(self.site, self.record, self.archive, NOTES, self.root / 'cache')
        self.config['feed_origin'] = 'https://example.github.io/meldow'
        with self.assertRaisesRegex(ValueError, 'test_appcast_identity'):
            self.write()
        trial.mac_release.command.assert_not_called()
