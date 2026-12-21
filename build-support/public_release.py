#!/usr/bin/env python3
"""Stage the verified Mac ZIP and Windows MSI, their source and the public record."""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
from identity import IDENTITY
from provenance import ROOT, digest, source_tree_sha256
import source_archive
from update.feed import workflow_repository

SUFFIX = {'macos': '.zip', 'windows': '.msi'}


def reporting_configured(environment):
    dsn = environment.get('MELDOW_REPORT_DSN', '')
    region = environment.get('MELDOW_REPORT_REGION', '')
    if not dsn and region in ('', 'eu'):
        return False
    if region != 'eu' or not re.fullmatch(r'https://[a-fA-F0-9]{32}@o[0-9]+\.ingest\.de\.sentry\.io/[0-9]+', dsn):
        raise ValueError('Meldow reporting requires a valid EU configuration')
    return True


# Localized, user-visible list items in the same notices embedded by the app.
REPORT_DISCLOSURES = {
    'PRIVACY.md': ('Privacy contact: ', 'Report retention: ', ' days'),
    'PRIVACY.zh-CN.md': ('隐私联系邮箱：', '报告保留期限：', ' 天'),
    'PRIVACY.ja.md': ('個人情報の問い合わせ先：', 'レポートの保存期間：', ' 日'),
    'PRIVACY.ko.md': ('개인정보 문의처: ', '보고서 보관 기간: ', '일'),
}


def require_report_notice(configured):
    if not configured:
        return
    disclosures = set()
    for name, (contact, retention, units) in REPORT_DISCLOSURES.items():
        lines = (ROOT / name).read_text(encoding='utf-8').splitlines()
        emails = [s.removeprefix('- ' + contact) for s in lines if s.startswith('- ' + contact)]
        days = [s.removeprefix('- ' + retention) for s in lines if s.startswith('- ' + retention)]
        if (len(emails) != 1 or len(days) != 1
                or not re.fullmatch(r'[a-zA-Z0-9_.+-]+@(?:[a-zA-Z0-9-]+\.)+[a-zA-Z]{2,}', emails[0])
                or re.search(r'(?:@|\.)(?:example\.(?:com|org|net)|invalid|example|test)$', emails[0], re.I)
                or not re.fullmatch('[1-9][0-9]*' + re.escape(units), days[0])):
            raise ValueError(f'reporting requires privacy contact and retention in {name}: '
                             f'"- {contact}<email>" and "- {retention}<number>{units}"')
        disclosures.add((emails[0], days[0].removesuffix(units)))
    if len(disclosures) != 1:
        raise ValueError('reporting privacy contact and retention differ across languages')


def verify_reporting(proof, record):
    configured = proof.get('configured')
    if (type(configured) is not bool or proof.get('report_sent') is not False
            or proof != dict(configured=configured, report_sent=False, version=record['version'], build=record['build'])):
        raise ValueError('reporting check missing')
    return configured


def inputs(build, environment):
    if not re.fullmatch(r'[0-9]+', build) or not 28 <= int(build) < 2**31:
        raise ValueError('reserve a monotonically increasing build in 28..2147483647')
    if not re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+', IDENTITY['version']):
        raise ValueError('public release requires a stable product version')
    if reporting_configured(environment):
        # Both packages of a release report or neither does, and the
        # self-signed Mac package is built without reporting.
        raise ValueError('unset MELDOW_REPORT_DSN: the self-signed Mac package sends no reports')
    names = ['SIGNPATH_API_TOKEN', 'SIGNPATH_ORGANIZATION_ID', 'SIGNPATH_PROJECT_SLUG']
    supplied = [bool(environment.get(n)) for n in names]
    if any(supplied) and not all(supplied):
        raise ValueError('configure all SIGNPATH_API_TOKEN, SIGNPATH_ORGANIZATION_ID and SIGNPATH_PROJECT_SLUG, or none')
    return all(supplied)


def locate(packages, platform):
    """The Mac packager writes its record beside the ZIP, the MSI packager below the source tree hash."""
    records = ([Path(packages) / 'local-build.json'] if platform == 'macos'
               else list(Path(packages).glob('*/windows-x64/release.json')))
    if len(records) != 1 or not records[0].is_file():
        raise ValueError('expected one platform package record')
    return records[0]


def project_signed(record):
    """macOS ties the privacy grants to this certificate, so a release under another one loses them."""
    return (record.get('signing'), record.get('signing_certificate_sha1'), record.get('notarized')) == (
        'self-signed', IDENTITY['macos']['signing_certificate_sha1'], False)


