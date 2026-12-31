#!/usr/bin/env python3
"""Create the manual installer from the exact ZIP used for Mac updates."""
import argparse
import json
from pathlib import Path
import subprocess
import tempfile

import dmg
from local_app import I, archive_name
from provenance import digest
from signing import verify_published_app


def package(directory):
    receipt = directory / 'local-build.json'
    record = json.loads(receipt.read_bytes())
    fingerprint = I['macos']['signing_certificate_sha1']
    if (record['product'] != I['name'] or record['version'] != I['version']
            or record['distribution'] != 'public' or record['source_commit'] is not None
            or record['signing'] != 'self-signed' or record['signing_certificate_sha1'] != fingerprint):
        raise ValueError('expected the project-signed public Mac package')
    archive = directory / archive_name(I['version'], public=True)
    if (archive.is_symlink() or not archive.is_file()
            or record['archive'] != dict(name=archive.name, size=archive.stat().st_size, sha256=digest(archive))):
        raise ValueError('public Mac ZIP differs from its record')

    # Do not rebuild or re-sign the application. This step runs after the
    # temporary signing keychain and certificate file have been removed.
    image = archive.with_suffix('.dmg')
    if image.exists() or image.is_symlink() or 'disk_image' in record:
        raise FileExistsError('the Mac installer already exists')
    with tempfile.TemporaryDirectory(dir=directory, prefix='disk-image-', suffix='.noindex') as tmp:
        scratch = Path(tmp)
        unpacked = scratch / 'unpacked'
        subprocess.run(['/usr/bin/ditto', '-x', '-k', archive, unpacked], check=True)
        app = unpacked / I['macos']['app']
        verify_published_app(app, I['bundle_id'], fingerprint)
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
