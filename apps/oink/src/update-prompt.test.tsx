// @vitest-environment jsdom
import { act, cleanup, render, screen } from '@testing-library/react';
import { afterEach, beforeAll, expect, it, vi } from 'vitest';
import { App } from './App';
import { agent } from './api/store';
import type { Overview } from './api/types';
import type { UpdateStatus } from './api/update';
import { setLanguage } from './i18n';
import { closeUpdateDialog } from './window/Upgrade';

const backend = vi.hoisted(() => ({ commands: [] as unknown[], reply: null as unknown }));
vi.mock('./api/store', async original => ({ ...await original<typeof import('./api/store')>(), start: vi.fn() }));
vi.mock('./api/transport', async original => ({
  ...await original<typeof import('./api/transport')>(),
  transport: {
    call: async ({ method, params }: { method: string; params?: { command: unknown } }) => {
      if (method === 'update') { backend.commands.push(params!.command); return backend.reply; }
      return method === 'group' ? { members: [] } : [];
    },
    shell: async () => null,
    onEvent: async () => () => {},
  },
}));
beforeAll(() => {
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  Object.defineProperty(window, 'matchMedia', { value: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }) });
});
afterEach(() => { act(() => closeUpdateDialog()); cleanup(); agent.reset(); localStorage.clear(); backend.commands = []; });

const overview = (onboarding_done: boolean): Overview => ({ this_device: { id: 'self', fingerprint: 'self', name: 'Local', os: 'macos', os_version: '', model: null, app_version: '0.4.8' }, group: null, service: 'running', sharing_enabled: true, pause: { paused: false, scope: 'local', revision: 0, author: null, author_name: null, emergency: false, reason: 'none', capture_detached: false, settling: false }, focus_lock: null, focus: null, onboarding_done, alerts: [] });
const idle: UpdateStatus = { current_build: 120, version: '0.4.8', checks_enabled: true, phase: 'idle', candidate: null, checked_at: null, next_check: null, deferred_until: null, blockers: [], progress: null, error: null, scope: 'user', can_change_policy: true };
const found: UpdateStatus = { ...idle, phase: 'available', candidate: { build: 121, version: '0.4.9', size: 1, published_at: null, severity: 'normal', notes: { en: 'Fixes' } } };

it.each([['opens over the main window', true], ['waits behind the first-run setup', false]] as const)('a new version %s', async (_, done) => {
  setLanguage('en');
  backend.reply = { ...idle, phase: 'checking' };
  agent.adopt('boot', { platform: 'macos', version: '0.4.8', build: '120', backend: 'agent' });
  agent.adopt('update', idle);
  render(<App/>);
  await act(async () => {});
  expect(backend.commands).toEqual([{ type: 'check' }]);
  // Until the overview is known, the window cannot tell whether the setup is due.
  act(() => agent.adopt('update', found));
  expect(screen.queryByText('Update to 0.4.9 (121)')).toBeNull();
  await act(async () => { agent.adopt('overview', overview(done)); });
  expect(screen.queryAllByText('Update to 0.4.9 (121)')).toHaveLength(done ? 1 : 0);
  expect(backend.commands).toHaveLength(1);
});
