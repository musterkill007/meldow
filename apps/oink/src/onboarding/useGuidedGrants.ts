import { useEffect, useRef, useState } from 'react';
import { canGrant } from '../permissions/PermissionControl';
import type { PermissionId } from '../settings/prefs';
import type { PermState } from '../settings/SettingsPage';
import type { useGrant } from '../settings/useGrant';

/** macOS asks for these in an alert. The others are given in System Settings. */
const ALERTS: ReadonlySet<PermissionId> = new Set<PermissionId>(['network', 'audio']);
/** An alert takes the focus. Meldow in front for this long means that it is
 * answered or never came, whether or not the answer is known. */
const UNANSWERED_SECONDS = 8;

interface Step {
  id: PermissionId;
  /** Answered in an alert, where a refusal is an answer as well. */
  alert: boolean;
  /** The next missing permission follows. */
  chain: boolean;
}

/** Leads through the missing permissions in the given order after one click.
 * The backend shows the way in System Settings and reports each grant. It comes
 * back to the front unless the next request arrives at once, so move on without
 * a pause. */
export function useGuidedGrants(order: readonly PermissionId[], perms: Record<PermissionId, PermState>, grant: ReturnType<typeof useGrant>) {
  const [step, setStep] = useState<Step | null>(null);
  const [started, setStarted] = useState(false);
  const latest = useRef({ order, perms, grant });
  latest.current = { order, perms, grant };

  const begin = (id: PermissionId, chain: boolean) => {
    const { perms, grant } = latest.current;
    setStep({ id, chain, alert: ALERTS.has(id) && perms[id] !== 'denied' && !grant.requested.has(id) });
    void grant.grant(id);
  };
  const leave = (from: Step) => {
    const { order, perms } = latest.current;
    const next = from.chain && order.slice(order.indexOf(from.id) + 1).find(id => canGrant(id, perms[id]));
    if (next) begin(next, true);
    else setStep(null);
  };
  const leaveRef = useRef(leave);
  leaveRef.current = leave;

  const state = step && perms[step.id];
  useEffect(() => {
    if (step && state && (!canGrant(step.id, state) || (step.alert && state === 'denied'))) leaveRef.current(step);
  }, [step, state]);
  useEffect(() => {
    if (!step?.alert) return;
    let seconds = 0;
    const timer = window.setInterval(() => {
      seconds = document.hasFocus() ? seconds + 1 : 0;
      if (seconds >= UNANSWERED_SECONDS) leaveRef.current(step);
    }, 1000);
    return () => window.clearInterval(timer);
  }, [step]);

  return {
    /** The permission the person is dealing with. */
    step,
    started,
    /** Whether a click on the main button has something to do. */
    available: order.some(id => canGrant(id, perms[id])),
    /** Starts at the first missing permission, or shows the current one again. */
    start: () => {
      const id = step?.id ?? order.find(id => canGrant(id, perms[id]));
      if (!id) return;
      setStarted(true);
      begin(id, true);
    },
    /** One permission by its own button. A running sequence goes on from there. */
    single: (id: PermissionId) => begin(id, step?.chain ?? false),
  };
}
