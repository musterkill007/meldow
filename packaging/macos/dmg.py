"""Build a drag-to-install disk image and check it without launching Finder."""
import hashlib
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import unicodedata


BACKGROUND = Path(__file__).with_name('dmg-background.png')


def verify_volume_icon(volume, icon):
    """Finder-free check of the custom-volume-icon bit and exact app artwork."""
    copied = volume / '.VolumeIcon.icns'
    if copied.is_symlink() or copied.read_bytes() != icon.read_bytes():
        raise RuntimeError('DMG volume icon differs from the app icon')
    finder_info = bytes.fromhex(subprocess.check_output(
        ['xattr', '-px', 'com.apple.FinderInfo', str(volume)], text=True))
    if len(finder_info) != 32 or not int.from_bytes(finder_info[8:10], 'big') & 0x0400:
        raise RuntimeError('DMG volume is missing the custom icon Finder flag')


def bundle_inventory(app):
    """Compare contents across APFS and HFS+ without following framework links."""
    if app.is_symlink() or not app.is_dir():
        raise RuntimeError('Expected a real app directory')
    entries = {}
    pending = [app]
    while pending:
        for item in pending.pop().iterdir():
            # HFS+ can store the decomposed spelling of the same filename.
            name = unicodedata.normalize('NFC', item.relative_to(app).as_posix())
            if name in entries:
                raise RuntimeError('Ambiguous Unicode path in app')
            mode = item.lstat().st_mode
            if stat.S_ISLNK(mode):
                entries[name] = ('link', os.readlink(item))
            elif stat.S_ISDIR(mode):
                entries[name] = ('directory',)
                pending.append(item)
            elif stat.S_ISREG(mode):
                with item.open('rb') as stream:
                    entries[name] = ('file', mode & 0o111, hashlib.file_digest(stream, 'sha256').digest())
            else:
                raise RuntimeError('Unsupported file type in app')
    return entries


def verify_installer(volume, app):
    # Finder and the filesystem also create hidden metadata at the volume root.
    names = {item.name for item in volume.iterdir()
             if not item.name.startswith('.') or item.suffix.lower() == '.app'}
    if names != {app.name, 'Applications'}:
        raise RuntimeError('DMG must contain exactly one app and the Applications link')
    link = volume / 'Applications'
    if not link.is_symlink() or os.readlink(link) != '/Applications':
        raise RuntimeError('DMG Applications link must point to /Applications')
    layout = volume / '.DS_Store'
    background = volume / '.background.png'
    if (layout.is_symlink() or not layout.is_file() or not layout.stat().st_size
            or background.is_symlink() or not background.is_file() or background.read_bytes() != BACKGROUND.read_bytes()):
        raise RuntimeError('DMG Finder layout or background is missing or invalid')
    if bundle_inventory(volume / app.name) != bundle_inventory(app):
        raise RuntimeError('DMG app differs from the packaged app')


def verify_image(image, app):
    with tempfile.TemporaryDirectory(prefix='meldow-dmg-', suffix='.noindex') as temporary:
        mount = Path(temporary).resolve() / 'volume'
        subprocess.run(['hdiutil', 'attach', str(image), '-readonly', '-nobrowse',
                        '-mountpoint', str(mount)], check=True, capture_output=True)
        try:
            verify_volume_icon(mount, app / 'Contents/Resources/icon.icns')
            verify_installer(mount, app)
        finally:
            subprocess.run(['hdiutil', 'detach', str(mount)], check=True, capture_output=True)


def create(app, output, cache):
    icon = app / 'Contents/Resources/icon.icns'
    tools = Path(cache) / 'dmgbuild-1.6.7'
    subprocess.run([sys.executable, '-m', 'pip', 'install', '--disable-pip-version-check',
                    '--require-hashes', '--only-binary=:all:', '--target', str(tools),
                    '-r', str(Path(__file__).with_name('requirements.txt'))], check=True)
    sys.path.insert(0, str(tools))
    import dmgbuild
    dmgbuild.build_dmg(str(output), app.stem, settings={
        'format': 'UDZO', 'files': [str(app)], 'symlinks': {'Applications': '/Applications'},
        'icon': str(icon),
        'background': str(BACKGROUND),
        'window_rect': ((100, 100), (640, 392)),
        'icon_locations': {app.name: (190, 144), 'Applications': (450, 144)},
        'icon_size': 104, 'text_size': 12, 'show_toolbar': False,
        'show_status_bar': False, 'show_pathbar': False, 'show_sidebar': False})
    verify_image(output, app)
