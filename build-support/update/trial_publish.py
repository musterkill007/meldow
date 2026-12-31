"""Publish only a matched Meldow Test prerelease and its two signed feeds."""
import argparse
import base64
import json
import os
from pathlib import Path
import subprocess
import time

import feed
import feed_site
import mac_trial
import windows_trial
import inhouse_release
import source_archive
from identity import IDENTITY
from provenance import digest

BRANCH = 'meldow-test-feed'
FILES = (mac_trial.RELATIVE, windows_trial.RELATIVE)
NOTES = feed.ROOT / '.github/test-update-notes.json'


def api(path, data=None, method='POST'):
    args = ['gh', 'api', 'repos/' + feed.workflow_repository() + '/' + path]
    if data is not None:
        args += ['--method', method, '--input', '-']
    return json.loads(subprocess.check_output(args, input=feed.encode(data) if data is not None else None))


def head():
    refs = api('git/matching-refs/heads/' + BRANCH)
    return next((item['object']['sha'] for item in refs if item['ref'] == 'refs/heads/' + BRANCH), None)


def remote_file(path, parent):
    file = api(f'contents/{path}?ref={parent}')
    feed.require(file['type'] == 'file' and file['encoding'] == 'base64', 'test_feed_missing')
    return base64.b64decode(file['content'])


def previous(site, renew):
    parent = head()
    if parent:
        for path in FILES:
            feed.write(site / path, remote_file(path, parent))
        history(site, allow_expired=True)
    else:
        feed.require(not renew, 'test_history_missing')
    feed.write(site.parent / 'parent.json', dict(sha=parent))


def history(site, allow_expired=False):
    config = feed.configuration()
    mac = feed_site.appcast((site / FILES[0]).read_bytes(), config, 'stable')
    win = feed.manifest((site / FILES[1]).read_bytes(), config['windows'][0], 'stable', allow_expired)
    feed.require(len(mac) == 1 and win['releases'] and
                 all(mac[0][key] == win['releases'][-1][key] for key in ('build', 'version')), 'mixed_test_feeds')
    return win['releases']


def package(work, platform):
    build, commit = int(os.environ['BUILD']), os.environ['GITHUB_SHA']
    directory = work / 'downloaded' / f'inhouse-{platform}-{build}'
    record = feed.read(directory / f'package-{platform}.json')
    feed.require(record['platform'] == platform, 'test_platform')
    files = inhouse_release.verified_files(record, directory, build, commit)
    return record, files[0]


def check_release(release, tag, commit, expected):
    feed.require(release['tag_name'] == tag and release['prerelease'] is True
                 and release['target_commitish'] == commit, 'test_release_identity')
    assets = release['assets']
    feed.require(len(assets) == len(expected) and all(a['state'] == 'uploaded' for a in assets)
                 and {a['name']: (a['size'], a['digest']) for a in assets} == expected, 'test_release_assets')


def publish_packages(work, site):
    mac, archive = package(work, 'macos')
    win, msi = package(work, 'windows')
    mac_trial.verify((site / FILES[0]).read_bytes(), mac, archive)
    windows_trial.verify((site / FILES[1]).read_bytes(), win, msi)
    tag, commit = 'v' + mac['version'], mac['source_commit']
    # GitHub's public tag endpoint excludes drafts. Resolve the draft by tag,
    # then check its immutable ID, target, and every asset before publishing.
    view = subprocess.check_output(['gh', 'release', 'view', tag, '--json', 'databaseId',
                                    '--repo', feed.workflow_repository()])
    endpoint = 'releases/' + str(json.loads(view)['databaseId'])
    release = api(endpoint)
    assets = [mac['artifact'], mac['disk_image'], win['artifact']]
    source = source_archive.stem(IDENTITY['version'], commit) + '.tar.gz'
    folder = work / 'proof'
    folder.mkdir()
    subprocess.run(['gh', 'release', 'download', tag, '--repo', feed.workflow_repository(),
                    '--pattern', source, '--pattern', 'SHA256SUMS', '--dir', folder], check=True)
    source_archive.verify(folder / source, commit, IDENTITY['version'], mac['source_tree_sha256'])
    files = [dict(name=source, size=(folder / source).stat().st_size, sha256=digest(folder / source)), *assets]
    sums = ''.join(f"{a['sha256']}  {a['name']}\n" for a in files).encode()
    feed.require((folder / 'SHA256SUMS').read_bytes() == sums, 'test_release_checksums')
    expected = {a['name']: (a['size'], 'sha256:' + a['sha256']) for a in files}
    expected['SHA256SUMS'] = (len(sums), 'sha256:' + feed.digest(sums))
    check_release(release, tag, commit, expected)
    if release['draft']:
        api(endpoint, dict(draft=False, prerelease=True, make_latest='false'), 'PATCH')
    live = api('releases/tags/' + tag)
    check_release(live, tag, commit, expected)
    feed.require(live['id'] == release['id'] and not live['draft']
                 and api('git/ref/tags/' + tag)['object']['sha'] == commit, 'test_release_tag')
    print('Verified published Test prerelease', tag, commit)


