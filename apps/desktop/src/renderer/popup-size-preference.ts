/** How large the page dialogs (Settings, Usage, Context) open, as a percentage of their stylesheet size. */
export const POPUP_SIZE_RANGE = { min: 100, max: 200, step: 10 } as const;
export const DEFAULT_POPUP_SIZE = 100;

const POPUP_SIZE_KEY = 'mixdog.desktop.popup-size.v1';
const CHANGE_EVENT = 'mixdog:popup-size-changed';
const POPUP_SCALE_PROPERTY = '--mx-popup-scale';

let fallbackSize: number = DEFAULT_POPUP_SIZE;
// A choice the storage refused: it outranks the older stored value for the
// rest of this renderer's life, so the pick still applies.
let unsavedSize: number | null = null;

function normalizePopupSize(value: number): number {
  const { min, max, step } = POPUP_SIZE_RANGE;
  return Math.min(max, Math.max(min, Math.round(value / step) * step));
}

export function getPopupSize(): number {
  if (unsavedSize !== null) return unsavedSize;
  try {
    const stored = window.localStorage.getItem(POPUP_SIZE_KEY);
    const size = stored ? Number(stored) : Number.NaN;
    if (Number.isFinite(size)) fallbackSize = normalizePopupSize(size);
  } catch {
    // Desktop-local preferences degrade to the in-memory value.
  }
  return fallbackSize;
}

export function setPopupSize(size: number): boolean {
  fallbackSize = Number.isFinite(size) ? normalizePopupSize(size) : DEFAULT_POPUP_SIZE;
  let persisted = false;
  try {
    window.localStorage.setItem(POPUP_SIZE_KEY, String(fallbackSize));
    persisted = true;
  } catch {
    // The current renderer still applies the in-memory preference.
  }
  unsavedSize = persisted ? null : fallbackSize;
  try {
    window.dispatchEvent(new window.Event(CHANGE_EVENT));
  } catch {
    // Non-browser imports keep the in-memory preference only.
  }
  return persisted;
}

export function subscribePopupSize(listener: () => void): () => void {
  const onChange = () => listener();
  window.addEventListener(CHANGE_EVENT, onChange);
  return () => window.removeEventListener(CHANGE_EVENT, onChange);
}

function applyPopupSize(): void {
  const size = getPopupSize();
  const style = document.documentElement.style;
  if (size === DEFAULT_POPUP_SIZE) style.removeProperty(POPUP_SCALE_PROPERTY);
  else style.setProperty(POPUP_SCALE_PROPERTY, String(size / 100));
}

/** Applies the stored size before the first paint and on every change. */
export function installPopupSize(): () => void {
  applyPopupSize();
  return subscribePopupSize(applyPopupSize);
}
