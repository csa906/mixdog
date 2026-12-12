import { ChevronDown, ChevronUp } from 'lucide-react';
import { type KeyboardEvent as ReactKeyboardEvent, useState } from 'react';

import { t } from '../i18n';
import { OpenSelect } from '../OpenSelect';
import { record } from '../record-utils';
import { CompactSwitch } from './capability-controls';
import { capabilityBlockedRemotely } from './remote-capability-guard';
import {
  ExtensionAction,
  ExtensionItemList,
  ExtensionItemRow,
  ExtensionNote,
  ExtensionSection,
} from './extension-detail';

export const KEYLESS_ENGINE_IDS = ['parallel', 'keenable', 'exa', 'duckduckgo', 'firecrawl', 'tavily'] as const;
export type KeylessSearchEngineId = (typeof KEYLESS_ENGINE_IDS)[number];
export type KeylessSearchMode = 'fallback' | 'first';

/** Engines that take an API key; Tavily searches only with one. */
const KEY_ENGINE_IDS = new Set<KeylessSearchEngineId>(['parallel', 'keenable', 'exa', 'firecrawl', 'tavily']);
const KEY_REQUIRED_ENGINE_IDS = new Set<KeylessSearchEngineId>(['tavily']);
const MAX_API_KEY = 4_096;

export interface KeylessSearchEngine {
  id: KeylessSearchEngineId;
  enabled: boolean;
  /** Answered by the core, never stored or sent back. */
  keySaved: boolean;
}

export interface KeylessSearchSettings {
  enabled: boolean;
  mode: KeylessSearchMode;
  engines: KeylessSearchEngine[];
}

export const KEYLESS_ENGINE_LABELS: Record<KeylessSearchEngineId, string> = {
  parallel: 'Parallel',
  keenable: 'Keenable',
  exa: 'Exa',
  duckduckgo: 'DuckDuckGo',
  firecrawl: 'Firecrawl',
  tavily: 'Tavily',
};

const KNOWN_ENGINE_ID = new Set<string>(KEYLESS_ENGINE_IDS);

export function normalizeKeylessSearch(value: unknown): KeylessSearchSettings {
  const stored = record(value);
  const enabled = typeof stored.enabled === 'boolean' ? stored.enabled : true;
  const mode: KeylessSearchMode = stored.mode === 'first' ? 'first' : 'fallback';
  const engines: KeylessSearchEngine[] = [];
  const seen = new Set<KeylessSearchEngineId>();
  if (Array.isArray(stored.engines)) {
    for (const entry of stored.engines) {
      const item = record(entry);
      const id =
        typeof item.id === 'string' && KNOWN_ENGINE_ID.has(item.id) ? (item.id as KeylessSearchEngineId) : null;
      if (!id || seen.has(id)) continue;
      seen.add(id);
      engines.push({
        id,
        enabled: typeof item.enabled === 'boolean' ? item.enabled : true,
        keySaved: KEY_ENGINE_IDS.has(id) && item.keySaved === true,
      });
    }
  }
  for (const id of KEYLESS_ENGINE_IDS) {
    if (!seen.has(id)) engines.push({ id, enabled: true, keySaved: false });
  }
  return { enabled, mode, engines };
}

/** The setting as `setKeylessSearch` stores it: no key state. */
export function storedKeylessSearch(settings: KeylessSearchSettings) {
  return { ...settings, engines: settings.engines.map(({ id, enabled }) => ({ id, enabled })) };
}

export type KeylessSearchUpdater = (current: KeylessSearchSettings) => KeylessSearchSettings | null;

/** An engine's key field: the typed key is sent once and cleared, a saved key is only ever reported as saved. */
function EngineKeyControl({
  name,
  keySaved,
  disabled,
  onSave,
}: {
  name: string;
  keySaved: boolean;
  disabled: boolean;
  onSave(apiKey: string): void;
}) {
  const [apiKey, setApiKey] = useState('');
  const typed = apiKey.trim();
  const save = () => {
    if (disabled || !typed) return;
    setApiKey('');
    onSave(typed);
  };
  const onEnter = (event: ReactKeyboardEvent<HTMLInputElement>) => {
    if (event.key !== 'Enter' || event.nativeEvent.isComposing) return;
    event.preventDefault();
    save();
  };
  return (
    <span className="settings-provider-secret">
      <input
        type="password"
        aria-label={t('{{name}} API key', { name })}
        value={apiKey}
        maxLength={MAX_API_KEY}
        autoComplete="off"
        placeholder={keySaved ? t('A key is saved') : t('API key')}
        disabled={disabled}
        onChange={(event) => setApiKey(event.currentTarget.value)}
        onKeyDown={onEnter}
      />
      <button
        type="button"
        aria-label={t('Save {{name}} API key', { name })}
        disabled={disabled || !typed}
        onClick={save}
      >
        {t('Save')}
      </button>
      {keySaved ? (
        <button
          type="button"
          aria-label={t('Forget {{name}} API key', { name })}
          disabled={disabled}
          onClick={() => {
            setApiKey('');
            onSave('');
          }}
        >
          {t('Forget key')}
        </button>
      ) : null}
    </span>
  );
}

