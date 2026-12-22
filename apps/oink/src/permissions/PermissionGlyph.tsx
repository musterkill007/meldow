import { Icon } from 'oink-ui';
import type { PermissionId } from '../settings/prefs';

const paths: Record<PermissionId | 'microphone', string> = {
  accessibility: 'M4 7h12M10 7v5m-3.5 5 3.5-5 3.5 5M12 3.8a2 2 0 1 1-4 0 2 2 0 1 1 4 0Z',
  input: 'M3 5h14a1 1 0 0 1 1 1v8a1 1 0 0 1-1 1H3a1 1 0 0 1-1-1V6a1 1 0 0 1 1-1ZM5 8h.5m2.5 0h.5m2.5 0h.5m2.5 0h.5M7 12h6',
  network: 'M2 7q8-7 16 0M5 10q5-4.5 10 0M8 13q2-1.8 4 0M10 16v.3',
  files: 'M2 6a2 2 0 0 1 2-2h4l2 2h6a2 2 0 0 1 2 2v6a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2ZM2 8.5h16',
  microphone: 'M7 5a3 3 0 0 1 6 0v4a3 3 0 0 1-6 0ZM4 9a6 6 0 0 0 12 0M10 15v2.5M7 17.5h6',
  audio: 'M3 8v4M6.5 5v10M10 2v16M13.5 6v8M17 8v4',
  screen: 'M3 4h14a1 1 0 0 1 1 1v8a1 1 0 0 1-1 1H3a1 1 0 0 1-1-1V5a1 1 0 0 1 1-1ZM7 17h6M10 14v3',
};

export function PermissionGlyph({ id }: { id: keyof typeof paths }) {
  return <Icon><path d={paths[id]}/></Icon>;
}
