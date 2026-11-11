// @vitest-environment jsdom
import type { ReactNode } from 'react';
import { act, cleanup, fireEvent, render } from '@testing-library/react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ApiFailure } from '../api/client';
import type { Device } from '../devices/types';
import { setLanguage } from '../i18n';
import { WindowShareDialog } from './WindowShareDialog';
import type { SharedWindow } from './types';

const api = vi.hoisted(() => ({ windows: vi.fn(), start: vi.fn() }));
vi.mock('./api', () => ({ windowShare: api }));
vi.mock('oink-ui', () => ({
  Dialog: ({ open, children, actions }: { open: boolean; children: ReactNode; actions: ReactNode }) =>
    open ? <div>{children}{actions}</div> : null,
  Button: ({ children, onClick, disabled }: { children: ReactNode; onClick?: () => void; disabled?: boolean }) =>
    <button onClick={onClick} disabled={disabled}>{children}</button>,
}));

const device = { id: 'b'.repeat(64), name: 'Windows', group: 'online' } as Device;
const window = (id: number, title: string, width: number, height: number): SharedWindow =>
  ({ id, pid: 498, app_name: 'ego lite', title, rect: { x: -1920, y: -310, width, height } });

beforeEach(() => {
  setLanguage('en');
  vi.clearAllMocks();
  api.windows.mockResolvedValue([window(104, 'Home', 1920, 1050), window(6824, 'Notes', 600, 400)]);
});
afterEach(cleanup);

async function open() {
  let view: ReturnType<typeof render>;
  await act(async () => { view = render(<WindowShareDialog device={device} container={null} onClose={() => {}} />); });
  return view!;
}

it('shows each window with its application and real size to tell similar windows apart', async () => {
  const view = await open();
  expect(view.getByText('ego lite · 1920 × 1050')).toBeTruthy();
  expect(view.getByText('ego lite · 600 × 400')).toBeTruthy();
});

it('shares exactly the chosen window and explains a window that disappeared', async () => {
  api.start.mockRejectedValue(new ApiFailure({
    code: 'invalid_argument',
    problem: { code: 'invalid_value', unknownCode: null, nativeCode: null, retryAfterMs: null },
    message: 'window_unavailable: the shared window is no longer available',
  } as ConstructorParameters<typeof ApiFailure>[0]));
  const view = await open();
  await act(async () => { fireEvent.click(view.getByDisplayValue('6824')); });
  await act(async () => { fireEvent.click(view.getAllByText('Share window').at(-1)!); });
  expect(api.start).toHaveBeenCalledExactlyOnceWith(device.id, 6824);
  expect(view.getByRole('alert').textContent)
    .toBe('This window was closed or cannot be shared. Click Refresh and choose again.');
});
