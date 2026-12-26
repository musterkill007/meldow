#!/usr/bin/env python3
"""Export committed Meldow sources or verify an archive offline.

export --commit <full HEAD SHA> --output <new directory outside the checkout>
verify --commit <full SHA> --archive <tar.gz> [--sha256 <trusted file digest>]

The extracted source/ directory is the build root. Use its sibling
source-inventory.json for --source-inventory on hosts without Git file modes.
"""
import argparse
import gzip
import hashlib
import io
import json
import os
from pathlib import Path, PurePosixPath
import re
import subprocess
import tarfile

from provenance import ROOT, PRODUCT_DOCUMENTS, digest, hash_source_entry, product_source, source_inventory, source_tree_sha256
from versioning import local_source_commit, validate_source_commit

REQUIRED = PRODUCT_DOCUMENTS | {
    'LICENSE', 'NOTICE', 'third-party-licenses.json', 'licenses/native-inventory.json',
    'Cargo.toml', 'Cargo.lock', 'package.json', 'package-lock.json', 'rust-toolchain.toml', '.node-version',
    'build-support/build.py', 'build-support/package.py', 'build-support/provenance.py',
    'build-support/source_archive.py', 'packaging/identity.json', 'packaging/macos/build.py',
    'packaging/windows/build.py', '.github/update-notes.json', '.github/release-notes.txt',
}
PRIVATE = {'.ssh', '.aws', '.gnupg', '.codex', '.git-credentials', '.netrc', '.env'}
PRIVATE_SUFFIXES = ('.key', '.p8', '.p12', '.pfx', '.pem', '.mobileprovision', '.provisionprofile', '.pdb', '.dmp')
PRIVATE_KEY = re.compile(rb'(?m)^-----BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY-----')
FILE_MODES = {'100644': 0o644, '100755': 0o755}


def stem(version, commit):
    validate_source_commit(commit)
    if not re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+(?:-beta\.[0-9]+)?', version):
        raise ValueError('invalid source version')
    return f'Meldow-{version}-source-{commit[:12]}'


def check_path(relative):
    path = PurePosixPath(relative)
    if (not path.parts or path.is_absolute() or path.as_posix() != relative or '..' in path.parts
            or re.search(r'[:\\\x00-\x1f]', relative) or not product_source(relative)):
        raise ValueError('unsafe or excluded source path')
    if (any(part.lower() in PRIVATE or part.lower().startswith('.env.') for part in path.parts)
            or relative.lower().endswith(PRIVATE_SUFFIXES)):
        raise ValueError('private material in source inventory')


def committed_files(root, commit):
    """Compare raw blob IDs as well as git diff, including assume-unchanged files."""
    if not (root / '.git').exists():
        raise ValueError('source export requires the originating Git checkout')
    local_source_commit(commit, root)
    raw = subprocess.check_output(['git', 'ls-tree', '-rz', '--full-tree', commit], cwd=root,
                                  env={**os.environ, 'GIT_NO_LAZY_FETCH': '1', 'GIT_NO_REPLACE_OBJECTS': '1'})
    files = {}
    for row in raw.split(b'\0'):
        if not row:
            continue
        meta, name = row.split(b'\t', 1)
        relative = name.decode('utf-8')
        if not product_source(relative):
            continue
        check_path(relative)
        mode, kind, oid = meta.decode('ascii').split()
        if kind != 'blob' or mode not in FILE_MODES:
            raise ValueError('source export requires regular tracked files')
        files[relative] = (mode, oid)
    return files


def validate_inputs(entries, identity, dependencies, version):
    files = {item['path']: item['sha256'] for item in entries}
    if not REQUIRED.issubset(files):
        raise ValueError('missing required source, build or notice files')
    if identity['name'] != 'Meldow Test' or identity['version'] != version or dependencies['product'] != 'Meldow':
        raise ValueError('wrong source identity')
    if not dependencies['components']:
        raise ValueError('missing dependency source map')
    for item in dependencies['components']:
        source = item['source']
        if (not source.get('url', '').startswith('https://')
                or not re.fullmatch(r'sha256:[0-9a-f]{64}|git:[0-9a-f]{40}|sha512-[A-Za-z0-9+/]{86}==',
                                    source.get('integrity') or '')):
            raise ValueError('missing dependency source or integrity')
        if not item['licenseFiles'] or any(files.get(f['path']) != f['sha256'] for f in item['licenseFiles']):
            raise ValueError('missing or changed dependency license')


def write_member(archive, name, data, mode=0o644):
    member = tarfile.TarInfo(name)
    member.mode = mode
    member.size = len(data)
    archive.addfile(member, io.BytesIO(data))


def write_archive(path, root, manifest, blobs):
    prefix = stem(manifest['version'], manifest['built_commit'])
    home = os.fsencode(str(Path.home()))
    with path.open('xb') as raw, gzip.GzipFile(filename='', mode='wb', fileobj=raw, mtime=0) as gz, \
            tarfile.open(mode='w|', fileobj=gz) as archive:
        write_member(archive, prefix + '/source-inventory.json', json.dumps(manifest, sort_keys=True).encode())
        for item in manifest['files']:
            relative = item['path']
            data = (root / relative).read_bytes()
            oid = hashlib.sha1(b'blob %d\0' % len(data) + data, usedforsecurity=False).hexdigest()
            if blobs[relative] != (item['mode'], oid) or hashlib.sha256(data).hexdigest() != item['sha256']:
                raise ValueError('source bytes differ from the committed product tree')
            if PRIVATE_KEY.search(data) or (len(home) > 1 and home in data):
                raise ValueError('private key or local home path in source files')
            write_member(archive, prefix + '/source/' + relative, data, FILE_MODES[item['mode']])