export function KeylessSearchSettingsSection({
  settings,
  disabled,
  onChange,
  onSaveKey,
}: {
  settings: KeylessSearchSettings;
  disabled: boolean;
  onChange(update: KeylessSearchUpdater): void;
  onSaveKey(engine: KeylessSearchEngineId, apiKey: string): void;
}) {
  const modeTitle = t('Search mode');
  const fallbackDescription = t("Used when the model's search fails.");
  const firstDescription = t('Faster, link list without a summarized answer.');
  const enabledCount = settings.engines.filter((engine) => engine.enabled).length;
  const keysHere = !capabilityBlockedRemotely('setKeylessSearchKey');

  const setMode = (nextMode: string) => {
    const mode: KeylessSearchMode = nextMode === 'first' ? 'first' : 'fallback';
    onChange((current) => ({ ...current, mode }));
  };

  const toggleEngine = (id: KeylessSearchEngineId, enabled: boolean) => {
    onChange((current) => ({
      ...current,
      engines: current.engines.map((engine) => (engine.id === id ? { ...engine, enabled } : engine)),
    }));
  };

  const moveEngine = (id: KeylessSearchEngineId, delta: -1 | 1) => {
    onChange((current) => {
      const index = current.engines.findIndex((engine) => engine.id === id);
      const target = index + delta;
      if (index < 0 || target < 0 || target >= current.engines.length) return null;
      const engines = [...current.engines];
      const [moved] = engines.splice(index, 1);
      engines.splice(target, 0, moved);
      return { ...current, engines };
    });
  };

  return (
    <>
      <ExtensionSection title={t('Settings')}>
        <ExtensionItemList>
          <ExtensionItemRow
            title={modeTitle}
            description={settings.mode === 'first' ? firstDescription : fallbackDescription}
            control={
              <OpenSelect
                className="extensions-select"
                ariaLabel={modeTitle}
                value={settings.mode}
                disabled={disabled}
                options={[
                  { value: 'fallback', label: t('Fallback only'), description: fallbackDescription },
                  { value: 'first', label: t('Keyless first'), description: firstDescription },
                ]}
                onChange={setMode}
              />
            }
          />
        </ExtensionItemList>
      </ExtensionSection>
      <ExtensionSection title={t('Engines')} count={enabledCount} description={t('Tried in order from top to bottom.')}>
        <ExtensionItemList>
          {settings.engines.map((engine, index) => {
            const name = KEYLESS_ENGINE_LABELS[engine.id];
            const takesKey = KEY_ENGINE_IDS.has(engine.id);
            return (
              <ExtensionItemRow
                key={engine.id}
                title={name}
                status={engine.keySaved ? t('Key saved') : undefined}
                tone={engine.keySaved ? 'ok' : 'muted'}
                description={
                  !takesKey
                    ? undefined
                    : KEY_REQUIRED_ENGINE_IDS.has(engine.id)
                      ? t('Searches only once an API key is saved.')
                      : t('API key optional. Without one, it searches without a key.')
                }
                dataAttributes={{ 'data-keyless-engine': engine.id }}
                control={
                  <>
                    {takesKey && keysHere ? (
                      <EngineKeyControl
                        name={name}
                        keySaved={engine.keySaved}
                        disabled={disabled}
                        onSave={(apiKey) => onSaveKey(engine.id, apiKey)}
                      />
                    ) : null}
                    <ExtensionAction
                      ariaLabel={t('Move {{name}} up', { name })}
                      tooltip={t('Move up')}
                      disabled={disabled || index === 0}
                      onClick={() => moveEngine(engine.id, -1)}
                    >
                      <ChevronUp size={14} aria-hidden="true" />
                    </ExtensionAction>
                    <ExtensionAction
                      ariaLabel={t('Move {{name}} down', { name })}
                      tooltip={t('Move down')}
                      disabled={disabled || index === settings.engines.length - 1}
                      onClick={() => moveEngine(engine.id, 1)}
                    >
                      <ChevronDown size={14} aria-hidden="true" />
                    </ExtensionAction>
                    <CompactSwitch
                      label={name}
                      checked={engine.enabled}
                      optimistic={false}
                      disabled={disabled}
                      onChange={(checked) => toggleEngine(engine.id, checked)}
                    />
                  </>
                }
              />
            );
          })}
        </ExtensionItemList>
        <ExtensionNote>{t('Search queries are sent to the enabled search services.')}</ExtensionNote>
        <ExtensionNote>{t('API keys stay in the OS secret store.')}</ExtensionNote>
        {keysHere ? null : (
          <ExtensionNote>
            {t('Set API keys in the desktop app on the host computer or in an SSH server window.')}
          </ExtensionNote>
        )}
      </ExtensionSection>
    </>
  );
}
