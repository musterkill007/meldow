import importlib.util
import os
from pathlib import Path
import shutil
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location('dmg', ROOT / 'packaging/macos/dmg.py')
D = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(D)


class VolumeIcon(unittest.TestCase):
    def test_read_only_audit_always_detaches_without_launching(self):
        for step in ('verify_volume_icon', 'verify_installer'):
            with self.subTest(step=step), patch.object(D.subprocess, 'run') as run, \
                    patch.object(D, 'verify_volume_icon'), patch.object(D, 'verify_installer'):
                getattr(D, step).side_effect = RuntimeError('bad image')
                with self.assertRaisesRegex(RuntimeError, 'bad image'):
                    D.verify_image(Path('test.dmg'), Path('Meldow Test.app'))
                attach, detach = run.call_args_list
                self.assertEqual(attach.args[0][:-1],
                                 ['hdiutil', 'attach', 'test.dmg', '-readonly', '-nobrowse', '-mountpoint'])
                self.assertEqual(detach.args[0], ['hdiutil', 'detach', attach.args[0][-1]])
                self.assertTrue(attach.kwargs['check'] and detach.kwargs['check'])

    def test_exact_app_icon_and_custom_volume_flag_are_both_required(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            icon = root / 'icon.icns'
            icon.write_bytes(b'icns-app-artwork')
            (root / '.VolumeIcon.icns').write_bytes(icon.read_bytes())
            flags = bytearray(32)
            flags[8:10] = (0x0400).to_bytes(2, 'big')
            with patch.object(D.subprocess, 'check_output', return_value=bytes(flags).hex()):
                D.verify_volume_icon(root, icon)
                (root / '.VolumeIcon.icns').write_bytes(b'other-artwork')
                with self.assertRaisesRegex(RuntimeError, 'differs'):
                    D.verify_volume_icon(root, icon)
            (root / '.VolumeIcon.icns').write_bytes(icon.read_bytes())
            for attributes in [bytes(32), bytes(10)]:
                with patch.object(D.subprocess, 'check_output', return_value=attributes.hex()):
                    with self.assertRaisesRegex(RuntimeError, 'Finder flag'):
                        D.verify_volume_icon(root, icon)


@unittest.skipUnless(os.name == 'posix', 'macOS app bundles use POSIX links and execute bits')
class Installer(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        self.app = root / 'Meldow Test.app'
        content = self.app / 'Contents'
        binary = content / 'MacOS/meldow'
        binary.parent.mkdir(parents=True)
        binary.write_bytes(b'example')
        binary.chmod(0o755)
        (content / 'café').write_bytes(b'resource')
        versions = content / 'Frameworks/Sparkle.framework/Versions'
        (versions / 'A').mkdir(parents=True)
        (versions / 'Current').symlink_to('A')
        self.volume = root / 'volume'
        self.volume.mkdir()
        self.copy = self.volume / self.app.name
        shutil.copytree(self.app, self.copy, symlinks=True)
        self.link = self.volume / 'Applications'
        self.link.symlink_to('/Applications')
        (self.volume / '.DS_Store').write_bytes(b'layout')
        (self.volume / '.background.png').write_bytes(D.BACKGROUND.read_bytes())
        (self.volume / '.fseventsd').mkdir()

    def test_decomposed_names_and_system_metadata_are_valid(self):
        resource = self.copy / 'Contents/café'
        resource.rename(resource.with_name('cafe\u0301'))
        D.verify_installer(self.volume, self.app)

    def test_changed_contents_or_execute_bits_rejected(self):
        binary = self.copy / 'Contents/MacOS/meldow'
        binary.write_bytes(b'changed')
        with self.assertRaisesRegex(RuntimeError, 'app differs'):
            D.verify_installer(self.volume, self.app)
        binary.write_bytes(b'example')
        binary.chmod(0o644)
        with self.assertRaisesRegex(RuntimeError, 'app differs'):
            D.verify_installer(self.volume, self.app)

    def test_framework_link_target_must_be_preserved(self):
        current = self.copy / 'Contents/Frameworks/Sparkle.framework/Versions/Current'
        current.unlink()
        current.symlink_to('../elsewhere')
        with self.assertRaisesRegex(RuntimeError, 'app differs'):
            D.verify_installer(self.volume, self.app)

    def test_installer_rejects_an_extra_app_and_an_app_alias(self):
        extra = self.volume / 'Extra.app'
        extra.mkdir()
        with self.assertRaisesRegex(RuntimeError, 'exactly one'):
            D.verify_installer(self.volume, self.app)
        extra.rmdir()
        shutil.rmtree(self.copy)
        self.copy.symlink_to(self.app)
        with self.assertRaisesRegex(RuntimeError, 'real app directory'):
            D.verify_installer(self.volume, self.app)

    def test_applications_must_be_the_exact_shortcut(self):
        self.link.unlink()
        self.link.mkdir()
        with self.assertRaisesRegex(RuntimeError, 'link must point'):
            D.verify_installer(self.volume, self.app)
        self.link.rmdir()
        self.link.symlink_to('/Other')
        with self.assertRaisesRegex(RuntimeError, 'link must point'):
            D.verify_installer(self.volume, self.app)

    def test_layout_and_background_required(self):
        for name in ('.DS_Store', '.background.png'):
            file = self.volume / name
            original = file.read_bytes()
            file.write_bytes(b'')
            with self.assertRaisesRegex(RuntimeError, 'layout'):
                D.verify_installer(self.volume, self.app)
            file.write_bytes(original)
