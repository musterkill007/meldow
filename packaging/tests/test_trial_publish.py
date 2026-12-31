"""Publication boundaries for the separate Test channel."""
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'build-support/update'))
import trial_publish as publish


class TrialPublication(unittest.TestCase):
    def test_only_matching_test_prerelease_assets_can_go_live(self):
        commit = 'c' * 40
        tag = 'v0.4.23-test'
        asset = dict(name='Test.zip', size=123, digest='sha256:' + 'a' * 64, state='uploaded')
        expected = {asset['name']: (asset['size'], asset['digest'])}
        record = dict(tag_name=tag, target_commitish=commit, prerelease=True, assets=[asset])
        publish.check_release(record, tag, commit, expected)
        for change in (dict(tag_name='v0.4.23'), dict(target_commitish='d' * 40), dict(prerelease=False),
                       dict(assets=[]), dict(assets=[asset, asset]), dict(assets=[dict(asset, size=456)]),
                       dict(assets=[dict(asset, state='open')]), dict(assets=[dict(asset, digest=None)])):
            with self.subTest(change=change), self.assertRaises(ValueError):
                publish.check_release({**record, **change}, tag, commit, expected)

    def test_cannot_reset_or_overwrite_existing_history(self):
        with tempfile.TemporaryDirectory() as d, patch.object(publish, 'head', return_value=None):
            site = Path(d) / 'site'
            with self.assertRaisesRegex(ValueError, 'test_history_missing'):
                publish.previous(site, True)
            publish.previous(site, False)
            for path in publish.FILES:
                publish.feed.write(site / path, b'candidate')
            self.enterContext(patch.object(publish, 'remote_file', return_value=b'different'))
            with patch.object(publish, 'history', return_value=[{}]), patch.object(publish, 'head', return_value='f'*40), \
                    patch.object(publish, 'publish_packages') as packages, patch.object(publish, 'api') as api:
                with self.assertRaisesRegex(ValueError, 'test_feed_changed'):
                    publish.deploy(site.parent, site, False)
                packages.assert_not_called()
                api.assert_not_called()

    def test_test_updates_cannot_use_the_stable_site_or_keys(self):
        config = publish.feed.configuration()
        self.assertEqual(config['product'], 'app.meldow.test')
        self.assertEqual(publish.feed.origin(config), f"https://raw.githubusercontent.com/{config['repository']}/meldow-test-feed")
        self.assertTrue(config['mac']['enabled'] and config['windows'][0]['enabled'])
        self.assertNotEqual(config['mac']['public_key'], config['windows'][0]['public_key'])
        workflow = (ROOT / '.github/workflows/inhouse-packages.yml').read_text()
        self.assertIn('environment: meldow-test-updates', workflow)
        self.assertIn('default: draft', workflow)
        before, sign = workflow.split('\n  sign-test:\n', 1)
        sign, after = sign.split('\n  publish-test:\n', 1)
        self.assertIn("github.ref == 'refs/heads/meldow-test-updates'", sign)
        self.assertIn('contents: read', sign)
        self.assertNotIn('contents: write', sign)
        self.assertIn('contents: write', after)
        self.assertNotIn('environment: meldow-test-updates', before + after)
        for secret in (publish.mac_trial.SECRET, publish.windows_trial.SECRET):
            self.assertIn('secrets.' + secret, sign)
            self.assertEqual(workflow.count('secrets.' + secret), 1)
        for secret in (publish.feed.KEY_ENV['meldow-win-1'], 'MELDOW_SPARKLE_ED25519_PRIVATE_KEY',
                       'MELDOW_UPDATE_FEED_WRITER_TOKEN'):
            self.assertNotIn(secret, workflow)

    def test_publish_is_unavailable_to_main_tags_and_draft_runs(self):
        base = dict(GITHUB_EVENT_NAME='workflow_dispatch', GITHUB_REF='refs/heads/meldow-test-updates',
                    GITHUB_REPOSITORY=publish.feed.configuration()['repository'], DELIVERY='publish', RUNNER_TEMP='.')
        for change in (dict(GITHUB_REF='refs/heads/main'), dict(GITHUB_REF='refs/heads/meldow-test-other'),
                       dict(GITHUB_REF='refs/tags/meldow-test-updates'),
                       dict(GITHUB_EVENT_NAME='push'), dict(DELIVERY='draft')):
            with self.subTest(change=change), patch.dict(os.environ, {**base, **change}), \
                    patch.object(sys, 'argv', ['trial_publish', 'fetch']), patch.object(publish, 'previous') as fetch:
                with self.assertRaisesRegex(ValueError, 'test_dispatch_required'):
                    publish.main()
                fetch.assert_not_called()
