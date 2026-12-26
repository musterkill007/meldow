"""Bundle language declarations and OS-owned permission prompt resources."""
import plistlib

DECLARATIONS = {'CFBundleDevelopmentRegion': 'en', 'CFBundleLocalizations': ['en', 'zh-Hans']}
STRINGS = {
    'en': {
        'CFBundleName': 'Meldow Test',
        'CFBundleDisplayName': 'Meldow Test',
        'NSAudioCaptureUsageDescription': 'Meldow shares system audio with your selected devices.',
        'NSMicrophoneUsageDescription': 'Meldow uses this microphone only when sharing is enabled and paired devices request audio.',
        'NSLocalNetworkUsageDescription': 'Meldow discovers and connects your devices on the local network.',
    },
    'zh-Hans': {
        'CFBundleName': 'Meldow Test',
        'CFBundleDisplayName': 'Meldow Test',
        'NSAudioCaptureUsageDescription': 'Meldow 与你选择的设备共享系统音频。',
        'NSMicrophoneUsageDescription': '在你开启麦克风共享后，Meldow 仅在已配对设备使用时采集声音。',
        'NSLocalNetworkUsageDescription': 'Meldow 在局域网中发现并连接你的设备。',
    },
}


def localized_strings(language, permissions):
    return {key: value for key, value in STRINGS[language].items()
            if permissions or not key.endswith('UsageDescription')}


def write_localizations(bundle, permissions=False):
    # Both the backend host and the nested WKWebView helper must advertise the
    # same languages. Otherwise macOS can select English for the helper even
    # though the user's first preferred language is one the UI supports.
    for language in STRINGS:
        directory = bundle / 'Contents/Resources' / (language + '.lproj')
        directory.mkdir(parents=True, exist_ok=True)
        (directory / 'InfoPlist.strings').write_bytes(plistlib.dumps(localized_strings(language, permissions)))


def verify_localizations(bundle, info, permissions=False):
    if any(info.get(key) != value for key, value in DECLARATIONS.items()):
        raise RuntimeError('Mac bundle must declare the en and zh-Hans localizations')
    for language in STRINGS:
        resource = bundle / 'Contents/Resources' / (language + '.lproj') / 'InfoPlist.strings'
        if not resource.is_file() or plistlib.loads(resource.read_bytes()) != localized_strings(language, permissions):
            raise RuntimeError('Mac localized InfoPlist.strings missing or incorrect: ' + language)
    if permissions and any(info.get(key) != value for key, value in STRINGS['en'].items()):
        raise RuntimeError('Mac permission fallback strings differ from English localization')
