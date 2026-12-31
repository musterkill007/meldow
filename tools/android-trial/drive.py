"""Serve the product viewer to a disposable AVD. Only the test peer drives ADB."""
import json
import os
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import subprocess
import time


HERE = Path(__file__).resolve().parent
WEB = HERE.parents[1] / 'crates/oink-agent/src/phone/web'
PACKAGE = 'app.meldow.mobiletrial'
COMPONENT = PACKAGE + '/.Trial'
SERIAL = 'emulator-5554'
if (os.getenv('GITHUB_ACTIONS') != 'true' or os.getenv('RUNNER_ENVIRONMENT') != 'github-hosted'
        or os.getenv('RUNNER_OS') != 'Linux' or os.getenv('RUNNER_ARCH') != 'X64'
        or os.getenv('ANDROID_SERIAL') != SERIAL):
    raise SystemExit('Run android.sh in the GitHub-hosted Android job')
OUT = Path(os.environ['RUNNER_TEMP']) / 'android-trial-results'


def adb(*args):
    return subprocess.check_output(['adb', '-s', SERIAL, *map(str, args)], timeout=20)


def foreground():
    lines = adb('shell', 'dumpsys', 'window').decode(errors='replace').splitlines()
    return any('mCurrentFocus=' in line and PACKAGE + '/' in line for line in lines)


def capture(name):
    if not foreground():
        raise RuntimeError('Expected the isolated test window')
    png = adb('exec-out', 'screencap', '-p')
    if not png.startswith(b'\x89PNG') or not foreground():
        raise RuntimeError('No isolated screen capture')
    (OUT / (name + '.png')).write_bytes(png)


def command(action, values):
    if action == 'portrait' or action == 'landscape':
        capture(action)
        return
    if action == 'rotate':
        adb('shell', 'wm', 'user-rotation', 'lock', '1')
        return
    if action not in ('tap', 'swipe') or not foreground():
        raise RuntimeError('Unexpected action or target')
    if len(values) != (2 if action == 'tap' else 4):
        raise ValueError('Invalid point count')
    if not all(type(x) is int and 0 <= x < 4096 for x in values):
        raise ValueError('Invalid touch point')
    adb('shell', 'input', action, *values, *(['340'] if action == 'swipe' else []))
    report['gestures'] += 1


def record(data):
    # Never export a URL, SDP, page content or identifiers from the browser.
    for key in ('stage', 'state', 'codec', 'rtc', 'step', 'fault', 'ice', 'preference',
                'profile', 'recvProfiles', 'sendProfiles'):
        value = data.get(key)
        if isinstance(value, str) and len(value) < 55 and value.replace('_', '').isalnum():
            report[key] = value
    for key in ('connections', 'taps', 'scrolls', 'reasons', 'decoded', 'paused', 'live', 'visibility',
                'webview', 'offered', 'answered', 'width', 'candidates', 'h264',
                'h264Sender', 'send42e01f', 'recv42e01f'):
        if type(data.get(key)) is int:
            report[key] = data[key]
    (OUT / 'android.json').write_text(json.dumps(report, indent=2) + '\n')


class Handler(BaseHTTPRequestHandler):
    timeout = 5

    def log_message(self, *_):
        pass

    def respond(self, data=b'', content_type='text/plain', status=200):
        self.send_response(status)
        self.send_header('Cache-Control', 'no-store')
        self.send_header('Content-Type', content_type + '; charset=utf-8')
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        host = self.headers.get('Host')
        if host not in origins:
            self.respond(status=403)
            return
        if self.path == '/health':
            self.respond(status=204)
            return
        if self.path == '/':
            report['transport'] = origins[host]
            record({'stage': 'document'})
        item = files.get(self.path)
        if item is None:
            self.respond(status=404)
        else:
            self.respond(*item)

    def do_POST(self):
        host = self.headers.get('Host')
        if self.path != '/fixture' or host not in origins or self.headers.get('Origin') != 'http://' + host:
            self.respond(status=403)
            return
        try:
            length = int(self.headers['Content-Length'])
            if not 0 < length < 2048:
                raise ValueError('Invalid size')
            payload = json.loads(self.rfile.read(length))
            record(payload)
            action = payload.get('action')
            if action:
                command(action, payload.get('points', []))
            if payload.get('complete') is True:
                report['result'] = 'passed' if payload.get('success') is True else 'failed'
                record(payload)
            self.respond()
        except (ValueError, TypeError, RuntimeError, subprocess.SubprocessError) as exc:
            print('Android trial action failed:', type(exc).__name__)
            report['result'] = 'failed'
            self.respond(status=500)


if __name__ == '__main__':
    if adb('emu', 'avd', 'name').splitlines()[0] != b'meldowtrial':
        raise SystemExit('Expected the temporary test AVD')
    OUT.mkdir()
    report = {'result': 'running', 'stage': 'begin', 'gestures': 0}
    record({})
    html = (WEB / 'index.html').read_text()
    if '<head>' not in html:
        raise SystemExit('Unexpected viewer document')
    html = html.replace('<head>', '<head><script src="/peer.js"></script>', 1)
    files = {
        '/': (html.encode(), 'text/html'),
        '/phone.js': ((WEB / 'phone.js').read_bytes(), 'text/javascript'),
        '/phone.css': ((WEB / 'phone.css').read_bytes(), 'text/css'),
        '/peer.js': ((HERE / 'peer.js').read_bytes(), 'text/javascript'),
    }
    # Reachable only from the runner and the emulator via its host alias.
    with ThreadingHTTPServer(('127.0.0.1', 0), Handler) as server:
        server.daemon_threads = False
        port = server.server_port
        origins = {f'10.0.2.2:{port}': 'emulator_alias', f'127.0.0.1:{port}': 'adb_reverse'}
        server.timeout = 1
        adb('reverse', f'tcp:{port}', f'tcp:{port}')
        try:
            adb('shell', 'am', 'start', '-n', COMPONENT, '--ei', 'port', port)
            deadline = time.monotonic() + 180
            while time.monotonic() < deadline and report['result'] == 'running':
                server.handle_request()
        finally:
            adb('reverse', '--remove', f'tcp:{port}')
    if report['result'] != 'passed':
        if foreground():
            capture('failed')
        report['result'] = 'failed'
        record({})
        raise SystemExit(f'Android viewer trial failed: {report}')
    print('Android WebView checks:', report)