def read_member(archive, member, name, mode=0o644):
    if (member is None or not member.isfile() or member.name != name or member.mode != mode
            or member.size > 128 * 1024 * 1024):
        raise ValueError('missing, unsafe or unexpected source archive member')
    return archive.extractfile(member).read()


def verify(path, commit, version=None, tree=None, sha256=None):
    """Check the exact member set, all bytes and build hash without extracting."""
    if path.is_symlink() or not path.is_file() or (sha256 is not None and digest(path) != sha256):
        raise ValueError('source archive checksum mismatch')
    validate_source_commit(commit)
    if not path.name.endswith('.tar.gz'):
        raise ValueError('invalid source archive filename')
    prefix = path.name.removesuffix('.tar.gz')
    result = hashlib.sha256()
    metadata = {}
    with tarfile.open(path, mode='r|gz') as archive:
        members = iter(archive)
        manifest = json.loads(read_member(archive, next(members, None), prefix + '/source-inventory.json'))
        if (manifest['schema'] != 1 or manifest['product'] != 'Meldow Test' or manifest['built_commit'] != commit
                or (version is not None and manifest['version'] != version)
                or prefix != stem(manifest['version'], commit)):
            raise ValueError('source version or commit mismatch')
        previous = ''
        for item in manifest['files']:
            relative = item['path']
            check_path(relative)
            if relative <= previous or item['mode'] not in FILE_MODES:
                raise ValueError('invalid source archive inventory order or mode')
            previous = relative
            data = read_member(archive, next(members, None), prefix + '/source/' + relative, FILE_MODES[item['mode']])
            if len(data) != item['size'] or hashlib.sha256(data).hexdigest() != item['sha256']:
                raise ValueError('source file checksum mismatch')
            hash_source_entry(result, relative, item['mode'], data)
            if relative in ('packaging/identity.json', 'third-party-licenses.json'):
                metadata[relative] = json.loads(data)
        if next(members, None) is not None:
            raise ValueError('unexpected source archive member')
    if result.hexdigest() != manifest['source_tree_sha256'] or (tree is not None and result.hexdigest() != tree):
        raise ValueError('source tree checksum mismatch')
    validate_inputs(manifest['files'], metadata.get('packaging/identity.json'), metadata.get('third-party-licenses.json'),
                    manifest['version'])
    return manifest


def export(output, commit, *, root=ROOT, version=None, tree=None):
    """Create a new output directory containing just the sources and checksums."""
    validate_source_commit(commit)
    if output.resolve().is_relative_to(root.resolve()):
        raise ValueError('source output must be outside the checkout')
    if output.exists() or output.is_symlink():
        raise FileExistsError('source export requires a new directory')
    blobs = committed_files(root, commit)
    files = source_inventory(root)
    if set(blobs) != {item['path'] for item in files}:
        raise ValueError('source inventory differs from committed files')
    current = source_tree_sha256(root, files)
    if tree is not None and current != tree:
        raise ValueError('source tree differs from the package')
    identity = json.loads((root / 'packaging/identity.json').read_bytes())
    version = identity['version'] if version is None else version
    validate_inputs(files, identity, json.loads((root / 'third-party-licenses.json').read_bytes()), version)
    manifest = dict(schema=1, product='Meldow Test', version=version, built_commit=commit,
                    source_tree_sha256=current, files=files)
    archive = output / (stem(version, commit) + '.tar.gz')
    checksums = output / 'SHA256SUMS'
    output.mkdir(parents=True, exist_ok=False)
    try:
        write_archive(archive, root, manifest, blobs)
        verify(archive, commit, version, current)
        checksum = digest(archive)
        with checksums.open('x', encoding='ascii', newline='\n') as f:
            f.write(f'{checksum}  {archive.name}\n')
        return dict(name=archive.name, size=archive.stat().st_size, sha256=checksum)
    except Exception:
        archive.unlink(missing_ok=True)
        checksums.unlink(missing_ok=True)
        output.rmdir()
        raise


def main():
    cli = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = cli.add_subparsers(dest='operation', required=True)
    create = commands.add_parser('export')
    create.add_argument('--output', type=Path, required=True)
    check = commands.add_parser('verify')
    check.add_argument('--archive', type=Path, required=True)
    check.add_argument('--sha256', help='Trusted digest, defaults to the adjacent SHA256SUMS entry')
    for command in (create, check):
        command.add_argument('--commit', required=True)
        command.add_argument('--source-tree-sha256')
    args = cli.parse_args()
    if args.operation == 'export':
        print(json.dumps(export(args.output, args.commit, tree=args.source_tree_sha256)))
    else:
        checksum = args.sha256
        if checksum is None:
            lines = args.archive.with_name('SHA256SUMS').read_text(encoding='ascii').splitlines()
            matches = [line[:64] for line in lines if line[64:] == '  ' + args.archive.name]
            if len(matches) != 1:
                cli.error('expected one source archive checksum')
            checksum = matches[0]
        if not re.fullmatch(r'[0-9a-f]{64}', checksum):
            cli.error('invalid source archive checksum')
        print(verify(args.archive, args.commit, tree=args.source_tree_sha256, sha256=checksum)['source_tree_sha256'])


if __name__ == '__main__':
    main()
