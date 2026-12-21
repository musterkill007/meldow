#!/usr/bin/env python3
"""Make the Mac ZIP of Meldow from an offline release build.

Run after build-support/build.py. No install, launch, registration, publication,
notarization or Developer ID signing is performed by this command.

--source-commit makes an in-house test package labelled <version>-inhouse.<build>.
--public-version makes the package of a public release, labelled <version>.

The package is ad-hoc signed unless --signing-certificate names a self-signed
identity. macOS ties privacy grants to the signature. An ad-hoc signature is
new in every build, so each build asks for Accessibility again. Builds signed
with the same self-signed certificate keep the grant across an update, so a
public package needs the certificate.

The package follows the Mac feed while packaging/update-trust.json enables it.
"""
import argparse
import base64
import contextlib
import json
import os
from pathlib import Path
import plistlib
import re
import secrets
import shlex
import shutil
import subprocess
import sys
import tempfile

# This file and the release assembler live beside one another. Prefer that
# assembler to the unrelated build-support/build.py binary compiler.
sys.path.insert(0, str(Path(__file__).resolve().parent))
from build import I, ROOT, assemble_base, embed_sparkle, plist, run
from content import (mac_feed_url, verify_audio_capture_host, verify_product_name, verify_tcc_policy,
                     verify_update_transport)
from identity import artifact_stem
from localizations import verify_localizations
from macos_imports import verify_imports
from provenance import digest, source_tree_sha256, verify, verify_no_builder_paths
from report_manifest import image_identity
from signing import private_run
from sparkle import prepare, SHA256, VERSION
from versioning import local_source_commit, release_version

TARGET = 'aarch64-apple-darwin'
ROLES = ('backend', 'ui', 'agent', 'crash_collector')
DISABLED = ('automatic_updates', 'local_update_installation', 'reporting', 'sponsor_manifest',
            'file_provider', 'virtual_microphone_installation', 'launch_at_login')
PASSWORD = 'MELDOW_LOCAL_SIGNING_PASSWORD'


def verify_source(commit, tree, inventory, root=ROOT):
    if not re.fullmatch(r'[0-9a-f]{64}', tree):
        raise ValueError('Expected a lowercase source-tree SHA256')
    local_source_commit(commit, root)
    archive = not (root / '.git').exists()
    if archive and inventory is None:
        raise ValueError('Archived builds require the adjacent source-inventory.json')
    files = None
    if inventory is not None:
        if archive and (inventory.is_symlink() or inventory.resolve() != root.parent / 'source-inventory.json'):
            raise ValueError('Use the original source-inventory.json beside source/')
        manifest = json.loads(inventory.read_bytes())
        if manifest.get('schema') != 1 or manifest.get('source_tree_sha256') != tree:
            raise ValueError('Source inventory schema or tree mismatch')
        if archive and (manifest.get('built_commit'), manifest.get('product'), manifest.get('version')) != (
                commit, I['name'], I['version']):
            raise ValueError('Source archive commit, product or version mismatch')
        files = manifest['files']
        if not isinstance(files, list) or not files or any(f['mode'] not in ('100644', '100755') for f in files):
            raise ValueError('Expected an inventory of regular source files')
    if source_tree_sha256(root, files) != tree:
        raise ValueError('Source tree differs from the binary build')


