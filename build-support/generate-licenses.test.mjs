import { readFileSync, readdirSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { test } from 'node:test';
import assert from 'node:assert/strict';

const read = path => readFileSync(new URL(`../${path}`, import.meta.url), 'utf8');
const native = JSON.parse(read('licenses/native-inventory.json'));
const inventory = JSON.parse(read('third-party-licenses.json'));
test('native asset inventory matches source bytes and covers backend tray artwork', () => {
  for (const asset of native.assets) {
    const bytes = readFileSync(new URL(`../${asset.path}`, import.meta.url));
    assert.equal(createHash('sha256').update(bytes).digest('hex'), asset.sha256, asset.path);
  }
  const tray = 'crates/oink-agent/src/tray/images/';
  for (const name of readdirSync(new URL(`../${tray}`, import.meta.url)).filter(name => name.endsWith('.png'))) {
    const path = tray + name;
    const asset = native.assets.find(asset => asset.path === path);
    assert.ok(asset, path);
    assert.equal(asset.ownership, 'first-party', path);
    const mac = name.startsWith('mac-');
    assert.deepEqual(asset.scope, [mac ? 'runtime' : 'test'], path);
    assert.deepEqual(asset.platforms, [mac ? 'macos-arm64' : 'windows-x64'], path);
  }
});
test('generator excludes first-party artwork while retaining its package inventory and project license', () => {
  const ownAssets = native.assets.filter(asset => asset.ownership === 'first-party');
  assert.ok(ownAssets.some(asset => asset.path.endsWith('.svg')));
  assert.ok(ownAssets.some(asset => asset.path.endsWith('.bmp')));
  for (const asset of ownAssets) {
    assert.equal(asset.licenseExpression, 'GPL-3.0-only');
    assert.ok(asset.licenseFiles.some(file => file.path === 'LICENSE'));
    assert.match(asset.sha256, /^[a-f0-9]{64}$/);
    assert.ok(!inventory.components.some(component => component.id === asset.id), asset.id);
    assert.ok(!read('THIRD_PARTY_LICENSES.md').includes(asset.name), asset.name);
    assert.ok(!read('NOTICE').includes(`${asset.name} ${asset.version}`), asset.name);
  }
});
test('generator retains every third-party native component and asset', () => {
  for (const component of [...native.components, ...native.assets.filter(asset => asset.ownership !== 'first-party')]) {
    assert.ok(inventory.components.some(item => item.id === component.id), component.id);
  }
  assert.ok(inventory.components.some(component => component.name === 'oink-ui'));
});

test('native menu SVGs are inventoried with their reviewed shape ownership', () => {
  const menu = 'apps/oink/src-tauri/icons/menu/';
  const library = new Set(['lock.svg', 'resume.svg', 'show.svg', 'show-screens.svg']);
  for (const name of readdirSync(new URL(`../${menu}`, import.meta.url)).filter(name => name.endsWith('.svg'))) {
    const asset = native.assets.find(asset => asset.path === menu + name);
    assert.ok(asset, menu + name);
    const expression = name === 'unlock.svg' ? 'GPL-3.0-only AND MIT' : library.has(name) ? 'MIT' : 'GPL-3.0-only';
    assert.equal(asset.licenseExpression, expression, name);
    assert.equal(asset.ownership, expression === 'GPL-3.0-only' ? 'first-party' : 'third-party', name);
    assert.deepEqual(asset.platforms, ['windows-x64'], name);
    assert.deepEqual(asset.scope, ['runtime'], name);
    if (expression.includes('MIT')) {
      assert.ok(asset.licenseFiles.some(file => file.path === 'licenses/native/oink-ui-1.0.5-LICENSE.txt'), name);
    }
  }
});

test('Meldow assets replace upstream promotion and preserve attribution', () => {
  assert.equal(inventory.product, 'Meldow');
  const notice = read('NOTICE');
  assert.match(notice, /modified version of Oink/);
  assert.match(notice, /2026 Hachiwii/);
  assert.ok(notice.includes('https://github.com/oinkvm/oink'));
  assert.match(notice, /Meldow modifications copyright © 2026 musterkill007/);
  assert.ok(notice.includes('https://github.com/musterkill007/meldow'));
  assert.match(notice, /Modified by musterkill007 since \d{4}-\d{2}-\d{2}/);
  assert.match(notice, /GPL-3\.0-only.*LICENSE-ADDITIONAL-TERMS\.md/);
  for (const name of ['kofi.svg', 'wechat.svg', 'wechat-qr.png']) {
    assert.ok(!native.assets.some(asset => asset.path === 'apps/oink/src/sponsor/' + name));
  }
  const mark = native.assets.find(asset => asset.path === 'apps/oink/src/brand/mark.svg');
  assert.equal(mark.ownership, 'first-party');
  assert.equal(mark.licenseExpression, 'GPL-3.0-only');
  assert.deepEqual(mark.licenseFiles.map(file => file.path), ['LICENSE', 'LICENSE-ADDITIONAL-TERMS.md']);
  const source = read(mark.path);
  const glyphs = [...source.matchAll(/<path d="([^"]+)"/g)];
  assert.equal(glyphs.length, 2);
  const controls = [...source.matchAll(/<circle [^>]*fill="([^"]+)"/g)].map(match => match[1]);
  assert.deepEqual(controls, ['#ff655b', '#ffbd39', '#38cf70']);
  const artwork = ['apps/oink/src/brand/Brand.tsx'];
  for (const os of ['macos', 'windows']) {
    for (const variant of ['', '-dark']) {
      const path = `apps/oink/src-tauri/icons/appicon-${os}${variant}.svg`;
      assert.ok(native.assets.some(asset => asset.path === path), path);
      artwork.push(path);
    }
  }
  for (const path of artwork) {
    const svg = read(path);
    for (const [, d] of glyphs) assert.ok(svg.includes(d), path);
    for (const color of controls) assert.ok(svg.includes(color), path);
  }
});

test('desktop icon bundles preserve the native size sets and full image payloads', () => {
  const file = name => readFileSync(new URL(`../apps/oink/src-tauri/icons/${name}`, import.meta.url));
  const ico = file('icon.ico');
  const sizes = [16, 24, 32, 48, 64, 256];
  assert.equal(ico.readUInt16LE(2), 1);
  assert.equal(ico.readUInt16LE(4), sizes.length);
  for (const [i, size] of sizes.entries()) {
    const start = 6 + 16 * i;
    const offset = ico.readUInt32LE(start + 12);
    assert.equal(ico[start] || 256, size);
    assert.equal(ico[start + 1] || 256, size);
    assert.equal(ico.readUInt16LE(start + 6), 32);
    assert.ok(offset + ico.readUInt32LE(start + 8) <= ico.length);
    assert.equal(ico.toString('hex', offset, offset + 8), '89504e470d0a1a0a');
    assert.equal(ico.readUInt32BE(offset + 16), size);
    assert.equal(ico.readUInt32BE(offset + 20), size);
  }
  for (const name of ['icon.icns', 'icon-dark.icns']) {
    assert.ok(native.assets.some(asset => asset.path === 'apps/oink/src-tauri/icons/' + name), name);
    const icns = file(name);
    assert.equal(icns.toString('ascii', 0, 4), 'icns');
    assert.equal(icns.readUInt32BE(4), icns.length);
    const elements = new Set();
    for (let at = 8; at < icns.length;) {
      const size = icns.readUInt32BE(at + 4);
      assert.ok(size > 8 && at + size <= icns.length);
      elements.add(icns.toString('ascii', at, at + 4));
      at += size;
    }
    for (const key of ['ic07', 'ic08', 'ic09', 'ic10']) assert.ok(elements.has(key), name + ' ' + key);
  }
});
