#!/usr/bin/env python3
"""Build the Meldow Test installer from its signed Sparkle update archive."""
import argparse
import json
from pathlib import Path
import subprocess
import tempfile

import dmg
from local_app import I, archive_name, verify_local, verify_policy
from provenance import digest
from signing import verify_published_app
from versioning import release_version


def package(directory):
    receipt = directory / 'local-build.json'
    record = json.loads(receipt.read_bytes())
    fingerprint = I['macos']['signing_certificate_sha1']
    commit = record['source_commit']
    if (I['bundle_id'] != 'app.meldow.test' or record['product'] != I['name']
            or record['distribution'] != 'local-test' or not isinstance(commit, str)
            or record['version'] != release_version(I['version'], commit, record['build'])
            or record['signing'] != 'self-signed' or record['signing_certificate_sha1'] != fingerprint
            or record['notarized'] is not False or record['update_policy'] != 'sparkle'):
        raise ValueError('expected a project-signed Meldow Test package with updates enabled')
    archive = directory / archive_name(record['version'])
    if (archive.is_symlink() or not archive.is_file()
            or record['archive'] != dict(name=archive.name, size=archive.stat().st_size, sha256=digest(archive))):
        raise ValueError('Meldow Test ZIP differs from its record')

    # Do not rebuild or re-sign the application. This step runs after the
    # temporary signing keychain and certificate file have been removed.
    image = archive.with_suffix('.dmg')
    if image.exists() or image.is_symlink() or 'disk_image' in record:
        raise FileExistsError('the Mac installer already exists')
    channel = verify_policy()
    if not channel:
        raise ValueError('Meldow Test requires the signed update feed')
    with tempfile.TemporaryDirectory(dir=directory, prefix='disk-image-', suffix='.noindex') as tmp:
        scratch = Path(tmp)
        unpacked = scratch / 'unpacked'
        subprocess.run(['/usr/bin/ditto', '-x', '-k', archive, unpacked], check=True)
        app = unpacked / I['macos']['app']
        verify_published_app(app, I['bundle_id'], fingerprint)
        verify_local(app, fingerprint, channel)
        metadata = json.loads((app / 'Contents/Resources' / I['metadata_file']).read_bytes())
        if metadata != {k: v for k, v in record.items() if k != 'archive'}:
            raise ValueError('Mac ZIP contains a different build')
        staged = scratch / image.name
        dmg.create(app, staged, scratch)
        record['disk_image'] = dict(name=image.name, size=staged.stat().st_size, sha256=digest(staged))
        updated = scratch / receipt.name
        updated.write_text(json.dumps(record, indent=2) + '\n', encoding='utf-8')
        staged.rename(image)
        updated.replace(receipt)
    print(image.name, record['disk_image']['sha256'])


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--packages', type=Path, required=True)
    package(parser.parse_args().packages)