def verify_binaries(directory, commit, tree, version, build):
    expected = Path(os.environ.get('CARGO_TARGET_DIR', ROOT / 'target')) / TARGET / 'release'
    if directory.is_symlink() or directory.resolve() != expected.resolve():
        raise ValueError('Use the arm64 Cargo release directory produced by build-support/build.py')
    receipt = directory / 'release-build.json'
    if not receipt.is_file() or receipt.is_symlink():
        raise ValueError('Missing release build receipt')
    record = json.loads(receipt.read_bytes())
    names = {I['binaries'][role] for role in ROLES}
    if (record.get('schema') != 1 or record.get('provenance') != 'source-tree'
            or not isinstance(record.get('files'), dict) or set(record['files']) != names
            or record.get('sparkle') is not True or record.get('collector_included') is not True
            or record.get('update_test_feed') is not None
            or any(record.get(key) is not False for key in (
                'team_configured', 'report_configured', 'sponsor_configured', 'updater_included',
                'worker_static_crt', 'update_test_fail_health'))):
        raise ValueError('Expected only the four offline, unconfigured Meldow release binaries')
    for name in names:
        image = directory / name
        if image.is_symlink() or not image.is_file() or not os.access(image, os.X_OK):
            raise ValueError(f'Expected a regular executable for {name}')
    if verify(directory, tree, version, TARGET, build, commit) != record:
        raise RuntimeError('Build receipt changed during verification')
    return record['files']


def verify_policy():
    """Return the feed URL and Sparkle public key of an enabled Mac channel, or None."""
    policy = json.loads((ROOT / 'packaging/update-trust.json').read_bytes())
    mac = policy['mac']
    if (I['name'], I['bundle_id'], I['macos']['ui_id'], I['macos']['agent_id'],
            I['macos']['app'], I['metadata_file']) != (
            'Meldow', 'app.meldow.workspace', 'app.meldow.workspace.ui', 'app.meldow.workspace.agent',
            'Meldow.app', 'meldow-build.json'):
        raise ValueError('Unexpected Meldow product identity')
    if tuple(I['binaries'][role] for role in ROLES) != (
            'meldow-backend', 'meldow', 'meldow-agent', 'meldow-crash-collector'):
        raise ValueError('Unexpected Meldow executable names')
    if (I['macos']['team_id'] or policy['product'] != I['bundle_id'] or type(mac['enabled']) is not bool
            or (mac['sparkle_version'], mac['sparkle_archive_sha256']) != (VERSION, SHA256)):
        raise ValueError('Self-signed packages require no Apple team and the pinned Sparkle version')
    # The binaries compile the same file in. A package whose Info.plist named
    # another feed or key than they expect would never update.
    feed = mac_feed_url(policy)
    if not feed:
        return None
    key = mac['public_key']
    try:
        complete = isinstance(key, str) and len(base64.b64decode(key, validate=True)) == 32
    except ValueError:
        complete = False
    if not complete:
        raise ValueError('Enabled Mac updates require the Sparkle Ed25519 public key')
    return feed, key


def offline_sparkle(cache, scratch):
    # Only take the pinned archive. Never use a previously unpacked directory
    # that may have acquired additional files. The private copy precludes a fetch.
    archive = cache / f'Sparkle-{VERSION}.tar.xz'
    if archive.is_symlink() or not archive.is_file():
        raise ValueError('The pinned Sparkle archive must already be available offline')
    private = scratch / 'sparkle'
    private.mkdir()
    shutil.copyfile(archive, private / archive.name)
    return prepare(private)


def staged_images(app):
    mac = app / 'Contents/MacOS'
    helper = app / 'Contents/Helpers' / I['macos']['app']
    return {role: (helper / 'Contents/MacOS' if role == 'ui' else mac) / I['binaries'][role] for role in ROLES}


def strip_verified_copies(app, files):
    for path in staged_images(app).values():
        if path.is_symlink() or path.stat().st_nlink != 1 or digest(path) != files[path.name]:
            raise RuntimeError('Staged image differs from the release build')
        with path.open('rb') as stream:
            header = stream.read(16)
        # MH_MAGIC_64, CPU_TYPE_ARM64, MH_EXECUTE. Reject libraries, universal
        # images, scripts and unrelated non-executable payloads before signing.
        if header[:8] != bytes.fromhex('cffaedfe0c000001') or header[12:] != bytes.fromhex('02000000'):
            raise ValueError('Expected an arm64 Mach-O executable: ' + path.name)
        linked = image_identity(path)
        run('xcrun', 'strip', '-S', path)
        if image_identity(path) != linked:
            raise RuntimeError('Removing debug records changed the linked image identity')
        verify_no_builder_paths(path)


