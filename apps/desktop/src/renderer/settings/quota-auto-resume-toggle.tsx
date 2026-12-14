// Settings → Providers → Usage limits: whether a session stopped by an exhausted
// provider quota resumes by itself when the quota resets, and whether a reset
// starts the next usage window at once.
import { useRef, useState } from 'react';

import type { DesktopApi } from '../../shared/contract';
import { t } from '../i18n';
import { Group, ToggleRow } from './capability-controls';
import { writeDesktopStatus } from './desktop-status-cache';
import { useDesktopStatus } from './use-desktop-status';
import { desktopBridge } from './desktop-bridge';

const desktopApi = () => desktopBridge<Partial<DesktopApi>>();

type QuotaKey = 'quotaAutoResume' | 'quotaAutoStart';
const writers: { [K in QuotaKey]: (api: Partial<DesktopApi>) => ((enabled: boolean) => Promise<boolean>) | undefined } = {
  quotaAutoResume: (api) => api.setQuotaAutoResume,
  quotaAutoStart: (api) => api.setQuotaAutoStart,
};

function QuotaToggleRow({
  api,
  statusKey,
  enabled,
  title,
  description,
  failure,
}: {
  api: Partial<DesktopApi>;
  statusKey: QuotaKey;
  enabled: boolean;
  title: string;
  description?: string;
  failure: string;
}) {
  const latestWrite = useRef(0);
  const [failed, setFailed] = useState(false);
  return (
    <>
      <ToggleRow
        title={title}
        description={description}
        showDescription={description !== undefined}
        checked={enabled}
        optimistic={false}
        onChange={(next) => {
          const write = ++latestWrite.current;
          setFailed(false);
          // The choice shows while the write is in flight; a failed write leaves the confirmed value.
          const report = (saved: boolean | undefined) => {
            if (write === latestWrite.current) setFailed(saved !== next);
          };
          void writeDesktopStatus(api, statusKey, () => writers[statusKey](api)?.(next), next).then(report, () =>
            report(undefined)
          );
        }}
      />
      {failed && (
        <p className="settings-error" role="alert">
          {failure}
        </p>
      )}
    </>
  );
}

export function QuotaAutoResumeToggle({ managedByClient = false }: { managedByClient?: boolean } = {}) {
  const api = desktopApi();
  // Each row is hidden only while unknown; a late or failed first read is corrected by the next settings announcement.
  const resume = useDesktopStatus(api, 'quotaAutoResume');
  const start = useDesktopStatus(api, 'quotaAutoStart');
  const showResume = resume !== null && Boolean(api?.setQuotaAutoResume);
  // A host whose providers the connected PC manages starts no window itself: the PC's own setting does.
  const showStart = !managedByClient && start !== null && Boolean(api?.setQuotaAutoStart);
  if (!api || (!showResume && !showStart)) return null;
  return (
    <Group
      title={t('Usage limits')}
      description={t('Applies to subscription accounts with a known quota reset time.')}
    >
      {showResume && (
        <QuotaToggleRow
          api={api}
          statusKey="quotaAutoResume"
          enabled={resume}
          title={t('Resume automatically when the limit resets')}
          failure={t('Could not save the auto-resume setting. Try again.')}
        />
      )}
      {showStart && (
        <QuotaToggleRow
          api={api}
          statusKey="quotaAutoStart"
          enabled={start}
          title={t('Start the next usage window when a limit resets')}
          description={t(
            'Right after a reset, sends one tiny request per account so the new window’s timer starts. Uses a little quota. Off by default.'
          )}
          failure={t('Could not save the auto-start setting. Try again.')}
        />
      )}
    </Group>
  );
}
