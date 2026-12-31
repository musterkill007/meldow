"""Offline fixtures only. Never package the developer's checkout or run a publisher."""
from functools import partial
from hashlib import sha1, sha256
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path[:0] = [str(ROOT / 'build-support'), str(ROOT / 'build-support/update')]
import mac_release
import public_release
import source_archive as S

COMMIT = 'a' * 40
VERSION = '0.4.0'


def blob(data):
    return sha1(b'blob %d\0' % len(data) + data, usedforsecurity=False).hexdigest()


class SourceArchive(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name)
        self.root = self.home / 'checkout'
        self.output = self.home / 'release'
        for relative in S.REQUIRED | {'src/app.rs', 'licenses/texts/fixture.txt'}:
            path = self.root / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b'fixture')
        (self.root / 'packaging/identity.json').write_text(json.dumps(dict(name='Meldow', version=VERSION)))
        self.deps = self.root / 'third-party-licenses.json'
        self.deps.write_text(json.dumps(dict(product='Meldow', components=[dict(
            source=dict(url='https://example.invalid/sources', integrity='sha256:' + '0'*64),
            licenseFiles=[dict(path='licenses/texts/fixture.txt', sha256=sha256(b'fixture').hexdigest())])])))
        for private in ('work/reviews/private.txt', '.claude/local', 'target/local.pdb', 'docs/private.md'):
            path = self.root / private
            path.parent.mkdir(exist_ok=True, parents=True)
            path.write_bytes(b'not in the release')
        if os.name != 'nt':
            (self.root / 'build-support/build.py').chmod(0o755)
        self.files = S.source_inventory(self.root)
        self.tree = S.source_tree_sha256(self.root, self.files)
        self.blobs = {item['path']: (item['mode'], blob((self.root / item['path']).read_bytes()))
                      for item in self.files}

    def export(self, output=None, **params):
        output = output or self.output
        with patch.object(S, 'committed_files', return_value=self.blobs):
            result = S.export(output, COMMIT, root=self.root, **params)
        return output / result['name'], result

    def test_round_trip_is_repeatable_and_recovers_build_provenance_without_git(self):
        archive, record = self.export(tree=self.tree, version=VERSION)
        other, _ = self.export(self.home / 'copy')
        self.assertEqual(archive.read_bytes(), other.read_bytes())
        self.assertEqual(record['size'], archive.stat().st_size)
        self.assertEqual(record['sha256'], S.digest(archive))
        self.assertEqual({p.name for p in self.output.iterdir()}, {archive.name, 'SHA256SUMS'})
        self.assertEqual((self.output / 'SHA256SUMS').read_text(), f"{record['sha256']}  {archive.name}\n")
        manifest = S.verify(archive, COMMIT, tree=self.tree, sha256=record['sha256'])
        self.assertEqual(manifest['files'], self.files)
        with tarfile.open(archive) as t:
            t.extractall(self.home / 'unpacked', filter='data')
        prefix = self.home / 'unpacked' / S.stem(VERSION, COMMIT)
        source = prefix / 'source'
        self.assertEqual(json.loads((prefix / 'source-inventory.json').read_bytes()), manifest)
        self.assertEqual(S.source_tree_sha256(source, manifest['files']), self.tree)
        for dirname in ('work', '.git', '.claude', 'target', 'docs'):
            self.assertFalse((source / dirname).exists())
        output = subprocess.check_output([sys.executable, '-B', str(ROOT / 'build-support/source_archive.py'),
                                          'verify', '--commit', COMMIT, '--archive', str(archive)], text=True)
        self.assertEqual(output.strip(), self.tree)

    def test_release_binds_real_source_without_changing_either_updater_input(self):
        downloads = self.home / 'downloads'
        mac_zip = f'Meldow-{VERSION}-macos-arm64.zip'
        mac_dmg = f'Meldow-{VERSION}-macos-arm64.dmg'
        windows_msi = f'Meldow-{VERSION}-windows-x64.msi'
        for platform, names in [('macos', [mac_zip, mac_dmg]), ('windows', [windows_msi])]:
            path = downloads / platform
            path.mkdir(parents=True)
            artifacts = []
            for name in names:
                installer = path / name
                installer.write_bytes(name.encode())
                artifacts.append(dict(name=name, size=installer.stat().st_size, sha256=S.digest(installer)))
            record = dict(product='Meldow', build=32, version=VERSION, source_tree_sha256=self.tree,
                          source_commit=None, built_commit=COMMIT, artifacts=artifacts,
                          reporting=dict(configured=False, report_sent=False, version=VERSION, build=32))
            if platform == 'macos':
                record.update(distribution='public', signing='self-signed', notarized=False, update_policy='sparkle',
                              signing_certificate_sha1=mac_release.CERTIFICATE, sparkle=dict(public_key_configured=True))
            (path / f'release-{platform}.json').write_text(json.dumps(record))
        with patch.object(S, 'export', partial(S.export, root=self.root)), \
                patch.object(S, 'committed_files', return_value=self.blobs), \
                patch.object(public_release, 'IDENTITY', {**public_release.IDENTITY, 'version': VERSION}), \
                patch.object(public_release, 'source_tree_sha256', return_value=self.tree):
            files = public_release.assemble(downloads, self.output, 32, COMMIT)
            self.assertEqual(public_release.release_files(self.output, COMMIT), files)

        tag = 'v' + VERSION
        release = json.loads((self.output / 'release.json').read_bytes())
        annotations = dict(channel='stable', severity='normal', notes={'en':'Test', 'zh-Hans':'测试'})
        archive = mac_release.validate_release(release, annotations, tag, COMMIT, self.tree)
        self.assertEqual(archive['name'], mac_zip)
        self.assertEqual(archive['sha256'], S.digest(self.output / mac_zip))
        spec = importlib.util.spec_from_file_location('win_published', ROOT / 'build-support/update/windows-published.py')
        win = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(win)
        config = dict(repository='example/meldow', windows=True)
        base = f'https://github.com/example/meldow/releases/download/{tag}/'
        assets = [dict(name=f.name, browser_download_url=base+f.name, size=f.stat().st_size) for f in files]
        def download(url, *_):
            self.assertIn(url, (base + 'release.json', base + windows_msi))
            return (self.output / url.removeprefix(base)).read_bytes()
        with patch.dict(os.environ, OINK_RELEASE_TAG=tag, GITHUB_OUTPUT=str(self.home / 'env')), \
                patch.object(win.published_release, 'published', return_value={'assets': assets}), \
                patch.object(win.feed, 'download', side_effect=download), \
                patch.object(win, 'source_tree_sha256', return_value=self.tree), \
                patch('subprocess.run'), patch('subprocess.check_output', return_value=COMMIT):
            win.prepare(config, self.home / 'updater')
        self.assertEqual({p.name for p in (self.home / 'updater').iterdir()}, {'release.json', windows_msi})
        self.assertEqual(S.digest(self.home / 'updater' / windows_msi), S.digest(self.output / windows_msi))

    def test_requires_a_clean_explicit_checkout_and_regular_tracked_files(self):
        with self.assertRaisesRegex(ValueError, 'Git checkout'):
            S.committed_files(self.root, COMMIT)
        (self.root / '.git').mkdir()
        raw = b'100644 blob ' + blob(b'fixture').encode() + b'\tsrc/app.rs\0'
        with patch('subprocess.check_output', side_effect=[COMMIT, b'', b'', raw]):
            self.assertEqual(S.committed_files(self.root, COMMIT), {'src/app.rs': self.blobs['src/app.rs']})
        for responses in (['b' * 40], [COMMIT, b'src/app.rs\0', b''], [COMMIT, b'', b'src/new.rs\0'],
                          [COMMIT, b'', b'', raw.replace(b'100644', b'120000')],
                          [COMMIT, b'', b'', raw.replace(b'src/app.rs', b'.env.local')]):
            with patch('subprocess.check_output', side_effect=responses), self.assertRaises(ValueError):
                S.committed_files(self.root, COMMIT)

    def test_existing_destination_and_in_tree_output_remain_untouched(self):
        self.output.mkdir()
        sentinel = self.output / 'preserve'
        sentinel.write_bytes(b'user data')
        with self.assertRaises(FileExistsError):
            self.export()
        self.assertEqual(sentinel.read_bytes(), b'user data')
        with self.assertRaisesRegex(ValueError, 'outside'):
            self.export(self.root / 'work/new')
        self.assertFalse((self.root / 'work/new').exists())

    def test_refuses_tampering_private_content_or_missing_sources(self):
        with self.assertRaisesRegex(ValueError, 'tree differs'):
            self.export(tree='f' * 64)
        (self.root / 'src/app.rs').write_bytes(b'not committed')
        with self.assertRaisesRegex(ValueError, 'committed'):
            self.export()
        self.assertFalse(self.output.exists())
        key = b'-----BEGIN PRIVATE KEY-----\n' + b'fixture'
        (self.root / 'src/app.rs').write_bytes(key)
        self.blobs['src/app.rs'] = ('100644', blob(key))
        with self.assertRaisesRegex(ValueError, 'private key'):
            self.export()
        self.assertFalse(self.output.exists())
        (self.root / 'Cargo.lock').unlink()
        del self.blobs['Cargo.lock']
        with self.assertRaisesRegex(ValueError, 'required'):
            self.export()
        self.assertFalse(self.output.exists())

    def test_rejects_missing_pin_or_license_before_writing_anything(self):
        manifest = json.loads(self.deps.read_bytes())
        del manifest['components'][0]['source']['integrity']
        self.deps.write_text(json.dumps(manifest))
        with self.assertRaisesRegex(ValueError, 'integrity'):
            self.export()
        manifest['components'][0]['source']['integrity'] = 'sha256:' + '1'*64
        self.deps.write_text(json.dumps(manifest))
        (self.root / 'licenses/texts/fixture.txt').write_bytes(b'changed')
        with self.assertRaisesRegex(ValueError, 'dependency license'):
            self.export()
        self.assertFalse(self.output.exists())

    def test_verify_requires_matching_version_checkout_digest_and_archive_members(self):
        archive, _ = self.export()
        for args in (dict(commit='b' * 40), dict(commit=COMMIT, version='0.5.0'),
                     dict(commit=COMMIT, sha256='1'*64), dict(commit=COMMIT, tree='2'*64)):
            with self.assertRaises(ValueError):
                S.verify(archive, **args)
        original = archive.read_bytes()
        for kind in ('extra', 'corrupt', 'symlink'):
            with tarfile.open(fileobj=io.BytesIO(original)) as old, tarfile.open(archive, 'w:gz') as new:
                for member in old:
                    data = old.extractfile(member).read()
                    if member.name.endswith('/src/app.rs'):
                        if kind == 'corrupt':
                            data = b'altered'
                        if kind == 'symlink':
                            member.type = tarfile.SYMTYPE
                            member.linkname = '../../outside'
                            member.size = 0
                    new.addfile(member, io.BytesIO(data))
                if kind == 'extra':
                    S.write_member(new, '../private', b'unexpected')
            with self.assertRaises(ValueError):
                S.verify(archive, COMMIT)
        self.assertFalse((self.home / 'outside').exists())

    def test_forbidden_paths(self):
        for name in ('../x', 'x/../z', 'x\\y', 'C:/x', '/x', '.git/config', '.env', 'work/logs',
                     'src/id.p12', 'src/secret.p8', 'src/key.pem', '.ssh/key'):
            with self.subTest(name=name), self.assertRaises(ValueError):
                S.check_path(name)
