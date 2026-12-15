import { useSyncExternalStore } from 'react';

export const MODEL_PICKER_STYLES = ['list', 'slider'] as const;
export type ModelPickerStyle = (typeof MODEL_PICKER_STYLES)[number];

const STYLE_KEY = 'mixdog.desktop.model-picker-style.v1';
const CHANGE_EVENT = 'mixdog:model-picker-style-changed';
let fallbackStyle: ModelPickerStyle = 'list';

function isStyle(value: unknown): value is ModelPickerStyle {
  return MODEL_PICKER_STYLES.includes(value as ModelPickerStyle);
}

export function getModelPickerStyle(): ModelPickerStyle {
  try {
    const stored = window.localStorage.getItem(STYLE_KEY);
    if (isStyle(stored)) fallbackStyle = stored;
  } catch {
    // Desktop-local preferences degrade to the in-memory value.
  }
  return fallbackStyle;
}

export function setModelPickerStyle(style: ModelPickerStyle): boolean {
  fallbackStyle = style;
  let persisted = false;
  try {
    window.localStorage.setItem(STYLE_KEY, style);
    persisted = true;
  } catch {
    // The current renderer still applies the in-memory preference.
  }
  try {
    window.dispatchEvent(new window.Event(CHANGE_EVENT));
  } catch {
    // Non-browser imports keep the in-memory preference only.
  }
  return persisted;
}

export function subscribeModelPickerStyle(listener: () => void): () => void {
  const onChange = () => listener();
  window.addEventListener(CHANGE_EVENT, onChange);
  return () => window.removeEventListener(CHANGE_EVENT, onChange);
}

/** The panel the composer's model button opens, saved on this device. */
export function useModelPickerStyle(): ModelPickerStyle {
  return useSyncExternalStore<ModelPickerStyle>(subscribeModelPickerStyle, getModelPickerStyle, () => 'list');
}
