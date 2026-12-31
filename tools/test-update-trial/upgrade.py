"""Exercise an installed Test release on a disposable hosted desktop.

Only the starting installer is downloaded here. The installed updater must find,
verify, install and relaunch the target version using its own compiled feed.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time


WINDOWS = sys.platform == 'win32'
PRODUCT = 'Meldow Test'
VERSION = re.compile(r'[0-9]+\.[0-9]+\.[0-9]+-test')
REPOSITORY = 'musterkill007/meldow'
IDENTITY = Path(__file__).resolve().parents[2] / 'packaging/identity.json'


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def run(*args, timeout=60):
    result = subprocess.run(args, capture_output=True, timeout=timeout)
    require(result.returncode == 0, f'{Path(args[0]).name} exited with {result.returncode}')
    return result.stdout


def first_installer(folder, version):
    suffix = 'windows-x64.msi' if WINDOWS else 'macos-arm64-local.dmg'
    filename = f'Meldow-Test-{version}-{suffix}'
    base = f'https://github.com/{REPOSITORY}/releases/download/v{version}/'
    for name in ('SHA256SUMS', filename):
        run('curl.exe' if WINDOWS else 'curl', '--fail', '--silent', '--location', '--proto', '=https',
            '--retry', '3', '--max-time', '90', '--output', folder / name, base + name, timeout=180)
    with (folder / filename).open('rb') as stream:
        digest = hashlib.file_digest(stream, 'sha256').hexdigest()
    sums = (folder / 'SHA256SUMS').read_text(encoding='ascii').splitlines()
    require(sums.count(f'{digest}  {filename}') == 1, 'Starting package checksum failed')
    print(f'Accepted {filename} SHA-256 {digest}', flush=True)
    return folder / filename


def mac_signature(app):
    fingerprint = json.loads(IDENTITY.read_bytes())['macos']['signing_certificate_sha1']
    requirement = f'=identifier "app.meldow.test" and certificate leaf = H"{fingerprint}"'
    run('codesign', '--verify', '--strict', '--deep', '-R', requirement, app)


def install_first(folder, installer):
    if WINDOWS:
        root = Path(os.environ['ProgramFiles']) / PRODUCT
        require(not root.exists(), 'Runner already contains Meldow Test')
        run('msiexec.exe', '/i', installer, '/qn', '/norestart', timeout=150)
        return root, root / 'meldow-agent.exe', root / 'meldow-build.json'
    root = Path.home() / 'Applications' / 'Meldow Test.app'
    require(not root.exists() and not root.is_symlink(), 'Runner already contains Meldow Test')
    root.parent.mkdir(exist_ok=True)
    mount = folder / 'volume'
    run('hdiutil', 'attach', installer, '-nobrowse', '-readonly', '-mountpoint', mount)
    try:
        mac_signature(mount / root.name)
        run('ditto', mount / root.name, root)
    finally:
        run('hdiutil', 'detach', mount)
    return root, root / 'Contents/MacOS/meldow-agent', root / 'Contents/Resources/meldow-build.json'


def installed(root, metadata, version, build):
    record = json.loads(metadata.read_bytes())
    require((record['product'], record['version'], record['build']) == (PRODUCT, version, build),
            'Unexpected product, version or build on disk')
    if WINDOWS:
        receipt = json.loads((root / 'installed.json').read_bytes())
        require(all(receipt[key] == record[key] for key in ('product', 'build', 'version', 'source_tree_sha256')),
                'Installed MSI receipt mismatch')
    else:
        mac_signature(root)
        require(record['update_policy'] == 'sparkle', 'Sparkle disabled in starting DMG or installed update')
    print(f'Installed {version}, build {build}', flush=True)


def invoke(agent, action, **arguments):
    payload = json.dumps({'command': {'type': action, **arguments}})
    print(f'Using the installed agent for {action}', flush=True)
    return json.loads(run(agent, 'call', 'update', payload, timeout=35))


def choose(agent, action, **arguments):
    # WebView2 exposes the action buttons to Windows UI Automation. A fresh
    # desktop may still have the setup overlay covering the update dialog.
    if WINDOWS:
        script = Path(__file__).with_name('choose.ps1')
        result = subprocess.run(['powershell.exe', '-NoProfile', '-File', script, action],
                                capture_output=True, timeout=25)
        if result.returncode == 0:
            print(f'Invoked the visible {action} button through Windows UI Automation', flush=True)
            return
        require(result.returncode == 3, 'Windows update button automation failed')
        print('Update dialog not visible on this desktop', flush=True)
    else:
        import ctypes
        ax = ctypes.CDLL('/System/Library/Frameworks/ApplicationServices.framework/ApplicationServices')
        if ax.AXIsProcessTrusted():
            result = subprocess.run(['swift', Path(__file__).with_name('choose.swift'), action], timeout=90)
            if result.returncode == 0:
                print(f'Invoked the visible {action} button through macOS Accessibility', flush=True)
                return
            require(result.returncode == 3, 'Mac update button automation failed')
        print('Update button unavailable to Accessibility on this desktop', flush=True)
    invoke(agent, action, **arguments)


def wait_status(agent, seconds, accept):
    deadline = time.monotonic() + seconds
    last = None
    while time.monotonic() < deadline:
        try:
            status = json.loads(run(agent, 'call', 'query_update_status', timeout=12))
        except (OSError, RuntimeError, subprocess.TimeoutExpired):
            time.sleep(1)
            continue
        state = status['phase'], status['current_build'], status['error']
        if last != state:
            print('Updater phase, build and error:', *state, flush=True)
            last = state
        require(status['phase'] not in ('failed', 'rolled_back', 'repair_required', 'awaiting_reboot'),
                f'Update did not complete: {state}, blockers {status["blockers"]}')
        if status['checks_enabled'] and accept(status):
            return status
        time.sleep(1)
    raise TimeoutError(f'No matching response from the installed agent; last state {last}')


def exercise(folder, args):
    root, agent, metadata = install_first(folder, first_installer(folder, args.from_version))
    installed(root, metadata, args.from_version, args.from_build)
    if WINDOWS:
        subprocess.Popen([root / 'meldow.exe'], stdin=subprocess.DEVNULL,
                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    else:
        run('open', '-n', root)
    old = wait_status(agent, 90, lambda s: s['phase'] != 'disabled')
    require((old['version'], old['current_build']) == (args.from_version, args.from_build),
            'The running application differs from the starting package')
    # Allow the first automatic check. Retry an old edge-cache response using
    # the same Check command that the settings page sends.
    for attempt in range(12):
        if attempt:
            invoke(agent, 'check')
        try:
            current = wait_status(agent, 90, lambda s: s['phase'] == 'available' or (
                s['phase'] == 'idle' and s['checked_at'] is not None))
        except TimeoutError:
            if attempt:
                raise
            print('No automatic offer before setup completed. Trying Check.', flush=True)
            continue
        if current['phase'] == 'available':
            print('Update discovered automatically' if not attempt else 'Update discovered after explicit Check',
                  flush=True)
            break
        time.sleep(25)
    else:
        raise RuntimeError('The active Test feed did not offer an upgrade')
    candidate = current['candidate']
    require(candidate['local_package'] is False and candidate['build'] == args.to_build
            and candidate['version'] == args.to_version and candidate['size'] > 0
            and all(candidate['notes'][language] for language in ('en', 'zh-Hans')),
            'Unexpected online update candidate or missing release notes')
    print(f'Test offer {candidate["version"]}, build {candidate["build"]}, {candidate["size"]} bytes', flush=True)
    choose(agent, 'download')
    ready = wait_status(agent, 240, lambda s: s['phase'] == 'ready')
    require(ready['candidate']['build'] == args.to_build, 'Candidate changed before installation')
    choose(agent, 'install', expected_build=args.to_build)
    # Do not run the CLI from a folder that the updater needs to replace.
    # In particular, an open agent.exe can prevent Windows Installer committing.
    deadline = time.monotonic() + 240
    while time.monotonic() < deadline:
        time.sleep(2)
        try:
            if json.loads(metadata.read_bytes())['build'] == args.to_build:
                break
        except (OSError, ValueError):
            continue
    else:
        wait_status(agent, 8, lambda _: True)
        raise RuntimeError('Installed files were not replaced')
    # Do not manually launch or repair the target. A new authenticated IPC
    # response and matching installed files must both survive the health check.
    def healthy(status):
        return (status['current_build'] == args.to_build and status['version'] == args.to_version
                and status['phase'] in ('idle', 'committed') and not status['error'])
    wait_status(agent, 150, healthy)
    time.sleep(10)
    wait_status(agent, 35, healthy)
    installed(root, metadata, args.to_version, args.to_build)
    print('PASS: online update, restart and live version check completed', flush=True)


if __name__ == '__main__':
    require(os.environ.get('GITHUB_ACTIONS') == 'true' and os.environ.get('RUNNER_ENVIRONMENT') == 'github-hosted'
            and os.environ.get('GITHUB_REPOSITORY') == REPOSITORY and not os.environ.get('MELDOW_HOME')
            and (WINDOWS or sys.platform == 'darwin'), 'An isolated GitHub-hosted desktop is required')
    parser = argparse.ArgumentParser(description=__doc__)
    for side in ('from', 'to'):
        parser.add_argument(f'--{side}-version', required=True)
        parser.add_argument(f'--{side}-build', required=True, type=int)
    options = parser.parse_args()
    require(VERSION.fullmatch(options.from_version) and VERSION.fullmatch(options.to_version)
            and 0 < options.from_build < options.to_build, 'Expected two increasing Test builds')
    with tempfile.TemporaryDirectory(prefix='test-update-', dir=os.environ['RUNNER_TEMP']) as workspace:
        exercise(Path(workspace), options)
