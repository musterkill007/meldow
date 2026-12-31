#!/usr/bin/env python3
"""Collect one build's in-house test packages and open a draft GitHub release.

stage --platform macos|windows --packages <directory> --output <new directory>
draft --downloads <directory> --output <new directory> --notes <file>

The build number comes from BUILD and the commit from GITHUB_SHA. The packages
carry no Apple Developer ID or Windows publisher signature. Nothing here signs,
installs or publishes them, and the release stays a draft.
"""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
from identity import IDENTITY, artifact_stem
from provenance import digest, source_tree_sha256
import source_archive
import sparkle
from versioning import release_version

PLATFORM_FIELDS = {
    'macos': ('signing_certificate_sha1', 'distribution', 'notarized', 'update_policy', 'sparkle', 'disk_image'),
    'windows': ('updater_included', 'collector_included', 'minimumWindowsBuild', 'upgrade_code',
                'protocol_baseline', 'update_test_feed', 'update_test_fail_health'),
}


def packaged(platform, packages):
    """Keep the app identity and update eligibility with the staged installers."""
    if platform == 'macos':
        directory = packages
        record = json.loads((directory / 'local-build.json').read_bytes())
        artifact = record['archive']
        # Ad-hoc signatures differ in every build, so macOS would drop the
        # privacy grants at each update.
        if record['signing'] != 'self-signed' or record['notarized'] is not False:
            raise ValueError('expected a self-signed local Mac package')
    else:
        records = list(packages.glob('*/windows-x64/release.json'))
        if len(records) != 1:
            raise ValueError('expected one Windows package record')
        directory = records[0].parent
        record = json.loads(records[0].read_bytes())
        if (record['signing'] != 'unsigned' or record['update_test_feed'] or record['update_test_fail_health']
                or len(record['artifacts']) != 1):
            raise ValueError('expected one unsigned Windows installer without a test feed')
        artifact = record['artifacts'][0]
    common = ('product', 'version', 'build', 'source_commit', 'source_tree_sha256', 'signing',
              'architecture', 'minimum_os')
    item = {key: record[key] for key in common + PLATFORM_FIELDS[platform]}
    item.update(platform=platform, artifact=artifact)
    return directory, item


def installers(item):
    if item['platform'] == 'macos':
        return item['artifact'], item['disk_image']
    return (item['artifact'],)


def verified_files(item, directory, build, commit):
    """Check both the packager output and the files collected from Actions."""
    expected = dict(product=IDENTITY['name'], version=release_version(IDENTITY['version'], commit, build),
                    build=build, source_commit=commit, source_tree_sha256=source_tree_sha256())
    if (IDENTITY['bundle_id'] != 'app.meldow.test' or not commit
            or any(item.get(key) != value for key, value in expected.items())):
        raise ValueError('package differs from this checkout, commit or build')
    if item['platform'] == 'macos':
        if (item['architecture'] != 'arm64' or item['minimum_os'] != IDENTITY['macos_minimum']
                or item['distribution'] != 'local-test' or item['notarized'] is not False
                or item['signing'] != 'self-signed'
                or item['signing_certificate_sha1'] != IDENTITY['macos']['signing_certificate_sha1']
                or item['update_policy'] != 'sparkle'
                or item['sparkle'] != dict(version=sparkle.VERSION, archive_sha256=sparkle.SHA256,
                                           public_key_configured=True)):
            raise ValueError('expected the project-signed Test app with Sparkle enabled')
        stem = artifact_stem(item['version'], 'macos', 'arm64') + '-local'
        names = (stem + '.zip', stem + '.dmg')
    elif item['platform'] == 'windows':
        if (item['architecture'] != 'x64' or item['minimum_os'] != IDENTITY['windows_minimum']
                or item['minimumWindowsBuild'] != IDENTITY['minimumWindowsBuild']
                or item['upgrade_code'] != IDENTITY['windows']['upgrade_code'] or item['protocol_baseline'] != 1
                or item['signing'] != 'unsigned' or item['update_test_feed'] is not None
                or item['update_test_fail_health'] is not False or item['updater_included'] is not True
                or item['collector_included'] is not True):
            raise ValueError('expected the Test MSI with the update worker')
        names = (artifact_stem(item['version'], 'windows', 'x64') + '.msi',)
    else:
        raise ValueError('unknown package platform')
    paths = []
    for artifact, name in zip(installers(item), names, strict=True):
        path = directory / name
        if (artifact['name'] != name or path.is_symlink() or not path.is_file()
                or not artifact['size'] or path.stat().st_size != artifact['size']
                or digest(path) != artifact['sha256']):
            raise ValueError('package file differs from its record')
        paths.append(path)
    return paths


