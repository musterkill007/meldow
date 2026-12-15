"""Meldow package identity and isolated installer fixtures. Never touch HAL."""
import importlib.util
import os
from pathlib import Path
import plistlib
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'build-support'))
sys.path.insert(0, str(ROOT / 'packaging/macos'))
SPEC = importlib.util.spec_from_file_location('mic_content', ROOT / 'packaging/macos/content.py')
CONTENT = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CONTENT)
TEAM = 'ABCDE12345'
DRIVER = 'MeldowWorkspaceMicrophone.driver'
IDENTIFIER = 'app.meldow.workspace.microphone.driver'
OTHERS = ['AcrossMicrophone.driver', 'OinkMicrophone.driver', 'MeldowMicrophone.driver', 'OtherVendor.driver']


@patch.dict(os.environ, {'MELDOW_APPLE_TEAM_ID': TEAM})
class MicrophoneIdentity(unittest.TestCase):
    def test_package_requires_meldow_identity_and_provenance(self):
        with tempfile.TemporaryDirectory() as directory:
            app = Path(directory) / 'Meldow.app'
            payload = app / 'Contents/Resources/AudioPlugin'
            plugin = payload / DRIVER
            (plugin / 'Contents').mkdir(parents=True)
            installer = payload / 'install.sh'
            installer.write_bytes(CONTENT.microphone_installer(TEAM))
            info = plistlib.loads((ROOT / 'apps/audio-plugin/Info.plist.in').read_bytes())
            info.update(OinkGitSHA='a'*64, OinkPluginVersion='b'*64)
            with patch.object(CONTENT, 'verify_signature') as verify:
                (plugin / 'Contents/Info.plist').write_bytes(plistlib.dumps(info))
                CONTENT.verify_microphone(app, 'a'*64, TEAM)
                verify.assert_called_once_with(plugin, TEAM)
                installer.write_text('foreign installer')
                with self.assertRaisesRegex(RuntimeError, 'installer'):
                    CONTENT.verify_microphone(app, 'a'*64, TEAM)
                installer.write_bytes(CONTENT.microphone_installer(TEAM))
                for key in ['CFBundleIdentifier', 'CFBundleExecutable', 'CFBundleName', 'CFPlugInFactories',
                            'CFPlugInTypes', 'OinkGitSHA', 'OinkPluginVersion']:
                    changed = dict(info, **{key: 'wrong'})
                    (plugin / 'Contents/Info.plist').write_bytes(plistlib.dumps(changed))
                    with self.subTest(key=key), self.assertRaisesRegex(RuntimeError, 'identity/provenance'):
                        CONTENT.verify_microphone(app, 'a'*64, TEAM)

    def test_installer_pins_only_the_configured_meldow_team(self):
        script = CONTENT.microphone_installer(TEAM)
        self.assertIn(f"team='{TEAM}'".encode(), script)
        self.assertNotIn(b'@MELDOW_APPLE_TEAM_ID@', script)
        with self.assertRaises(ValueError):
            CONTENT.microphone_installer('OTHER12345')
        for invalid in ['', '893V37X2CW', 'ABCD"12345']:
            with patch.dict(os.environ, {'MELDOW_APPLE_TEAM_ID': invalid}), self.assertRaises(ValueError):
                CONTENT.microphone_installer(invalid)

    def fixture(self, root, mode, present, fail_verification=False, symlink=False, wrong_identifier=False):
        hal = root / 'HAL'; hal.mkdir()
        backups = root / 'backups'
        source = root / 'source.driver'
        (source / 'Contents').mkdir(parents=True)
        (source / 'Contents/Info.plist').write_bytes(plistlib.dumps(dict(CFBundleIdentifier=IDENTIFIER)))
        (source / 'new-payload').write_text('new')
        current = hal / DRIVER
        for name in present:
            path = hal / name; (path / 'Contents').mkdir(parents=True); (path / 'old-payload').write_text(name)
            identifier = IDENTIFIER if name == DRIVER else 'com.vendor.other'
            (path / 'Contents/Info.plist').write_bytes(plistlib.dumps(dict(CFBundleIdentifier='com.vendor.other' if wrong_identifier else identifier)))
        if symlink:
            current.symlink_to(source, target_is_directory=True)
        commands = root / 'bin'; commands.mkdir()
        # Only the fixture's command shims can perform installer side effects.
        for name, body in {
            'codesign': 'exit 9' if fail_verification else
                f"""[[ "$1 $2 $3" == "--verify --strict -R" && "$4" == '=identifier "{IDENTIFIER}" and anchor apple generic and certificate leaf[subject.OU] = "{TEAM}"' ]]""",
            'chown': ':',
            'ditto': '/bin/cp -R "$1" "$2"',
            'killall': 'echo "$*" >> "'+str(root / 'restarts')+'"',
        }.items():
            file = commands / name; file.write_text('#!/bin/bash\n'+body+'\n'); file.chmod(0o755)
        text = CONTENT.microphone_installer(TEAM).decode()
        guard = "[[ $EUID == 0 ]] || { echo 'Use the signed Meldow app to manage this driver.' >&2; exit 2; }"
        self.assertIn(guard, text)
        text = text.replace(guard, ': # No privilege is used in this fixture.')
        text = text.replace('export PATH=/usr/bin:/bin:/usr/sbin:/sbin', 'export PATH="'+str(commands)+':/usr/bin:/bin"')
        text = text.replace('/Library/Audio/Plug-Ins/HAL', str(hal)).replace('/Library/Application Support/Meldow Workspace/AudioPluginBackups', str(backups))
        text = text.replace('/private/var/run/meldow-workspace-microphone-progress', str(root / 'progress'))
        self.assertNotIn('/Library/', text)
        self.assertNotIn('/private/var/run/', text)
        self.assertIn(f'export PATH="{commands}:/usr/bin:/bin"', text)
        runner = root / 'install-fixture.sh'; runner.write_text(text)
        result = subprocess.run(['/bin/bash', str(runner), mode, str(source)], env={'OINK_MIC_INSTALL_VERIFIED':'1'}, capture_output=True, text=True)
        return result, current, backups

    @unittest.skipUnless(sys.platform == 'darwin', 'macOS installer fixture uses PlistBuddy')
    def test_install_and_uninstall_only_change_the_signed_meldow_driver(self):
        for mode in ['install', 'uninstall']:
            for present in [[], OTHERS, [DRIVER], [*OTHERS, DRIVER]]:
                with self.subTest(mode=mode, present=present), tempfile.TemporaryDirectory() as directory:
                    root = Path(directory)
                    result, current, backups = self.fixture(root, mode, present)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(current.exists(), mode == 'install')
                    for name in present:
                        if name != DRIVER:
                            self.assertEqual((root / 'HAL' / name / 'old-payload').read_text(), name)
                    if mode == 'install':
                        self.assertTrue((current / 'new-payload').is_file())
                    self.assertEqual(len(list(backups.glob('*.driver'))), int(DRIVER in present))
                    restarts = root / 'restarts'
                    if mode == 'install' or DRIVER in present:
                        self.assertEqual(restarts.read_text().splitlines(), ['coreaudiod'])
                    else:
                        self.assertFalse(restarts.exists())

    @unittest.skipUnless(sys.platform == 'darwin', 'macOS installer fixture uses PlistBuddy')
    def test_refuse_foreign_signature_identifier_or_symlink_before_mutation(self):
        for mode in ['install', 'uninstall']:
            for failure in ['fail_verification', 'wrong_identifier', 'symlink']:
                with self.subTest(mode=mode, failure=failure), tempfile.TemporaryDirectory() as directory:
                    root = Path(directory)
                    present = OTHERS if failure == 'symlink' else [*OTHERS, DRIVER]
                    result, current, backups = self.fixture(root, mode, present, **{failure: True})
                    self.assertNotEqual(result.returncode, 0)
                    for name in present:
                        self.assertEqual((root / 'HAL' / name / 'old-payload').read_text(), name)
                    if failure == 'symlink':
                        self.assertTrue(current.is_symlink())
                        self.assertTrue((current / 'new-payload').exists())
                    self.assertFalse(backups.exists())
                    self.assertFalse((root / 'restarts').exists())