def local_metadata(commit, tree, version, build, fingerprint=None, channel=None):
    """A public package records no commit; the release adds the commit it was built from."""
    signing = dict(signing='self-signed', signing_certificate_sha1=fingerprint) if fingerprint else dict(signing='ad-hoc')
    available = {'automatic_updates'} if channel else set()
    if commit is None:
        available.add('launch_at_login')
    disabled = tuple(feature for feature in DISABLED if feature not in available)
    return dict(schema=1, product=I['name'], version=version, build=build, source_commit=commit,
                source_tree_sha256=tree, architecture='arm64', minimum_os=I['macos_minimum'],
                distribution='local-test' if commit else 'public', **signing, notarized=False,
                update_policy='sparkle' if channel else 'disabled', disabled_features=disabled,
                sparkle=dict(version=VERSION, archive_sha256=SHA256, public_key_configured=bool(channel)))


def update_settings(channel=None):
    """Sparkle keys of one bundle. An enabled host follows only its signed HTTPS feed."""
    if not channel:
        return dict(SUEnableAutomaticChecks=False, SUAutomaticallyUpdate=False)
    feed, key = channel
    return dict(SUVerifyUpdateBeforeExtraction=True, SURequireSignedFeed=True, SUSignedFeedFailureExpirationInterval=0,
                SUEnableJavaScript=False, SUEnableSystemProfiling=False, SUEnableAutomaticChecks=True,
                SUAutomaticallyUpdate=False, SUPublicEDKey=key, SUFeedURL=feed)


def test_marker(public=False):
    """A test package may run beside an installed Meldow and leaves its login item alone."""
    return {} if public else dict(MeldowLocalBuild=True)


def stage_app(app, binaries, version, build, channel=None, public=False):
    helper, info, helper_info = assemble_base(app, binaries, version, build)
    # Sparkle runs in the host. The nested interface bundle never names a feed.
    for bundle, metadata, settings in [(app, info, update_settings(channel)), (helper, helper_info, update_settings())]:
        plist(bundle / 'Contents/Info.plist', dict(metadata, **test_marker(public), **settings))


def signing_targets(app):
    mac = app / 'Contents/MacOS'
    return [(app / 'Contents/Helpers' / I['macos']['app'], I['macos']['ui_id']),
            (mac / I['binaries']['agent'], I['macos']['agent_id']),
            (mac / I['binaries']['crash_collector'], I['bundle_id'] + '.crash-collector'),
            (app, I['bundle_id'])]


@contextlib.contextmanager
def self_signed_identity(certificate, password, scratch):
    """Lend codesign the identity through a keychain that exists only for this run.

    codesign finds identities through the user's keychain search list, so the
    list gains this keychain while signing and gets its previous entries back.
    """
    keychain = scratch / 'signing.keychain-db'
    original = shlex.split(private_run('security', 'list-keychains', '-d', 'user').stdout)
    secret = secrets.token_urlsafe(32)
    private_run('security', 'create-keychain', '-p', secret, keychain)
    try:
        private_run('security', 'set-keychain-settings', keychain)
        private_run('security', 'unlock-keychain', '-p', secret, keychain)
        private_run('security', 'import', certificate, '-k', keychain, '-P', password, '-T', '/usr/bin/codesign')
        private_run('security', 'set-key-partition-list', '-S', 'apple-tool:,apple:,codesign:', '-s', '-k', secret, keychain)
        listed = private_run('security', 'find-identity', '-p', 'codesigning', keychain).stdout
        fingerprints = set(re.findall(r'\b[0-9A-F]{40}\b', listed))
        if len(fingerprints) != 1:
            raise ValueError('Expected one code-signing identity in the certificate file')
        private_run('security', 'list-keychains', '-d', 'user', '-s', keychain, *original)
        try:
            yield fingerprints.pop()
        finally:
            private_run('security', 'list-keychains', '-d', 'user', '-s', *original)
    finally:
        private_run('security', 'delete-keychain', keychain)