def stage(platform, packages, output, build, commit):
    directory, item = packaged(platform, packages)
    paths = verified_files(item, directory, build, commit)
    output.mkdir(parents=True, exist_ok=False)
    for path in paths:
        shutil.copy2(path, output / path.name)
    (output / f'package-{platform}.json').write_text(json.dumps(item, indent=2) + '\n')


def release_notes(version, commit, items, archive, instructions):
    certificate = items['macos']['signing_certificate_sha1']
    files = [asset for item in items.values() for asset in installers(item)] + [archive]
    lines = [f"# {IDENTITY['name']} {version}", '',
             f'Test build of commit `{commit}`. Mac signing certificate (SHA-1): `{certificate}`.', '',
             f'提交 `{commit}` 的测试版。Mac 签名证书（SHA-1）：`{certificate}`。', '',
             '| File | SHA-256 |', '| --- | --- |',
             *(f"| `{file['name']}` | `{file['sha256']}` |" for file in files), '']
    return '\n'.join(lines) + instructions


def assemble(downloads, output, build, commit, notes):
    items = {}
    paths = []
    for platform in PLATFORM_FIELDS:
        records = list(downloads.rglob(f'package-{platform}.json'))
        if len(records) != 1:
            raise ValueError('both platform packages are required')
        item = json.loads(records[0].read_bytes())
        if item.get('platform') != platform:
            raise ValueError('package record names another platform')
        paths.extend(verified_files(item, records[0].parent, build, commit))
        items[platform] = item
    instructions = notes.read_text(encoding='utf-8')
    version = items['macos']['version']
    # The export creates the output directory and starts SHA256SUMS with the
    # corresponding source archive.
    archive = source_archive.export(output, commit, version=IDENTITY['version'],
                                    tree=items['macos']['source_tree_sha256'])
    for path in paths:
        shutil.copy2(path, output / path.name)
    with (output / 'SHA256SUMS').open('a', encoding='ascii', newline='\n') as checksums:
        for item in items.values():
            for artifact in installers(item):
                checksums.write(f"{artifact['sha256']}  {artifact['name']}\n")
    (output / 'notes.md').write_text(release_notes(version, commit, items, archive, instructions), encoding='utf-8')
    return version, [output / path.name for path in paths] + [output / archive['name'], output / 'SHA256SUMS']


def draft(output, version, commit, files, repository):
    if not re.fullmatch(r'[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+', repository):
        raise ValueError('GITHUB_REPOSITORY must be owner/name')
    tag = 'v' + version
    # gh also finds a draft by its tag name. A second release for one build
    # would offer two different packages under the same version.
    if subprocess.run(['gh', 'release', 'view', tag, '--repo', repository], capture_output=True).returncode == 0:
        raise ValueError(f'a release for {tag} already exists; run the workflow with a higher build')
    subprocess.run(['gh', 'release', 'create', tag, '--repo', repository, '--draft', '--prerelease',
                    '--target', commit, '--title', f"{IDENTITY['name']} {version}",
                    '--notes-file', str(output / 'notes.md'), *map(str, files)], check=True)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('operation', choices=['stage', 'draft'])
    p.add_argument('--build', default=os.environ.get('BUILD'))
    p.add_argument('--commit', default=os.environ.get('GITHUB_SHA'))
    p.add_argument('--platform', choices=list(PLATFORM_FIELDS))
    p.add_argument('--packages', type=Path)
    p.add_argument('--downloads', type=Path)
    p.add_argument('--output', type=Path, required=True)
    p.add_argument('--notes', type=Path, default=Path('.github/inhouse-release-notes.txt'))
    a = p.parse_args()
    if not a.build or not re.fullmatch(r'[1-9][0-9]{0,8}', a.build) or not a.commit:
        p.error('BUILD must be a whole number from 1 to 999999999 and GITHUB_SHA the built commit')
    try:
        if a.operation == 'stage':
            if not a.platform or not a.packages:
                p.error('stage needs --platform and --packages')
            stage(a.platform, a.packages, a.output, int(a.build), a.commit)
        else:
            if not a.downloads:
                p.error('draft needs --downloads')
            version, files = assemble(a.downloads, a.output, int(a.build), a.commit, a.notes)
            draft(a.output, version, a.commit, files, os.environ.get('GITHUB_REPOSITORY', ''))
    except (KeyError, ValueError, OSError) as error:
        p.error(str(error))


if __name__ == '__main__':
    main()
