/** The widest the message box may get, in px; the default keeps the stylesheet's own column. */
export const CHAT_WIDTH_RANGE = { min: 600, max: 2400, step: 50 } as const;
export const DEFAULT_CHAT_WIDTH = 800;

const CHAT_WIDTH_KEY = 'mixdog.desktop.chat-width.v1';
const CHANGE_EVENT = 'mixdog:chat-width-changed';
const CHAT_COLUMN_PROPERTY = '--mx-chat-column';
/** The column spends a 24px pane inset on each side of the message box (desktop/12-transcript.css). */
const COLUMN_INSETS = 48;

let fallbackWidth: number = DEFAULT_CHAT_WIDTH;
// A choice the storage refused: it outranks the older stored value for the
// rest of this renderer's life, so the pick still applies.
let unsavedWidth: number | null = null;

function normalizeChatWidth(value: number): number {
  const { min, max, step } = CHAT_WIDTH_RANGE;
  return Math.min(max, Math.max(min, Math.round(value / step) * step));
}

export function getChatWidth(): number {
  if (unsavedWidth !== null) return unsavedWidth;
  try {
    const stored = window.localStorage.getItem(CHAT_WIDTH_KEY);
    const width = stored ? Number(stored) : Number.NaN;
    if (Number.isFinite(width)) fallbackWidth = normalizeChatWidth(width);
  } catch {
    // Desktop-local preferences degrade to the in-memory value.
  }
  return fallbackWidth;
}

export function setChatWidth(width: number): boolean {
  fallbackWidth = Number.isFinite(width) ? normalizeChatWidth(width) : DEFAULT_CHAT_WIDTH;
  let persisted = false;
  try {
    window.localStorage.setItem(CHAT_WIDTH_KEY, String(fallbackWidth));
    persisted = true;
  } catch {
    // The current renderer still applies the in-memory preference.
  }
  unsavedWidth = persisted ? null : fallbackWidth;
  try {
    window.dispatchEvent(new window.Event(CHANGE_EVENT));
  } catch {
    // Non-browser imports keep the in-memory preference only.
  }
  return persisted;
}

export function subscribeChatWidth(listener: () => void): () => void {
  const onChange = () => listener();
  window.addEventListener(CHANGE_EVENT, onChange);
  return () => window.removeEventListener(CHANGE_EVENT, onChange);
}

function applyChatWidth(): void {
  const width = getChatWidth();
  const style = document.documentElement.style;
  if (width === DEFAULT_CHAT_WIDTH) style.removeProperty(CHAT_COLUMN_PROPERTY);
  else style.setProperty(CHAT_COLUMN_PROPERTY, `${width + COLUMN_INSETS}px`);
}

/** Applies the stored width before the first paint and on every change. */
export function installChatWidth(): () => void {
  applyChatWidth();
  return subscribeChatWidth(applyChatWidth);
}
