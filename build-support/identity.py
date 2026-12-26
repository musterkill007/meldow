#!/usr/bin/env python3
"""Shared release identity and remote signing configuration."""
import json
import os
import re
from pathlib import Path
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parents[1]
IDENTITY = json.loads((ROOT / 'packaging/identity.json').read_text())


def macos_team_id():
    """Resolve the release team's signing identity only when signing is requested."""
    team = os.environ.get('MELDOW_APPLE_TEAM_ID', '') or IDENTITY['macos']['team_id']
    if not re.fullmatch(r'[A-Z0-9]{10}', team) or team == '893V37X2CW':
        raise ValueError('MELDOW_APPLE_TEAM_ID must identify the Meldow developer team')
    return team


def artifact_stem(version, platform, arch):
    """Public URLs use display versions; numeric builds stay in package metadata."""
    return f"{IDENTITY['name'].replace(' ', '-')}-{version}-{platform}-{arch}"


def windows_product_version(build):
    """MSI's 8/8/16 fields preserve global build ordering across human versions."""
    if type(build) is not int or not 1 <= build < 2**31:
        raise ValueError('release build must be in 1..2147483647')
    return f'{build >> 24}.{(build >> 16) & 255}.{build & 65535}'


def signpath_configuration():
    ns = 'http://signpath.io/artifact-configuration/v1'
    ET.register_namespace('', ns)
    def child(parent, tag, **attrs):
        return ET.SubElement(parent, '{' + ns + '}' + tag, attrs)
    root = ET.Element('{' + ns + '}artifact-configuration')
    archive = child(root, 'zip-file')
    installer = child(archive, 'msi-file', path=f"{IDENTITY['name'].replace(' ', '-')}-*-windows-x64.msi")
    directory = child(installer, 'directory', path=f"application/{IDENTITY['windows']['install_directory']}")
    for role in ['ui', 'agent', 'service', 'update_worker', 'crash_collector']:
        child(child(directory, 'pe-file', path=IDENTITY['binaries'][role] + '.exe'), 'authenticode-sign')
    child(installer, 'authenticode-sign')
    ET.indent(root)
    return ET.tostring(root, encoding='utf-8', xml_declaration=True) + b'\n'


if __name__ == '__main__':
    (ROOT / '.signpath/artifact-configurations/windows-msi-v1.xml').write_bytes(signpath_configuration())
