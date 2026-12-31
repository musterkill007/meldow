"""Sign the Test MSI and its Windows catalog under the Test feed publication lock."""
import base64
import re
import time

import feed
from published_release import validate_annotations

SECRET = 'MELDOW_TEST_WINDOWS_ED25519_PEM'
EPOCH = 'meldow-win-1'
CHANNEL = 'stable'  # Client schema within the separate Test product, origin and trust root.
RELATIVE = feed.relative(EPOCH, CHANNEL)
MAX_RELEASES = 32
LIFETIME = 30 * 86400


def _version(version):
    match = re.fullmatch(r'(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)-test', version)
    feed.require(match and len(version) <= 128, 'test_version')
    parts = tuple(map(int, match.groups()))
    feed.require(max(parts) < 2**64, 'test_version')
    return parts


def _url(repository, version):
    name = f'Meldow-Test-{version}-windows-x64.msi'
    return f'https://github.com/{repository}/releases/download/v{version}/{name}'


def _configuration():
    config = feed.trust()
    repository = feed.repository(config)
    feed.require(config['product'] == 'app.meldow.test' and len(config['windows']) == 1 and
                 feed.origin(config) == f'https://raw.githubusercontent.com/{repository}/meldow-test-feed',
                 'test_product')
    epoch = config['windows'][0]
    feed.require(epoch['epoch'] == EPOCH and CHANNEL in epoch['channels'] and
                 not epoch['authenticode_spki_sha256'], 'test_windows_trust')
    return epoch, repository


def _catalog(site):
    epoch, repository = _configuration()
    path = site / RELATIVE
    feed.require(path.resolve() == site.resolve() / RELATIVE
                 and not path.with_suffix('.tmp').is_symlink(), 'test_manifest_path')
    if not path.exists():
        return path, epoch, repository, 0, []

    # Even an expired catalog must be authenticated before its entries can be renewed.
    previous = feed.manifest(path.read_bytes(), epoch, CHANNEL, allow_expired=True)
    entries = previous['releases']
    feed.require(entries, 'test_history_missing')
    build, version = 0, ()
    for entry in entries:
        package = entry['package']
        current = _version(entry['version'])
        feed.require(type(entry['build']) is int and build < entry['build'] < 2**31 and current > version and
                     entry['tag'] == 'v' + entry['version'] and entry['channel'] == CHANNEL and
                     entry['architecture'] == 'x64' and package['keyId'] == EPOCH and
                     package['url'] == _url(repository, entry['version']), 'test_history')
        build, version = entry['build'], current
    return path, epoch, repository, previous['sequence'], entries


def _sign(raw, epoch):
    return feed.sign(raw, EPOCH, epoch['public_key'], secret_env=SECRET)


def _publish(path, epoch, previous_sequence, entries):
    now = int(time.time())
    sequence = previous_sequence + 1
    feed.require(0 < sequence < 2**64, 'test_sequence')
    raw = feed.encode(dict(schema=1, product=feed.PRODUCT, keyEpoch=EPOCH, channel=CHANNEL, sequence=sequence,
                           generatedAt=feed.iso(now), expiresAt=feed.iso(now + LIFETIME), releases=entries))
    envelope = feed.encode(dict(envelopeSchema=1, payload=base64.b64encode(raw).decode(),
                                signatures=[dict(keyId=EPOCH, ed25519=_sign(raw, epoch))]))
    feed.manifest(envelope, epoch, CHANNEL)
    feed.write(path, envelope)
    return path


def _metadata(record, msi, repository):
    version, build = record['version'], record['build']
    _version(version)
    identity = feed.read(feed.ROOT / 'packaging/identity.json')
    feed.require(type(build) is int and 0 < build < 2**31 and record['platform'] == 'windows' and
                 record['product'] == identity['name'] == 'Meldow Test' and identity['bundle_id'] == feed.PRODUCT and
                 record['upgrade_code'] == identity['windows']['upgrade_code'] and record['architecture'] == 'x64' and
                 record['signing'] == 'unsigned' and record['minimumWindowsBuild'] == identity['minimumWindowsBuild'] and
                 record['protocol_baseline'] == 1 and record['updater_included'] is True and
                 record['collector_included'] is True and
                 not record.get('update_test_feed') and not record.get('update_test_fail_health') and
                 re.fullmatch('[0-9a-f]{40}', record['source_commit']) and
                 re.fullmatch('[0-9a-f]{64}', record['source_tree_sha256']), 'test_windows_provenance')
    asset = record['artifact']
    url = _url(repository, version)
    feed.require(msi.name == asset['name'] == url.rsplit('/', 1)[1] and not msi.is_symlink() and msi.is_file()
                 and 0 < msi.stat().st_size == asset['size'] <= feed.MAX_PACKAGE, 'test_windows_asset')
    raw = msi.read_bytes()
    feed.require(len(raw) == asset['size'] and feed.digest(raw) == asset['sha256'], 'asset_digest')
    package = dict(url=url, length=len(raw), sha256=asset['sha256'], keyId=EPOCH)
    return raw, dict(build=build, version=version, tag='v' + version, sourceTreeSha256=record['source_tree_sha256'],
                     architecture='x64', minimumWindowsBuild=record['minimumWindowsBuild'], protocolBaseline=1,
                     minimumUpdaterSchema=2, package=package)


def verify(raw, record, msi):
    """Check the current signed feed and the MSI it offers."""
    epoch, repository = _configuration()
    entries = feed.manifest(raw, epoch, CHANNEL)['releases']
    feed.require(entries, 'test_history_missing')
    current = entries[-1]
    data, expected = _metadata(record, msi, repository)
    signature = current['package']['ed25519']
    expected['package']['ed25519'] = signature
    feed.require(all(current.get(k) == v for k, v in expected.items()) and
                 all(item['build'] < current['build'] for item in entries[:-1]), 'test_windows_package')
    feed.verify(data, signature, epoch['public_key'])
    return current


def write_manifest(site, record, msi, notes):
    """Append a verified Test release before deploying the feed with its published prerelease."""
    path, epoch, repository, sequence, entries = _catalog(site)
    annotations = validate_annotations(notes)
    raw, entry = _metadata(record, msi, repository)
    if entries:
        last = entries[-1]
        feed.require(entry['build'] > last['build'] and _version(entry['version']) > _version(last['version']),
                     'test_release_not_monotonic')
    signature = _sign(raw, epoch)
    feed.verify(raw, signature, epoch['public_key'])
    entry['package']['ed25519'] = signature
    # A first manual installation has no local rollback package. Retain its signed
    # download alongside newer builds within the Windows client's catalog limit.
    entries.append({**entry, **annotations})
    return _publish(path, epoch, sequence, entries[-MAX_RELEASES:])


def renew_manifest(site):
    """Refresh the 30-day window without signing a new MSI or changing the catalog."""
    path, epoch, _, sequence, entries = _catalog(site)
    feed.require(entries, 'test_history_missing')
    return _publish(path, epoch, sequence, entries)