def sign_local(app, scratch, fingerprint=None):
    # Keep the pinned Sparkle distribution's existing signatures intact. Only
    # the named product copies in our private staging area receive new seals.
    entitlements = scratch / 'host.plist'
    plist(entitlements, {'com.apple.security.device.audio-input': True})
    for path, identifier in signing_targets(app):
        if path.resolve() != path or scratch not in path.parents:
            raise RuntimeError('Refusing to sign outside private local staging')
        options = ['--entitlements', entitlements] if path == app else []
        run('/usr/bin/codesign', '--force', '--sign', fingerprint or '-', '--timestamp=none',
            '--identifier', identifier, *options, path)


def verify_local(app, fingerprint=None, channel=None, public=False):
    mac = I['macos']
    for path, identifier in signing_targets(app):
        run('/usr/bin/codesign', '--verify', '--strict', '--deep', '-R', f'=identifier "{identifier}"', path)
        signed = run('/usr/bin/codesign', '-d', '--verbose=2', '-r-', path, capture_output=True, text=True)
        adhoc = 'Signature=adhoc' in signed.stderr.splitlines()
        if fingerprint is None:
            if not adhoc:
                raise RuntimeError('Local build must be ad-hoc signed')
            continue
        # This requirement is what macOS stores with a privacy grant. It names
        # the certificate and no build, so the next build still satisfies it.
        stable = f'designated => identifier "{identifier}" and certificate leaf = H"{fingerprint.lower()}"'
        if adhoc or 'TeamIdentifier=not set' not in signed.stderr.splitlines() or stable not in signed.stdout.splitlines():
            raise RuntimeError('Local build must carry the self-signed identity and no Apple team')
    for bundle in [app, app / 'Contents/Helpers' / mac['app']]:
        info = plistlib.loads((bundle / 'Contents/Info.plist').read_bytes())
        verify_product_name(bundle, info, I['name'])
        verify_localizations(bundle, info, permissions=bundle == app)
        settings = update_settings(channel if bundle == app else None)
        verify_update_transport(info, settings.get('SUFeedURL'))
        if (any(info.get(key) != value for key, value in settings.items())
                or info.get('MeldowLocalBuild') is not test_marker(public).get('MeldowLocalBuild')
                or mac['app_group_key'] in info
                or info.get('CFBundleIdentifier') != (I['bundle_id'] if bundle == app else mac['ui_id'])):
            raise RuntimeError('Unexpected local bundle policy')
    info = plistlib.loads((app / 'Contents/Info.plist').read_bytes())
    signed = run('/usr/bin/codesign', '-d', '--entitlements', ':-', app, capture_output=True)
    entitlements = plistlib.loads(signed.stdout)
    verify_tcc_policy(info, entitlements)
    verify_audio_capture_host(info, entitlements, I['binaries']['backend'])
    if set(entitlements) != {'com.apple.security.device.audio-input'}:
        raise RuntimeError('Unexpected local entitlement')


def archive_name(version, public=False):
    """A public release offers the name its feed and download page link to."""
    return artifact_stem(version, 'macos', 'arm64') + ('.zip' if public else '-local.zip')


def verified_zip(app, scratch, version, fingerprint=None, channel=None, public=False):
    archive = scratch / archive_name(version, public)
    run('/usr/bin/ditto', '-c', '-k', '--sequesterRsrc', '--keepParent', app, archive)
    unpacked = scratch / 'unpacked'
    run('/usr/bin/ditto', '-x', '-k', archive, unpacked)
    verify_local(unpacked / app.name, fingerprint, channel, public)
    return archive


def assemble(args, output, scratch):
    if not args.signing_certificate:
        return assemble_signed(args, output, scratch, None)
    with self_signed_identity(args.signing_certificate, os.environ[PASSWORD], scratch) as fingerprint:
        assemble_signed(args, output, scratch, fingerprint)


