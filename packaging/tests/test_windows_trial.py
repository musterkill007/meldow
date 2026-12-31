"""Exercise the Test publisher with the public RFC 8032 test vector and inert MSI bytes."""
import base64
import os
from pathlib import Path
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'build-support/update'))
import feed
import windows_trial as trial
from test_feed import EPOCH, PEM

NOTES = dict(channel='stable', severity='normal', notes={'en': 'Test update', 'zh-Hans': '测试版更新'})


class WindowsTrial(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.site = self.root / 'site'
        self.epoch = dict(EPOCH, enabled=True, authenticode_spki_sha256=[])
        self.config = dict(schema=1, product='app.meldow.test', repository='example/meldow',
                           feed_origin='https://raw.githubusercontent.com/example/meldow/meldow-test-feed',
                           windows=[self.epoch])
        self.enterContext(patch.object(feed, 'configuration', return_value=self.config))
        self.enterContext(patch.dict(os.environ, {trial.SECRET: PEM, feed.KEY_ENV[trial.EPOCH]: ''}))

    def package(self, build, version=None):
        version = version or f'0.4.{build}-test'
        msi = self.root / f'Meldow-Test-{version}-windows-x64.msi'
        data = f'package {build}'.encode()
        msi.write_bytes(data)
        identity = feed.read(feed.ROOT / 'packaging/identity.json')
        record = dict(platform='windows', product='Meldow Test', architecture='x64', signing='unsigned',
                      upgrade_code=identity['windows']['upgrade_code'], updater_included=True, collector_included=True,
                      protocol_baseline=1, minimumWindowsBuild=identity['minimumWindowsBuild'],
                      version=version, build=build, source_commit='a' * 40, source_tree_sha256='b' * 64,
                      artifact=dict(name=msi.name, size=len(data), sha256=feed.digest(data)))
        return record, msi

    def read(self, path):
        return feed.manifest(path.read_bytes(), self.epoch, 'stable')

    def test_upgrade_keeps_the_signed_first_install_for_rollback(self):
        path = trial.write_manifest(self.site, *self.package(22), NOTES, key=os.environ[trial.SECRET])
        self.assertEqual(path, self.site / 'windows/v1/meldow-win-1/stable/manifest.json')
        first = self.read(path)
        trial.write_manifest(self.site, *self.package(23), NOTES, key=os.environ[trial.SECRET])
        second = self.read(path)
        self.assertGreater(second['sequence'], first['sequence'])
        self.assertEqual(trial.verify(path.read_bytes(), *self.package(23)), second['releases'][-1])
        with self.assertRaisesRegex(ValueError, 'test_windows_package'):
            trial.verify(path.read_bytes(), *self.package(22))
        self.assertEqual(second['releases'][:-1], first['releases'])
        self.assertEqual([r['build'] for r in second['releases']], [22, 23])
        for entry in second['releases']:
            self.assertEqual(entry['minimumUpdaterSchema'], 2)
            self.assertEqual(entry['notes'], NOTES['notes'])
            package = entry['package']
            name = f"Meldow-Test-{entry['version']}-windows-x64.msi"
            self.assertEqual(package['url'], f"https://github.com/example/meldow/releases/download/v{entry['version']}/{name}")
            data = (self.root / name).read_bytes()
            feed.verify(data, package['ed25519'], self.epoch['public_key'])
            with self.assertRaises(ValueError):
                feed.verify(data + b'changed', package['ed25519'], self.epoch['public_key'])

    def test_expired_signed_history_can_be_renewed_without_resigning_the_msi(self):
        path = trial.write_manifest(self.site, *self.package(22), NOTES, key=os.environ[trial.SECRET])
        first = self.read(path)
        now = int(time.time())
        expired = dict(first, generatedAt=feed.iso(now - 40 * 86400), expiresAt=feed.iso(now - 10 * 86400))
        payload = feed.encode(expired)
        signature = feed.sign_with_key(payload, self.epoch['public_key'], PEM)
        feed.write(path, dict(envelopeSchema=1, payload=base64.b64encode(payload).decode(),
                              signatures=[dict(keyId=trial.EPOCH, ed25519=signature)]))
        with self.assertRaisesRegex(ValueError, 'manifest_expired'):
            self.read(path)
        with patch.object(feed, 'sign_with_key', wraps=feed.sign_with_key) as sign:
            trial.renew_manifest(self.site, key=PEM)
            sign.assert_called_once()
        renewed = self.read(path)
        self.assertEqual(renewed['releases'], first['releases'])
        self.assertEqual(renewed['sequence'], first['sequence'] + 1)
        self.assertEqual(feed.timestamp(renewed['expiresAt']) - feed.timestamp(renewed['generatedAt']), 30 * 86400)

    def test_changed_history_and_replayed_build_or_version_are_rejected_before_signing(self):
        path = trial.write_manifest(self.site, *self.package(22), NOTES, key=os.environ[trial.SECRET])
        original = path.read_bytes()
        with patch.object(feed, 'sign_with_key') as sign:
            for build, version in [(21, '0.4.23-test'), (22, '0.4.24-test'), (23, '0.4.9-test'), (23, '0.4.22-test')]:
                with self.subTest(build=build, version=version), self.assertRaisesRegex(ValueError, 'not_monotonic'):
                    trial.write_manifest(self.site, *self.package(build, version), NOTES, key=os.environ[trial.SECRET])
            self.assertEqual(path.read_bytes(), original)
            changed = feed.loads(original)
            changed['payload'] = base64.b64encode(b'{}').decode()
            feed.write(path, changed)
            with self.assertRaises(ValueError):
                trial.renew_manifest(self.site, key=PEM)
            with self.assertRaises(ValueError):
                trial.write_manifest(self.site, *self.package(23), NOTES, key=os.environ[trial.SECRET])
            sign.assert_not_called()

    def test_catalog_retains_the_newest_entries_within_client_limit(self):
        self.assertEqual(trial.MAX_RELEASES, 32)
        with patch.object(trial, 'MAX_RELEASES', 2):
            for build in (8, 9, 10):
                path = trial.write_manifest(self.site, *self.package(build), NOTES, key=os.environ[trial.SECRET])
            self.assertEqual([r['build'] for r in self.read(path)['releases']], [9, 10])

    def test_no_unsigned_bootstrap_on_renewal_or_forwarding_to_another_origin(self):
        with patch.object(feed, 'sign_with_key') as sign:
            with self.assertRaisesRegex(ValueError, 'test_history_missing'):
                trial.renew_manifest(self.site, key=PEM)
            with patch.dict(self.config, feed_origin='https://example.github.io/meldow'), \
                    self.assertRaisesRegex(ValueError, 'test_product'):
                trial.write_manifest(self.site, *self.package(22), NOTES, key=os.environ[trial.SECRET])
            with patch.dict(self.epoch, enabled=False), self.assertRaisesRegex(ValueError, 'test_product'):
                trial.write_manifest(self.site, *self.package(22), NOTES, key=os.environ[trial.SECRET])
            sign.assert_not_called()

    def test_no_fallback_to_the_other_key_or_to_unverified_assets(self):
        with patch.dict(os.environ, {trial.SECRET: '', feed.KEY_ENV[trial.EPOCH]: PEM}):
            with self.assertRaisesRegex(ValueError, 'secret_unavailable'):
                trial.write_manifest(self.site, *self.package(22), NOTES, key=os.environ[trial.SECRET])
        with patch.object(feed, 'sign_with_key') as sign:
            for change in (dict(product='Meldow'), dict(upgrade_code='wrong'), dict(updater_included=False),
                           dict(collector_included=False), dict(architecture='arm64'), dict(update_test_feed='fixture'),
                           dict(version='0.4.22'), dict(version='0.4.022-test'), dict(version='0.4.22-beta.1')):
                record, msi = self.package(22)
                with self.subTest(change=change), self.assertRaises(ValueError):
                    trial.write_manifest(self.site, {**record, **change}, msi, NOTES, key=os.environ[trial.SECRET])
            record, msi = self.package(22)
            msi.write_bytes(b'x' * record['artifact']['size'])
            with self.assertRaisesRegex(ValueError, 'asset_digest'):
                trial.write_manifest(self.site, record, msi, NOTES, key=os.environ[trial.SECRET])
            sign.assert_not_called()
        self.assertFalse(self.site.exists())