def deploy(work, site, renew):
    entries = history(site)
    parent = feed.read(site.parent / 'parent.json')['sha']
    current = head()
    if current != parent:
        # A retry after the ref moved can only repeat the read-back check.
        feed.require(current and all(remote_file(path, current) == (site / path).read_bytes()
                                     for path in FILES), 'test_feed_changed')
        return readback(site)
    if not renew:
        publish_packages(work, site)
    tree = api('git/trees', dict(tree=[
        dict(path=path, mode='100644', type='blob', content=(site / path).read_bytes().decode('utf-8'))
        for path in FILES]))
    message = ('Renew' if renew else 'Publish') + ' Meldow Test updates ' + entries[-1]['version']
    commit = api('git/commits', dict(tree=tree['sha'], parents=[parent] if parent else [],
                                     message=message + '\n\nCo-Authored-By: Codex <noreply@openai.com>'))
    if parent:
        api('git/refs/heads/' + BRANCH, dict(sha=commit['sha'], force=False), 'PATCH')
    else:
        api('git/refs', dict(ref='refs/heads/' + BRANCH, sha=commit['sha']))
    print('Committed both signed Test feeds', commit['sha'])
    readback(site)


def readback(site):
    # A cached previous feed can remain visible briefly. Verify what the
    # clients actually request, including the no-redirect Windows endpoint.
    pending = set(FILES)
    for attempt in range(24):
        for path in pending.copy():
            try:
                if feed.download(feed.base() + path, feed.MAX_FEED) == (site / path).read_bytes():
                    pending.remove(path)
            except OSError:
                pass
        if not pending:
            print('Both public Test feeds match the signed files')
            return
        time.sleep(15)
    raise ValueError('test_feed_readback')


def main():
    # Package provenance runs Git. Never pass signing keys to its subprocesses.
    seed = os.environ.pop(mac_trial.SECRET, '')
    pem = os.environ.pop(windows_trial.SECRET, '')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('operation', choices=['fetch', 'mac', 'windows', 'deploy', 'plan'])
    args = parser.parse_args()
    work = Path(os.environ['RUNNER_TEMP'])
    site = work / 'trial-site'
    config = feed.trust()
    repo = feed.workflow_repository()
    renew = os.environ['DELIVERY'] == 'renew'
    feed.require(os.environ['GITHUB_EVENT_NAME'] == 'workflow_dispatch' and
                 os.environ['GITHUB_REF'] == 'refs/heads/meldow-test-updates' and
                 (os.environ['DELIVERY'] in ('publish', 'renew') or
                  (os.environ['DELIVERY'] == 'verify' and args.operation == 'plan')) and
                 config['product'] == IDENTITY['bundle_id'] == 'app.meldow.test' and
                 feed.origin(config) == f'https://raw.githubusercontent.com/{repo}/{BRANCH}', 'test_dispatch_required')
    if args.operation == 'plan':
        previous(site, True)
        entries = history(site)
        if len(entries) >= 2:
            with open(os.environ['GITHUB_OUTPUT'], 'a') as out:
                for side, item in zip(('old', 'new'), entries[-2:], strict=True):
                    print(f"{side}_build={item['build']}", file=out)
                    print(f"{side}_version={item['version']}", file=out)
        else:
            print('Initial Test release. The next publication will exercise this installation.')
    elif args.operation == 'fetch':
        previous(site, renew)
    elif args.operation == 'mac':
        feed.require(not renew, 'unexpected_mac_signature')
        record, archive = package(work, 'macos')
        mac_trial.write_appcast(site, record, archive, feed.read(NOTES), work / 'trial-sparkle', key=seed)
    elif args.operation == 'windows':
        if renew:
            windows_trial.renew_manifest(site, key=pem)
        else:
            record, msi = package(work, 'windows')
            windows_trial.write_manifest(site, record, msi, feed.read(NOTES), key=pem)
    else:
        deploy(work, work / 'signed/trial-site', renew)


if __name__ == '__main__':
    main()
