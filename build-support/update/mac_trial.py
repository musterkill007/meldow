"""Build and verify the signed Sparkle feed for the separate Meldow Test app."""
import base64
import os
from pathlib import Path
import plistlib
import re
import sys
import tempfile
import xml.etree.ElementTree as ET

import feed
import feed_site
import mac_release
import published_release

sys.path[:0] = [str(feed.ROOT / 'packaging/macos'), str(feed.ROOT / 'build-support')]
from content import mac_feed_url, verify_update_transport
from identity import IDENTITY, artifact_stem
from macos_imports import verify_imports
from provenance import digest
from signing import verify_published_app
from sparkle import prepare
from versioning import macos_version_fields

SECRET = 'MELDOW_TEST_SPARKLE_ED25519_PRIVATE_KEY'
RELATIVE = 'mac/v1/meldow-mac-1/stable/appcast.xml'


def _configuration():
    config = feed.trust('mac')
    origin = f'https://raw.githubusercontent.com/{feed.repository(config)}/meldow-test-feed'
    feed.require(config['product'] == IDENTITY['bundle_id'] == 'app.meldow.test'
                 and mac_feed_url(config) == f'{origin}/{RELATIVE}', 'test_appcast_identity')
    return config


def _version(value):
    match = re.fullmatch(r'(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)-test', value)
    feed.require(match and len(value) <= 128, 'test_mac_version')
    return tuple(map(int, match.groups()))


def _metadata(config, record, archive):
    version = record['version']
    _version(version)
    feed.require(record['product'] == 'Meldow Test' and record['platform'] == 'macos'
                 and record['architecture'] == 'arm64' and record['distribution'] == 'local-test'
                 and record['notarized'] is False and type(record['build']) is int
                 and 0 < record['build'] < 2**31 and record['signing'] == 'self-signed'
                 and re.fullmatch('[0-9a-f]{40}', record['source_commit'])
                 and re.fullmatch('[0-9a-f]{64}', record['source_tree_sha256'])
                 and record['signing_certificate_sha1'] == mac_release.CERTIFICATE
                 and record['update_policy'] == 'sparkle' and record['sparkle']['public_key_configured'] is True,
                 'test_mac_package')
    asset = record['artifact']
    name = artifact_stem(version, 'macos', 'arm64') + '-local.zip'
    feed.require(archive.name == name == asset['name'] and not archive.is_symlink() and archive.is_file()
                 and 0 < archive.stat().st_size == asset['size'] <= feed.MAX_PACKAGE
                 and digest(archive) == asset['sha256'], 'test_archive_digest')
    return dict(version=version, build=record['build'], length=asset['size'], sha256=asset['sha256'],
                url=f'https://github.com/{feed.repository(config)}/releases/download/v{version}/{name}')


def _verify_bundle(app, config, record):
    feed.require(app.is_dir() and not app.is_symlink(), 'test_mac_bundle')
    verify_published_app(app, 'app.meldow.test', mac_release.CERTIFICATE)
    info = plistlib.loads((app / 'Contents/Info.plist').read_bytes())
    expected = dict(CFBundleIdentifier='app.meldow.test', MeldowLocalBuild=True,
                    SUPublicEDKey=config['mac']['public_key'], SURequireSignedFeed=True,
                    SUVerifyUpdateBeforeExtraction=True,
                    **macos_version_fields(record['version'], record['build']))
    feed.require(all(info.get(k) == value for k, value in expected.items()), 'test_mac_bundle_identity')
    verify_update_transport(info, mac_feed_url(config))
    embedded = feed.read(app / 'Contents/Resources' / IDENTITY['metadata_file'])
    fields = ('product', 'version', 'build', 'source_commit', 'source_tree_sha256', 'signing', 'architecture',
              'signing_certificate_sha1', 'update_policy', 'sparkle', 'distribution', 'notarized')
    feed.require(all(embedded[k] == record[k] for k in fields), 'test_mac_provenance')
    verify_imports([app], IDENTITY['macos_minimum'])


def verify(raw, record, archive):
    """Check live or staged feed bytes and the signed ZIP they name."""
    config = _configuration()
    expected = _metadata(config, record, archive)
    entries = feed_site.appcast(raw, config, 'stable')
    feed.require(entries == [expected], 'test_appcast_package')
    enclosure = ET.fromstring(raw).find('./channel/item/enclosure')
    signature = enclosure.get(f'{{{feed_site.SPARKLE}}}edSignature', '')
    feed.verify(archive.read_bytes(), signature, config['mac']['public_key'])
    return expected


def write_appcast(site, record, archive, notes, cache):
    """Consume the Test seed once. Never pass it to subprocesses via the environment."""
    secret = os.environ.pop(SECRET, '').strip().encode()
    feed.require(len(base64.b64decode(secret, validate=True)) == 32, 'test_sparkle_secret_unavailable')
    config = _configuration()
    metadata = _metadata(config, record, archive)
    annotations = published_release.validate_annotations(notes)
    path = site / RELATIVE
    feed.require(path.resolve() == site.resolve() / RELATIVE and not path.with_suffix('.tmp').is_symlink(),
                 'test_appcast_path')
    if path.exists():
        previous = feed_site.appcast(path.read_bytes(), config, 'stable')
        feed.require(all(metadata['build'] > item['build'] and
                         _version(metadata['version']) > _version(item['version']) for item in previous),
                     'test_mac_not_monotonic')
    with tempfile.TemporaryDirectory(prefix='meldow-test-', suffix='.noindex') as tmp:
        staging = Path(tmp) / 'staging'
        mac_release.command(['/usr/bin/ditto', '-x', '-k', archive, staging])
        _verify_bundle(staging / 'Meldow Test.app', config, record)

        # Sign the complete update archive and only the final, localized XML.
        # The pinned tool embeds its signature in XML and returns the ZIP signature on stdout.
        signer = [prepare(cache) / 'bin/sign_update', '--ed-key-file', '-', '-p']
        signature = mac_release.command([*signer, archive], input=secret).decode().strip()
        candidate = Path(tmp) / 'appcast.xml'
        # Each Test update is a full ZIP. One item covers clients skipping any number of builds.
        mac_release.write_appcast(candidate, None, metadata, signature, annotations['notes'])
        mac_release.command([*signer, candidate], input=secret)
        raw = candidate.read_bytes()
        verify(raw, record, archive)
        feed.write(path, raw)
    return path
