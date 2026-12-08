import { useCallback, useRef, useState } from 'react';

/** How a click changes the multi-selection: Ctrl/Cmd toggles the clicked row,
 *  Shift takes every row from the last clicked one to it. */
export type RowSelectMode = 'toggle' | 'range';

/** The multi-selection gesture of a row click; none for a plain click. */
export function rowSelectMode(event: {
  ctrlKey: boolean;
  metaKey: boolean;
  shiftKey: boolean;
}): RowSelectMode | undefined {
  if (event.shiftKey) return 'range';
  return event.ctrlKey || event.metaKey ? 'toggle' : undefined;
}

const NO_SELECTION: ReadonlySet<string> = new Set();

/** The sessions picked with Ctrl/Shift+click, for one menu action over all of
 *  them. `rowOrder` is every listed session top to bottom, refilled by each
 *  render: a range also covers the rows a long list has not mounted. */
export function useSessionMultiSelect() {
  const [selectedIds, setSelectedIds] = useState(NO_SELECTION);
  const anchorId = useRef('');
  const rowOrder = useRef<readonly string[]>([]);
  const select = useCallback((sessionId: string, mode: RowSelectMode) => {
    if (mode === 'range') {
      const order = rowOrder.current;
      const from = order.indexOf(anchorId.current);
      const to = order.indexOf(sessionId);
      if (from >= 0 && to >= 0) {
        setSelectedIds(new Set(order.slice(Math.min(from, to), Math.max(from, to) + 1)));
        return;
      }
    }
    // A range with no listed row to start from begins at the clicked one.
    anchorId.current = sessionId;
    setSelectedIds((current) => {
      if (mode === 'range') return new Set([sessionId]);
      const next = new Set(current);
      if (!next.delete(sessionId)) next.add(sessionId);
      return next;
    });
  }, []);
  const clear = useCallback(() => setSelectedIds(NO_SELECTION), []);
  /** A plain click on a row: the selection ends and the next range starts there. */
  const restart = useCallback((sessionId: string) => {
    anchorId.current = sessionId;
    setSelectedIds(NO_SELECTION);
  }, []);
  /** The listed selection a row is part of, top to bottom; none unless it
   *  holds that row and at least one other. */
  const selectionOf = (sessionId: string): string[] => {
    if (!selectedIds.has(sessionId)) return [];
    const ids = rowOrder.current.filter((id) => selectedIds.has(id));
    return ids.length > 1 ? ids : [];
  };
  return { selectedIds, rowOrder, select, clear, restart, selectionOf };
}
