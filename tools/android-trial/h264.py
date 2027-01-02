"""An H.264-only Linux peer for the Android WebView on this same hosted VM."""
import asyncio
from fractions import Fraction
import json
import logging
import re

from drive import COMPONENT, HERE, OUT, PACKAGE, WEB, adb, capture, foreground
from aiohttp import web
from aiortc import (
    MediaStreamTrack, RTCConfiguration, RTCPeerConnection, RTCRtpSender, RTCSessionDescription,
)
from av import Packet


class Pictures(MediaStreamTrack):
    kind = 'video'

    def __init__(self):
        super().__init__()
        self.ready = asyncio.Event()
        path = HERE.parents[1] / 'crates/oink-video/tests/fixtures/extended-display-640x360.h264'
        # Access-unit delimiters mark complete pictures. Preserve the original
        # encoder's SPS, PPS and all picture bytes. aiortc packetizes av.Packet.
        self.units = re.split(rb'\x00\x00\x00\x01\x09.', path.read_bytes(), flags=re.S)[1:]
        if len(self.units) != 60:
            raise ValueError('Unexpected H.264 fixture')
        self.sent = 0

    async def recv(self):
        await self.ready.wait()
        await asyncio.sleep(1 / 30)
        packet = Packet(self.units[self.sent % len(self.units)])
        packet.pts = self.sent * 3000
        packet.time_base = Fraction(1, 90000)
        self.sent += 1
        return packet


async def main():
    if adb('emu', 'avd', 'name').splitlines()[0] != b'meldowtrial':
        raise SystemExit('Expected the temporary test AVD')
    adb('shell', 'am', 'force-stop', PACKAGE)
    logging.disable(logging.CRITICAL)
    track = Pictures()
    pc = RTCPeerConnection(RTCConfiguration(iceServers=[]))
    video = pc.addTransceiver(track, direction='sendonly')
    allowed = [c for c in RTCRtpSender.getCapabilities('video').codecs
               if c.mimeType == 'video/H264' and c.parameters.get('packetization-mode') == '1'
               and c.parameters.get('profile-level-id') == '42e01f']
    if len(allowed) != 1:
        raise RuntimeError('The H.264 profile is not available')
    video.setCodecPreferences(allowed)
    channel = pc.createDataChannel('meldow-phone')
    report = {'stage': 'start', 'codec': 'H264', 'profile': '42e01f'}
    tapped, stopped, ended = asyncio.Event(), asyncio.Event(), asyncio.Event()
    loop = asyncio.get_running_loop()
    start = loop.time()

    def clock():
        return int((loop.time() - start) * 1000)

    @channel.on('message')
    def message(text):
        data = json.loads(text)
        kind = data.get('type')
        if not track.ready.is_set():
            if kind == 'auth' and data.get('key') == 'A' * 43:
                channel.send(json.dumps(dict(type='live', clock=clock(), key='B' * 43, control=True, title='Meldow')))
                track.ready.set()
                report['stage'] = 'authenticated'
        elif kind == 'ping':
            channel.send(json.dumps(dict(type='pong', clock=clock())))
        elif kind == 'tap' and (data.get('width'), data.get('height')) == (640, 360):
            if abs(data['x'] - 0.5) < 0.05 and abs(data['y'] - 0.5) < 0.05:
                tapped.set()
        elif kind == 'stop':
            stopped.set()

    async def get(request):
        if request.path == '/health':
            return web.Response(status=204)
        if request.path == '/':
            report['page'] = 'alias' if request.host.startswith('10.0.2.2:') else 'adb_reverse'
            html = (WEB / 'index.html').read_text().replace('</body>', '<script defer src="/observe.js"></script></body>')
            return web.Response(text=html, content_type='text/html', headers={'Cache-Control': 'no-store'})
        if request.path in ('/phone.css', '/phone.js', '/observe.js'):
            return web.FileResponse((HERE if request.path == '/observe.js' else WEB) / request.path[1:])
        raise web.HTTPNotFound()

    async def tap(point):
        if len(point) != 2 or not all(type(n) is int and 0 <= n < 4096 for n in point) or not foreground():
            raise web.HTTPBadRequest()
        await asyncio.to_thread(adb, 'shell', 'input', 'tap', *point)

    async def post(request):
        if request.headers.get('Origin') != 'http://' + request.host:
            raise web.HTTPForbidden()
        data = await request.json()
        if request.path == '/offer' and report['stage'] == 'start' and data.get('hint') == 'A' * 16:
            report['stage'] = 'offered'
            await pc.setLocalDescription(await pc.createOffer())
            offer = pc.localDescription.sdp
            report['candidates'] = offer.count('a=candidate:')
            return web.json_response(dict(id='d' * 32, sdp=offer))
        if request.path == '/answer' and report['stage'] == 'offered' and data.get('id') == 'd' * 32:
            answer = data['sdp']
            if not re.search(r'^a=rtpmap:\d+ H264/90000', answer, re.M | re.I):
                report['stage'] = 'codec_rejected'
                raise web.HTTPBadRequest()
            report['stage'] = 'answered'
            await pc.setRemoteDescription(RTCSessionDescription(sdp=answer, type='answer'))
        elif request.path == '/picture' and track.ready.is_set() and data['presented'] >= 5:
            report.update(stage='picture', presented=int(data['presented']))
            await asyncio.to_thread(capture, 'avc')
            await tap(data['window'])
            await asyncio.wait_for(tapped.wait(), 8)
            report['stage'] = 'tap'
            await tap(data['stop'])
        elif request.path == '/ended' and tapped.is_set():
            ended.set()
        else:
            raise web.HTTPBadRequest()
        return web.Response(status=204)

    app = web.Application(client_max_size=65536)
    app.router.add_get('/{name}', get)
    app.router.add_get('/', get)
    app.router.add_post('/{name}', post)
    runner = web.AppRunner(app, access_log=None)
    await runner.setup()
    await web.TCPSite(runner, '127.0.0.1', 0).start()
    port = runner.addresses[0][1]
    adb('reverse', f'tcp:{port}', f'tcp:{port}')
    try:
        await asyncio.to_thread(adb, 'shell', 'am', 'start', '-n', COMPONENT, '--ei', 'port', port)
        await asyncio.wait_for(asyncio.gather(ended.wait(), stopped.wait()), timeout=66)
        report['stage'] = 'passed'
    except TimeoutError:
        if foreground():
            capture('avc-failed')
        raise SystemExit('Android H.264 trial timed out') from None
    finally:
        report.update(sent=track.sent, tap=tapped.is_set(), stop=stopped.is_set(), ice=pc.iceConnectionState)
        (OUT / 'avc.json').write_text(json.dumps(report, indent=2) + '\n')
        print('Android H.264 trial:', report)
        adb('reverse', '--remove', f'tcp:{port}')
        await runner.cleanup()
        await pc.close()


if __name__ == '__main__':
    asyncio.run(main())