def stage(packages, output, platform, build, commit):
    path = locate(packages, platform)
    record = json.loads(path.read_text())
    if platform == 'macos':
        # Both platforms list their files under the same name from here on.
        record['artifacts'] = [record.pop('archive')]
    if record.get('product') != IDENTITY['name']:
        raise ValueError('different package product')
    if record.get('update_test_feed') or record.get('mac_update_test_feed'):
        raise ValueError('qualification test builds cannot become public release assets')
    if (record['version'], record['build'], record['source_tree_sha256']) != (IDENTITY['version'], build, source_tree_sha256()):
        raise ValueError('package version/build/source differs from checkout')
    if record.get('source_commit') is not None:
        raise ValueError('public packages must use --public-version')
    if not re.fullmatch('[0-9a-f]{40}', commit):
        raise ValueError('full built commit required')
    proof = json.loads((path.parent / 'report-configuration-check.json').read_text())
    configured = verify_reporting(proof, record)
    if configured != reporting_configured(os.environ):
        raise ValueError('production reporting configuration mismatch')
    require_report_notice(configured)
    if platform == 'macos' and (record.get('distribution') != 'public' or not project_signed(record)):
        raise ValueError('expected the public Mac package signed with the project certificate')
    output.mkdir(parents=True, exist_ok=False)
    for artifact in record['artifacts']:
        source = path.parent / artifact['name']
        if source.is_symlink() or Path(artifact['name']).name != artifact['name'] or digest(source) != artifact['sha256'] or source.stat().st_size != artifact['size']:
            raise ValueError('package artifact hash/size mismatch')
        if source.suffix == SUFFIX[platform]:
            shutil.copy2(source, output / source.name)
    record['artifacts'] = [a for a in record['artifacts'] if Path(a['name']).suffix == SUFFIX[platform]]
    if len(record['artifacts']) != 1:
        raise ValueError('expected one Mac ZIP or one Windows MSI')
    record.update(built_commit=commit, reporting=proof)
    (output / f'release-{platform}.json').write_text(json.dumps(record, indent=2) + '\n')


def assemble(downloads, output, build, commit):
    records = {}
    artifacts = []
    sources = []
    tree = source_tree_sha256()
    for platform, suffix in SUFFIX.items():
        paths = list(downloads.rglob(f'release-{platform}.json'))
        if len(paths) != 1:
            raise ValueError('both successful platform records required')
        path = paths[0]; record = json.loads(path.read_text(encoding='utf-8-sig'))
        if record.get('product') != IDENTITY['name']:
            raise ValueError('different package product')
        if (record['version'], record['build'], record['built_commit'], record['source_tree_sha256']) != (IDENTITY['version'], build, commit, tree):
            raise ValueError('platform packages do not share the built source/version/build')
        if platform == 'macos' and not project_signed(record):
            raise ValueError('Mac package is not signed with the project certificate')
        configured = verify_reporting(record['reporting'], record)
        if records and configured != records['macos']['reporting']['configured']:
            raise ValueError('platform reporting configuration mismatch')
        if [Path(a['name']).suffix for a in record['artifacts']] != [suffix]:
            raise ValueError('Mac ZIP and Windows MSI required')
        for a in record['artifacts']:
            source = path.parent / a['name']
            if source.is_symlink() or Path(a['name']).name != a['name'] or digest(source) != a['sha256'] or source.stat().st_size != a['size']:
                raise ValueError('final package hash/size mismatch')
            sources.append(source)
            artifacts.append(a)
        records[platform] = record
    require_report_notice(records['macos']['reporting']['configured'])
    # Keep the installer lists stable for both updater parsers.
    archive = source_archive.export(output, commit, version=IDENTITY['version'], tree=tree)
    for source in sources:
        shutil.copy2(source, output / source.name)
    release = dict(schema=1, product=IDENTITY['name'], version=IDENTITY['version'], build=build,
                   built_commit=commit, source_tree_sha256=tree, platforms=records,
                   artifacts=artifacts, source_archive=archive)
    record_path = output / 'release.json'
    record_path.write_text(json.dumps(release, indent=2) + '\n')
    with (output / 'SHA256SUMS').open('a', encoding='ascii', newline='\n') as checksums:
        for path in [*(output / a['name'] for a in artifacts), record_path]:
            checksums.write(f'{digest(path)}  {path.name}\n')
    return [output / a['name'] for a in artifacts] + [output / archive['name'], record_path, output / 'SHA256SUMS']


