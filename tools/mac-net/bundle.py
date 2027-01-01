"""Throwaway: put an application around the program of the trial, as one more build of it, and sign it.

Usage: bundle.py <folder for the certificate> <program> <application> <identifier> <name>
"""
from pathlib import Path
import plistlib
import shutil
import struct
import subprocess
import sys
import tempfile
import uuid

ROOT = Path(__file__).resolve().parents[2]
sys.path[:0] = [str(ROOT / 'packaging/macos'), str(ROOT / 'build-support')]
from local_app import self_signed_identity

PASSWORD = 'throwaway'
LC_UUID = 0x1b


def certificate(folder):
    """One certificate for every build of the trial, as the packages of the product share theirs."""
    identity = folder / 'identity.p12'
    if not identity.exists():
        request, key, public = (folder / name for name in ('request.cnf', 'key.pem', 'certificate.pem'))
        request.write_text(
            '[req]\ndistinguished_name=dn\nx509_extensions=ext\nprompt=no\n[dn]\nCN=Net trial signing\n'
            '[ext]\nbasicConstraints=critical,CA:false\nkeyUsage=critical,digitalSignature\n'
            'extendedKeyUsage=critical,codeSigning\n')
        quiet = dict(check=True, capture_output=True)
        subprocess.run(['/usr/bin/openssl', 'req', '-x509', '-newkey', 'rsa:2048', '-sha256', '-days', '2', '-nodes',
                        '-keyout', key, '-out', public, '-config', request], **quiet)
        subprocess.run(['/usr/bin/openssl', 'pkcs12', '-export', '-inkey', key, '-in', public, '-out', identity,
                        '-passout', 'pass:' + PASSWORD], **quiet)
    return identity


def as_another_build(program):
    """macOS knows a build by the UUID the linker gave it, so each build of the trial gets one of its own."""
    image = bytearray(program.read_bytes())
    magic, _, _, _, commands = struct.unpack_from('<5I', image)
    if magic != 0xfeedfacf:
        raise SystemExit('expected a program for one architecture')
    at = 32
    for _ in range(commands):
        command, size = struct.unpack_from('<2I', image, at)
        if command == LC_UUID:
            build = uuid.uuid4()
            image[at + 8:at + 24] = build.bytes
            program.write_bytes(image)
            return build
        at += size
    raise SystemExit('the program has no UUID')


work, source, app = (Path(argument) for argument in sys.argv[1:4])
identifier, name = sys.argv[4:]
if app.exists():
    shutil.rmtree(app)
(app / 'Contents/MacOS').mkdir(parents=True)
# The question of macOS can name the program by its file, so both have one name.
program = app / 'Contents/MacOS' / name
shutil.copyfile(source, program)
program.chmod(0o755)
build = as_another_build(program)
with open(app / 'Contents/Info.plist', 'wb') as file:
    plistlib.dump({
        'CFBundleIdentifier': identifier,
        'CFBundleName': name,
        'CFBundleDisplayName': name,
        'CFBundleExecutable': name,
        'CFBundlePackageType': 'APPL',
        'CFBundleShortVersionString': '1.0',
        'CFBundleVersion': '1',
        'LSMinimumSystemVersion': '14.2',
        'LSUIElement': True,
        'NSLocalNetworkUsageDescription': 'The trial sends to an address nobody has.',
    }, file)
with (tempfile.TemporaryDirectory(dir=work) as scratch,
      self_signed_identity(certificate(work), PASSWORD, Path(scratch)) as fingerprint):
    subprocess.run(['/usr/bin/codesign', '--force', '--sign', fingerprint, '--timestamp=none',
                    '--identifier', identifier, app], check=True)
subprocess.run(['/usr/bin/codesign', '--verify', '--strict', app], check=True)
print(f'=== {name}, build {build}, is signed', flush=True)
