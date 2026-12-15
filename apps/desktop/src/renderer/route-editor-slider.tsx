import { ChevronRight, Zap } from 'lucide-react';
import {
  type CSSProperties,
  type KeyboardEvent as ReactKeyboardEvent,
  type MutableRefObject,
  type PointerEvent as ReactPointerEvent,
  type RefObject,
  useRef,
  useState,
} from 'react';
import { formatAutoEffortLabel } from './auto-effort-store';
import { t } from './i18n';
import { ROUTE_SPEED_NAMES, type RouteSpeed } from './model-route-utils';
import { effortInkLevel, modelRouteDisplayParts } from './provider-display';
import { ROUTE_SHEET_ITEMS, type RouteSheetPane } from './route-editor-logic';
import {
  chooseRouteAutoEffort,
  chooseRouteEffort,
  moveRouteFocus,
  type RouteAutoEffort,
  routeSpeedClassName,
} from './route-editor-panes';
import type { Submenu, SubmenuItemProps } from './submenu';

interface RouteSliderStop {
  auto: boolean;
  value: string;
  /** The name the model chip gives this choice. */
  label: string;
  ink?: string;
}

/** The slider's choices in order: Auto first where the route offers it, then the model's levels. */
export function routeSliderStops({
  effortOptions,
  autoEffort,
  autoEffortOn,
  turnEffort,
}: {
  effortOptions: Array<{ value: string; label: string }>;
  autoEffort: RouteAutoEffort;
  autoEffortOn: boolean;
  turnEffort: string;
}): RouteSliderStop[] {
  const levels = effortOptions.map((option) => ({
    auto: false,
    value: option.value,
    label: modelRouteDisplayParts('', option.value, false, option.label).effort,
    ink: effortInkLevel(option.value),
  }));
  if (!levels.length || !autoEffort || autoEffort.unavailable) return levels;
  // Auto wears the level it resolved for the turn only while it is the effort in force.
  const resolved = autoEffortOn ? turnEffort : '';
  return [{ auto: true, value: 'auto', label: formatAutoEffortLabel(resolved), ink: effortInkLevel(resolved) }, ...levels];
}

const position = (index: number, count: number) => String(count > 1 ? index / (count - 1) : 0);

/** The slider style's head (RouteEditor `pickerStyle`): the speed bolt, the
 *  model button over the effort in force, and the effort slider. It stands in
 *  for the Model, Reasoning effort and Speed rows and opens their panes. */