def assemble_signed(args, output, scratch, fingerprint):
    # The binaries of a public package were built without a commit as well.
    commit = None if args.public_version else args.source_commit
    version = release_version(I['version'], commit, args.build)
    channel = verify_policy()
    verify_source(commit, args.source_tree_sha256, args.source_inventory)
    files = verify_binaries(args.binaries, commit, args.source_tree_sha256, version, args.build)
    app = scratch / I['macos']['app']
    stage_app(app, args.binaries, version, args.build, channel, args.public_version)
    framework = embed_sparkle(app, offline_sparkle(args.sparkle_cache, scratch))
    run('/usr/bin/codesign', '--verify', '--deep', '--strict', framework)
    strip_verified_copies(app, files)
    record = local_metadata(commit, args.source_tree_sha256, version, args.build, fingerprint, channel)
    (app / 'Contents/Resources' / I['metadata_file']).write_text(json.dumps(record, indent=2) + '\n')
    verify_imports([app], I['macos_minimum'])
    run('node', ROOT / 'build-support/check-package-licenses.mjs', app, 'macos-arm64', cwd=ROOT)
    verify_source(commit, args.source_tree_sha256, args.source_inventory)
    sign_local(app, scratch, fingerprint)
    verify_local(app, fingerprint, channel, args.public_version)
    archive = verified_zip(app, scratch, version, fingerprint, channel, args.public_version)
    record['archive'] = dict(name=archive.name, size=archive.stat().st_size, sha256=digest(archive))
    if any(item != scratch for item in output.iterdir()):
        raise FileExistsError('Output directory changed during packaging')
    for path in (app, archive):
        path.rename(output / path.name)
    with (output / 'local-build.json').open('x') as stream:
        json.dump(record, stream, indent=2)
        stream.write('\n')
    print(archive.name, record['archive']['sha256'])


def package(args):
    requested = args.output
    output = requested.resolve()
    if requested.is_symlink() or output.exists():
        raise FileExistsError('Local packaging requires a new output directory')
    if any(p.suffix.lower() == '.app' or p.name.lower() == 'applications' for p in [output, *output.parents]):
        raise ValueError('Local packaging cannot write into an app or an Applications folder')
    if output.is_relative_to(ROOT) and not output.is_relative_to(ROOT / 'work'):
        raise ValueError('Keep local packages outside the source tree or in its work directory')
    output.mkdir(mode=0o700, parents=True, exist_ok=False)
    try:
        with tempfile.TemporaryDirectory(dir=output, prefix='local-stage-') as temporary:
            assemble(args, output, Path(temporary))
    except BaseException:
        if not any(output.iterdir()):
            output.rmdir()
        raise


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--binaries', type=Path, required=True)
    p.add_argument('--source-inventory', type=Path)
    versions = p.add_mutually_exclusive_group(required=True)
    versions.add_argument('--source-commit', help='Full commit of an in-house test package')
    versions.add_argument('--public-version', action='store_true',
                          help='Package a public release; needs --signing-certificate')
    p.add_argument('--source-tree-sha256', required=True)
    p.add_argument('--build', type=int, required=True)
    p.add_argument('--sparkle-cache', type=Path, required=True)
    p.add_argument('--output', type=Path, required=True)
    p.add_argument('--signing-certificate', type=Path,
                   help=f'PKCS #12 file with one self-signed code-signing identity; its password is read from {PASSWORD}')
    args = p.parse_args()
    if sys.platform != 'darwin':
        p.error('The local test package requires macOS')
    if args.signing_certificate and (not args.signing_certificate.is_file() or PASSWORD not in os.environ):
        p.error(f'--signing-certificate needs an existing file and {PASSWORD}')
    if args.public_version and not args.signing_certificate:
        p.error('A public package needs --signing-certificate; an ad-hoc signature changes with every build')
    try:
        package(args)
    except (KeyError, ValueError, RuntimeError, OSError, subprocess.CalledProcessError) as error:
        p.error(str(error))


if __name__ == '__main__':
    main()