def release_files(directory, commit):
    metadata = directory / 'release.json'
    checksums = directory / 'SHA256SUMS'
    if metadata.is_symlink() or checksums.is_symlink():
        raise ValueError('release metadata must be regular files')
    record = json.loads(metadata.read_bytes())
    if (record.get('product') != IDENTITY['name'] or record.get('built_commit') != commit
            or record.get('version') != IDENTITY['version'] or record.get('source_tree_sha256') != source_tree_sha256()):
        raise ValueError('release source differs from built commit')
    platform_assets = []
    reporting = set()
    for platform, suffix in SUFFIX.items():
        package = record['platforms'][platform]
        if (any(package[k] != record[k] for k in ('product', 'version', 'build', 'built_commit', 'source_tree_sha256'))
                or [Path(item['name']).suffix for item in package['artifacts']] != [suffix]):
            raise ValueError('inconsistent release platform')
        platform_assets.extend(package['artifacts'])
        reporting.add(verify_reporting(package['reporting'], package))
    if len(reporting) != 1 or record['artifacts'] != platform_assets:
        raise ValueError('inconsistent release assets or reporting')
    require_report_notice(True in reporting)
    archive = record.get('source_archive')
    if not archive or archive['name'] != source_archive.stem(record['version'], commit) + '.tar.gz':
        raise ValueError('missing corresponding source archive')
    lines = []
    for asset in [archive, *platform_assets]:
        name = asset['name']
        path = directory / name
        if (not re.fullmatch(r'[a-zA-Z0-9][a-zA-Z0-9_.-]*', name) or path.is_symlink() or not path.is_file()
                or path.stat().st_size != asset['size'] or digest(path) != asset['sha256']):
            raise ValueError('release asset hash/size mismatch')
        lines.append(f"{asset['sha256']}  {name}\n")
    lines.append(f'{digest(metadata)}  release.json\n')
    if checksums.read_bytes() != ''.join(lines).encode('ascii'):
        raise ValueError('release checksum list mismatch')
    source_archive.verify(directory / archive['name'], commit, record['version'], record['source_tree_sha256'])
    return [directory / item['name'] for item in [*platform_assets, archive]] + [metadata, checksums]


def publish(directory, commit, notes):
    repo = workflow_repository()
    files = release_files(directory, commit)
    tag = 'v' + IDENTITY['version']
    # --target only controls creation of a missing tag. Never attach these
    # installers to an already-existing tag that points at different sources.
    rows = subprocess.check_output(['git', 'ls-remote', '--tags', f'https://github.com/{repo}.git', f'refs/tags/{tag}', f'refs/tags/{tag}^{{}}'], text=True).splitlines()
    targets = dict(row.split() for row in rows)
    if rows:
        target = next((sha for sha, ref in targets.items() if ref.endswith('^{}')), rows[0].split()[0])
        if target != commit:
            raise ValueError('release tag already targets a different commit')
    subprocess.run(['gh', 'release', 'create', tag, '--repo', repo, '--draft', '--target', commit, '--title', IDENTITY['name'] + ' ' + IDENTITY['version'], '--notes-file', str(notes), *map(str, files)], check=True)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('operation', choices=['inputs', 'locate', 'stage', 'assemble', 'publish'])
    p.add_argument('--build', default=os.environ.get('BUILD', '31'))
    p.add_argument('--commit', default=os.environ.get('GITHUB_SHA'))
    p.add_argument('--packages', type=Path)
    p.add_argument('--platform', choices=['macos', 'windows'])
    p.add_argument('--output', type=Path)
    p.add_argument('--downloads', type=Path)
    p.add_argument('--notes', type=Path, default=Path('.github/release-notes.txt'))
    a = p.parse_args()
    if a.operation == 'inputs':
        workflow_repository()
        enabled = inputs(a.build, os.environ)
        with open(os.environ['GITHUB_OUTPUT'], 'a') as f:
            f.write('sign_windows=' + str(enabled).lower() + '\n')
    elif a.operation == 'locate':
        print(locate(a.packages, a.platform).parent)
    elif a.operation == 'stage':
        stage(a.packages, a.output, a.platform, int(a.build), a.commit)
    elif a.operation == 'assemble':
        assemble(a.downloads, a.output, int(a.build), a.commit)
    else:
        publish(a.output, a.commit, a.notes)


if __name__ == '__main__':
    main()
