import { useEffect, useState } from 'react';
import { t } from './i18n';
import { uiTimeUnit } from './ui-format';
import { useClock } from './use-clock';

const HOUR_MS = 3_600_000;
const HOUR_SECONDS = 3_600;

/** Remaining prompt-cache lifetime: `m:ss` under an hour, compact hours/minutes at or above it, '' once expired. */
export function formatCacheRemaining(remainingMs: number): string {
  if (!Number.isFinite(remainingMs) || remainingMs <= 0) return '';
  if (remainingMs < HOUR_MS) {
    const totalSeconds = Math.min(HOUR_SECONDS - 1, Math.ceil(remainingMs / 1_000));
    const minutes = Math.floor(totalSeconds / 60);
    const seconds = totalSeconds % 60;
    return `${minutes}:${String(seconds).padStart(2, '0')}`;
  }
  const totalMinutes = Math.floor(remainingMs / 60_000);
  const hours = Math.floor(totalMinutes / 60);
  const minutes = totalMinutes % 60;
  return minutes > 0 ? `${uiTimeUnit(hours, 'hour')} ${uiTimeUnit(minutes, 'minute')}` : uiTimeUnit(hours, 'hour');
}

/** The prompt cache's remaining lifetime as text, ticking each second; '' once expired, where it stops ticking. */
export function useCacheRemaining(expiresAt: number): string {
  const [state, setState] = useState(() => {
    const now = Date.now();
    return { expiresAt, expired: !Number.isFinite(expiresAt) || expiresAt <= now, floor: now };
  });
  if (state.expiresAt !== expiresAt) {
    const now = Date.now();
    setState({ expiresAt, expired: !Number.isFinite(expiresAt) || expiresAt <= now, floor: now });
  }
  const clock = useClock(!state.expired);
  const now = Math.max(clock, state.floor);
  const remaining = state.expired ? '' : formatCacheRemaining(expiresAt - now);
  useEffect(() => {
    if (!state.expired && !remaining) setState((prev) => (prev.expired ? prev : { ...prev, expired: true }));
  }, [state.expired, remaining]);
  return remaining;
}

/** Leaf prompt-cache countdown for one sidebar row: owns its `useClock`
 *  subscription so only this element re-renders each second, and stops
 *  ticking once expired. */
export function SessionRowCacheTimer({ expiresAt }: { expiresAt: number }) {
  const remaining = useCacheRemaining(expiresAt);
  if (!remaining) return null;
  return (
    // biome-ignore lint/a11y/useAriaPropsSupportedByRole: aria-label on <time> gives the countdown its explicit accessible name
    <time
      className="session-row-cache"
      aria-label={t('Prompt cache: {{remaining}} left', { remaining })}
      data-tooltip={t('Prompt cache time left')}
    >
      {remaining}
    </time>
  );
}