export function RouteSliderHead({
  submenu,
  plainItem,
  rowButtons,
  sheet,
  triggerModel,
  effort,
  effortExplicit,
  turnEffort,
  effortLabel,
  effortOptions,
  autoEffort,
  autoEffortOn,
  speed,
  fastVisible,
  fastAvailable,
  ultrafastAvailable,
  tuningDisabled,
  onChangeEffort,
  onChangeAutoEffort,
  onChangeSpeed,
}: {
  submenu: Submenu<RouteSheetPane>;
  /** A sheet item without a pane (useSubmenu `item`). */
  plainItem: SubmenuItemProps;
  rowButtons: MutableRefObject<Partial<Record<RouteSheetPane, HTMLButtonElement | null>>>;
  sheet: RefObject<HTMLDivElement | null>;
  triggerModel: string;
  effort: string;
  effortExplicit: boolean;
  turnEffort: string;
  effortLabel: string;
  effortOptions: Array<{ value: string; label: string }>;
  autoEffort: RouteAutoEffort;
  autoEffortOn: boolean;
  speed: RouteSpeed;
  fastVisible: boolean;
  fastAvailable: boolean;
  ultrafastAvailable: boolean;
  tuningDisabled: boolean;
  onChangeEffort(value: string): void;
  onChangeAutoEffort(enabled: boolean): void;
  onChangeSpeed(speed: RouteSpeed): void;
}) {
  // The dragged stop by its value: the stops can change under a drag (Auto's availability is re-read on open).
  const [draftValue, setDraftValue] = useState<string | null>(null);
  const dragPointer = useRef<number | null>(null);
  const track = useRef<HTMLDivElement>(null);
  const stops = routeSliderStops({ effortOptions, autoEffort, autoEffortOn, turnEffort });
  const current = stops.findIndex((stop) => (autoEffortOn ? stop.auto : !stop.auto && stop.value === effort));
  const draftIndex = draftValue === null ? -1 : stops.findIndex((stop) => stop.value === draftValue);
  const draft = draftIndex >= 0 ? draftIndex : null;
  const setDraft = (index: number) => setDraftValue(stops[index]?.value ?? null);
  const shown = draft ?? current;
  const label =
    draft === null ? modelRouteDisplayParts('', autoEffortOn ? '' : effort, false, effortLabel).effort : stops[draft].label;
  const ink = draft === null ? effortInkLevel(autoEffortOn ? turnEffort : effort) : stops[draft].ink;
  const sliderDisabled = tuningDisabled || Boolean(autoEffort?.pending);
  const last = stops.length - 1;

  const commit = (index: number) => {
    const stop = stops[index];
    if (!stop) return;
    if (stop.auto) chooseRouteAutoEffort(autoEffort, onChangeAutoEffort);
    else chooseRouteEffort(stop.value, { effort, effortExplicit, autoEffort }, onChangeEffort);
  };
  const nearest = (clientX: number) => {
    const box = track.current?.getBoundingClientRect();
    if (!box) return Math.max(0, current);
    const ratio = (clientX - box.left - box.height / 2) / Math.max(1, box.width - box.height);
    return Math.round(Math.max(0, Math.min(1, ratio)) * last);
  };
  const endDrag = () => {
    dragPointer.current = null;
    setDraftValue(null);
  };
  const roveKeyDown = (event: ReactKeyboardEvent<HTMLElement>) => moveRouteFocus(event, sheet.current, ROUTE_SHEET_ITEMS);

  const speedOn = speed !== 'standard';
  const speedDisabled = tuningDisabled || (!fastAvailable && !speedOn);
  const speedOpener = submenu.trigger('speed', speedDisabled);
  const bolt = (
    <Zap size={16} className={routeSpeedClassName(speed)} fill={speedOn ? 'currentColor' : 'none'} aria-hidden="true" />
  );
  // With Ultrafast on offer the bolt opens the speed pane; otherwise it is the Fast switch.
  const speedButton = ultrafastAvailable ? (
    <button
      ref={(node) => {
        rowButtons.current.speed = node;
      }}
      type="button"
      className="route-slider-item route-slider-speed"
      role="menuitem"
      aria-label={`${t('Speed')}, ${ROUTE_SPEED_NAMES[speed]}`}
      data-tooltip={t('Speed')}
      data-tooltip-side="top"
      disabled={speedDisabled}
      {...speedOpener}
      onKeyDown={(event) => {
        if (roveKeyDown(event)) return;
        speedOpener.onKeyDown(event);
      }}
    >
      {bolt}
    </button>
  ) : (
    <button
      type="button"
      className="route-slider-item route-slider-speed"
      role="menuitemcheckbox"
      aria-label={t('Speed')}
      aria-checked={speedOn}
      data-tooltip={t('Speed')}
      data-tooltip-side="top"
      disabled={speedDisabled}
      {...plainItem}
      onClick={() => onChangeSpeed(speedOn ? 'standard' : 'fast')}
      onKeyDown={roveKeyDown}
    >
      {bolt}
    </button>
  );
  const modelOpener = submenu.trigger('model');

  return (
    <>
      <div className="route-slider-head" data-speed={fastVisible ? speed : undefined}>
        {fastVisible && speedButton}
        <button
          ref={(node) => {
            rowButtons.current.model = node;
          }}
          type="button"
          className="route-slider-item route-slider-model"
          role="menuitem"
          aria-label={`${t('Choose model')}, ${triggerModel}`}
          {...modelOpener}
          onKeyDown={(event) => {
            if (roveKeyDown(event)) return;
            modelOpener.onKeyDown(event);
          }}
        >
          {stops.length > 0 && (
            <span className="route-slider-level model-route-label-effort" data-effort-level={ink}>
              {label || t('Reasoning effort')}
            </span>
          )}
          <span className="route-slider-model-name">
            <span>{triggerModel}</span>
            <ChevronRight size={12} aria-hidden="true" />
          </span>
        </button>
      </div>
      {stops.length > 0 && (
        <div
          ref={track}
          className="route-slider-item route-slider"
          role="slider"
          tabIndex={sliderDisabled ? -1 : 0}
          aria-label={t('Reasoning effort')}
          aria-orientation="horizontal"
          aria-valuemin={0}
          aria-valuemax={last}
          aria-valuenow={Math.max(0, shown)}
          aria-valuetext={label || undefined}
          aria-disabled={sliderDisabled || undefined}
          style={{ '--route-slider-p': position(Math.max(0, shown), stops.length) } as CSSProperties}
          {...plainItem}
          onPointerDown={(event: ReactPointerEvent<HTMLDivElement>) => {
            if (sliderDisabled || event.button !== 0) return;
            event.preventDefault();
            event.currentTarget.focus({ preventScroll: true });
            event.currentTarget.setPointerCapture(event.pointerId);
            dragPointer.current = event.pointerId;
            setDraft(nearest(event.clientX));
          }}
          onPointerMove={(event: ReactPointerEvent<HTMLDivElement>) => {
            plainItem.onPointerMove(event);
            if (dragPointer.current === event.pointerId) setDraft(nearest(event.clientX));
          }}
          onPointerUp={(event: ReactPointerEvent<HTMLDivElement>) => {
            if (dragPointer.current !== event.pointerId) return;
            const index = nearest(event.clientX);
            endDrag();
            if (!sliderDisabled) commit(index);
          }}
          onPointerCancel={endDrag}
          onKeyDown={(event) => {
            const keyed: Partial<Record<string, number>> = {
              ArrowLeft: current - 1,
              ArrowRight: current + 1,
              Home: 0,
              End: last,
            };
            const next = keyed[event.key];
            if (next === undefined) {
              roveKeyDown(event);
              return;
            }
            event.preventDefault();
            event.stopPropagation();
            const index = Math.max(0, Math.min(last, next));
            if (!sliderDisabled && index !== current) commit(index);
          }}
        >
          {shown >= 0 && <span className="route-slider-fill model-route-label-effort" data-effort-level={ink} />}
          {stops.map((stop, index) => (
            <span
              key={stop.value}
              className="route-slider-dot"
              title={stop.label}
              data-on={index < shown ? '' : undefined}
              style={{ '--route-slider-at': position(index, stops.length) } as CSSProperties}
            />
          ))}
          {shown >= 0 && <span className="route-slider-thumb" />}
        </div>
      )}
    </>
  );
}
