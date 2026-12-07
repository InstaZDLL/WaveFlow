import {
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type FocusEvent as ReactFocusEvent,
  type KeyboardEvent as ReactKeyboardEvent,
  type PointerEvent as ReactPointerEvent,
  type RefObject,
} from "react";
import { createPortal } from "react-dom";
import { useTranslation } from "react-i18next";
import { Volume1, Volume2, VolumeX } from "lucide-react";
import { usePlayer } from "../../hooks/usePlayer";
import { useModalA11y } from "../../hooks/useModalA11y";
import { leftAligned } from "../../lib/direction";

/** Scroll-wheel step in percent, matched to the keyboard arrow step
 *  below so wheel + keyboard feel identical. */
const WHEEL_STEP = 5;

/** Narrowest the inline slider may get. Below it the control folds into
 *  its button, which opens the slider in a popover (#1182): a slider
 *  squeezed to a few pixels can still be dragged, but not to a level. */
const MIN_SLIDER_PX = 72;

/** Room the inline control needs past its threshold before it unfolds
 *  again, so a row resting at the threshold does not flicker between the
 *  two forms on a rounding. */
const UNFOLD_MARGIN_PX = 4;

/** Room kept between the button and the popover, and around the window. */
const POPOVER_GAP_PX = 8;
const POPOVER_EDGE_PX = 8;

/** The speaker, its waves following the level. */
function VolumeIcon({ volume }: { volume: number }) {
  if (volume === 0) return <VolumeX size={20} />;
  return volume < 50 ? <Volume1 size={20} /> : <Volume2 size={20} />;
}

/**
 * Width a flex row leaves `el`: the row's content box, less every other
 * child's box and every child's margins and gaps (`el`'s own included).
 * It does not depend on what `el` holds, so the control can read it in
 * either form and get the same answer. The row's other children keep
 * their own width, as the player bar's buttons do.
 */
function roomInRow(el: HTMLElement): number | null {
  const row = el.parentElement;
  if (!row) return null;
  const rowStyle = getComputedStyle(row);
  let room =
    row.clientWidth -
    parseFloat(rowStyle.paddingLeft) -
    parseFloat(rowStyle.paddingRight);
  let laidOut = 0;
  for (const child of Array.from(row.children)) {
    if (!(child instanceof HTMLElement)) continue;
    const style = getComputedStyle(child);
    if (style.display === "none") continue;
    if (style.position === "absolute" || style.position === "fixed") continue;
    laidOut += 1;
    room -= parseFloat(style.marginLeft) + parseFloat(style.marginRight);
    if (child !== el) room -= child.offsetWidth;
  }
  room -= (parseFloat(rowStyle.columnGap) || 0) * Math.max(0, laidOut - 1);
  return room;
}

/**
 * Scroll-wheel volume on `ref`. React 17+ attaches `wheel` listeners
 * as passive at the root, so an `onWheel={...}` JSX handler can't
 * `preventDefault` to suppress the page scroll behind the player
 * bar. Bind directly with `{ passive: false }` instead.
 */
function useWheelVolume(ref: RefObject<HTMLElement | null>) {
  const { volume, setVolume } = usePlayer();
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const handler = (e: WheelEvent) => {
      // Ignore horizontal-only scrolls (trackpad swipes deliver
      // `deltaY === 0` with non-zero `deltaX`) — without this guard
      // the `< 0 ? up : down` ternary would treat them as a
      // volume-down tick.
      if (e.deltaY === 0) return;
      e.preventDefault();
      // Negative deltaY = wheel up = volume up. The `setVolume`
      // setter in `PlayerContext` clamps to [0, 100].
      setVolume(volume + (e.deltaY < 0 ? WHEEL_STEP : -WHEEL_STEP));
    };
    el.addEventListener("wheel", handler, { passive: false });
    return () => el.removeEventListener("wheel", handler);
  }, [ref, volume, setVolume]);
}

/** The mute toggle, its icon following the level. `tourTarget` marks it
 *  as the volume step of the player bar's tour. */
function MuteButton({ tourTarget = false }: { tourTarget?: boolean }) {
  const { t } = useTranslation();
  const { volume, toggleMute } = usePlayer();
  return (
    <button
      type="button"
      onClick={toggleMute}
      data-tour={tourTarget ? "volume" : undefined}
      aria-label={
        volume === 0 ? t("player.volume.unmute") : t("player.volume.mute")
      }
      className="shrink-0 text-zinc-400 hover:text-zinc-800 dark:hover:text-white transition-colors"
    >
      <VolumeIcon volume={volume} />
    </button>
  );
}

interface VolumeSliderProps {
  sliderRef?: RefObject<HTMLDivElement | null>;
  className: string;
}

/** The level as a horizontal track: dragged, clicked, or moved with the
 *  arrows (5 %), Home (0) and End (100) once focused. */
function VolumeSlider({ sliderRef, className }: VolumeSliderProps) {
  const { t } = useTranslation();
  const { volume, setVolume } = usePlayer();
  const trackRef = useRef<HTMLDivElement>(null);

  const updateFromClientX = (clientX: number) => {
    const track = trackRef.current;
    if (!track) return;
    const rect = track.getBoundingClientRect();
    if (rect.width === 0) return;
    const ratio = (clientX - rect.left) / rect.width;
    setVolume(ratio * 100);
  };

  const handlePointerDown = (e: ReactPointerEvent<HTMLDivElement>) => {
    // Stop the browser from interpreting the gesture as a text /
    // image drag — when that happens the pointer-event stream gets
    // hijacked, the cursor flips to "no-drop", and the slider stops
    // tracking the mouse. `preventDefault` on pointerdown reliably
    // suppresses that fallback path inside Tauri's WebView.
    e.preventDefault();
    e.currentTarget.setPointerCapture(e.pointerId);
    updateFromClientX(e.clientX);
  };

  const handlePointerMove = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (!e.currentTarget.hasPointerCapture(e.pointerId)) return;
    updateFromClientX(e.clientX);
  };

  const handlePointerUp = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (e.currentTarget.hasPointerCapture(e.pointerId)) {
      e.currentTarget.releasePointerCapture(e.pointerId);
    }
  };

  const handleKeyDown = (e: ReactKeyboardEvent<HTMLDivElement>) => {
    switch (e.key) {
      case "ArrowLeft":
      case "ArrowDown":
        e.preventDefault();
        setVolume(volume - 5);
        break;
      case "ArrowRight":
      case "ArrowUp":
        e.preventDefault();
        setVolume(volume + 5);
        break;
      case "Home":
        e.preventDefault();
        setVolume(0);
        break;
      case "End":
        e.preventDefault();
        setVolume(100);
        break;
    }
  };

  return (
    <div
      ref={(el) => {
        trackRef.current = el;
        if (sliderRef) sliderRef.current = el;
      }}
      role="slider"
      tabIndex={0}
      aria-label={t("player.volume.label")}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={volume}
      onPointerDown={handlePointerDown}
      onPointerMove={handlePointerMove}
      onPointerUp={handlePointerUp}
      onPointerCancel={handlePointerUp}
      onDragStart={(e) => e.preventDefault()}
      onKeyDown={handleKeyDown}
      // Physical, like the progress bar: the level fills from the left
      // in every language, where the pointer maths measures it.
      dir="ltr"
      className={`${className} flex items-center h-6 cursor-pointer touch-none select-none group focus:outline-none focus-visible:ring-2 focus-visible:ring-emerald-500 rounded-full`}
    >
      <div className="relative w-full h-1.5 rounded-full bg-zinc-200 dark:bg-zinc-700">
        <div
          className="h-full bg-emerald-500 rounded-full"
          style={{ width: `${volume}%` }}
        />
        <div
          className="absolute top-1/2 w-3 h-3 bg-white rounded-full shadow border border-zinc-200 -translate-y-1/2 -translate-x-1/2 opacity-0 reveal:opacity-100 transition-opacity"
          style={{ left: `${volume}%` }}
        />
      </div>
    </div>
  );
}

function VolumePercent() {
  const { volume } = usePlayer();
  return (
    <span className="shrink-0 text-xs text-zinc-400 tabular-nums w-10 text-right">
      {volume}%
    </span>
  );
}

/**
 * Volume for the player bar and the immersive view: the mute button, the
 * slider and the level, in a row that shrinks with the room its parent
 * row leaves it. Where that room would leave the slider under
 * `MIN_SLIDER_PX` — a narrow window, a skin whose bar is inset, a bar
 * with every optional button pinned — the row folds into the button
 * alone, and the button opens the same three in a popover.
 *
 * The scroll wheel sets the level over the row, the folded button and
 * the popover alike.
 */
export function VolumeControl() {
  const { t } = useTranslation();
  const { volume } = usePlayer();
  const hostRef = useRef<HTMLDivElement>(null);
  // The folded button, as state rather than a ref: the popover is
  // placed against it, and reads it while rendering.
  const [trigger, setTrigger] = useState<HTMLButtonElement | null>(null);
  const [folded, setFolded] = useState(false);
  const [open, setOpen] = useState(false);
  // What the row holds besides the slider (the button, the level, the
  // gaps), as last measured unfolded: the threshold is that plus the
  // narrowest slider. Measured rather than assumed, so a skin that pads
  // the button moves the threshold with it.
  const fixedPartsRef = useRef(76);
  const foldedRef = useRef(false);
  const inlineSliderRef = useRef<HTMLDivElement>(null);
  // Whether the focus was in the control (the row, or the popover) when
  // it changed form. The control it was on is gone with the old form, so
  // it is handed to the new one's: the inline slider, or the button.
  const refocusRef = useRef(false);
  // Names this control's popover among every `VolumeControl`'s: the
  // player bar's stays mounted under the immersive view, whose own
  // control can have its popover open, and only this one's says the
  // focus is in this control.
  const popoverId = useId();

  useWheelVolume(hostRef);

  useLayoutEffect(() => {
    const host = hostRef.current;
    const row = host?.parentElement;
    if (!host || !row) return;

    const measure = () => {
      if (!foldedRef.current) {
        const style = getComputedStyle(host);
        const gap = parseFloat(style.columnGap) || 0;
        let fixed = 0;
        let parts = 0;
        for (const child of Array.from(host.children)) {
          if (!(child instanceof HTMLElement)) continue;
          parts += 1;
          if (child.getAttribute("role") !== "slider") {
            fixed += child.offsetWidth;
          }
        }
        if (parts > 0) fixedPartsRef.current = fixed + gap * (parts - 1);
      }
      const room = roomInRow(host);
      if (room == null) return;
      const threshold = fixedPartsRef.current + MIN_SLIDER_PX;
      const next = foldedRef.current
        ? room < threshold + UNFOLD_MARGIN_PX
        : room < threshold;
      if (next !== foldedRef.current) {
        const focused = document.activeElement;
        refocusRef.current =
          focused != null &&
          (host.contains(focused) ||
            focused.closest(`[data-volume-popover="${popoverId}"]`) != null);
        foldedRef.current = next;
        setFolded(next);
        // Unfolded under an open popover (the window widened): the
        // slider is back in the row, the popover has nothing left to
        // offer, and must not come back open at the next fold.
        if (!next) setOpen(false);
      }
    };

    // The row and every child of it: a button pinned, unpinned or
    // resized changes the room as much as the window does.
    const resizes = new ResizeObserver(measure);
    const observeRow = () => {
      resizes.disconnect();
      resizes.observe(row);
      for (const child of Array.from(row.children)) {
        if (child !== host) resizes.observe(child);
      }
    };
    const children = new MutationObserver(() => {
      observeRow();
      measure();
    });
    observeRow();
    children.observe(row, { childList: true });
    measure();
    return () => {
      resizes.disconnect();
      children.disconnect();
    };
  }, [popoverId]);

  // Runs before the popover's own clean-up, which then finds the focus
  // on a control outside it and leaves it there.
  // The button reaches `trigger` one render after the fold, through its
  // callback ref: until then there is nothing to focus yet.
  useLayoutEffect(() => {
    if (!refocusRef.current) return;
    const target = folded ? trigger : inlineSliderRef.current;
    if (!target) return;
    refocusRef.current = false;
    target.focus();
  }, [folded, trigger]);

  const close = useCallback(() => setOpen(false), []);

  return (
    <div
      ref={hostRef}
      className={
        folded
          ? "flex items-center shrink-0"
          : // The width the control had as a fixed `w-32` row and its
            // `w-10` level beside it, given up from the slider first
            // when the row runs out of room.
            "flex items-center gap-2 min-w-0 flex-[0_1_11rem]"
      }
    >
      {folded ? (
        <button
          ref={setTrigger}
          type="button"
          onClick={() => setOpen((v) => !v)}
          data-tour="volume"
          aria-label={t("player.volume.adjust", { value: volume })}
          title={t("player.volume.adjust", { value: volume })}
          aria-haspopup="dialog"
          aria-expanded={open}
          className={`p-1.5 rounded-lg transition-colors ${
            open
              ? "text-emerald-500"
              : "text-zinc-400 hover:text-zinc-800 dark:hover:text-white"
          }`}
        >
          <VolumeIcon volume={volume} />
        </button>
      ) : (
        <>
          <MuteButton tourTarget />
          <VolumeSlider
            sliderRef={inlineSliderRef}
            className="flex-1 min-w-0"
          />
          <VolumePercent />
        </>
      )}
      {folded && open && <VolumePopover id={popoverId} anchor={trigger} onClose={close} />}
    </div>
  );
}

interface VolumePopoverProps {
  /** Its control's `useId`, written into `data-volume-popover`. */
  id: string;
  /** The folded control's button. The popover opens above it, lined up
   *  with its end edge. */
  anchor: HTMLElement | null;
  onClose: () => void;
}

/**
 * The folded control's popover: mute, a full-size slider and the level.
 * Portalled into `body` (the player bar is a stacking context under the
 * glassy skins, and the immersive view is a layer of its own), and a
 * `role="dialog"` through `useModalA11y`, so the skins paint it as their
 * other popovers and Escape closes it alone when it sits over the
 * immersive view. A click outside it or focus moving outside it closes
 * it too.
 */
function VolumePopover({ id, anchor, onClose }: VolumePopoverProps) {
  const { t } = useTranslation();
  const containerRef = useModalA11y<HTMLDivElement>(true, onClose);
  const sliderRef = useRef<HTMLDivElement>(null);
  const [place, setPlace] = useState<{ left: number; bottom: number } | null>(
    null,
  );

  useWheelVolume(containerRef);

  // Focus the slider rather than the mute button the hook would pick:
  // the arrows then move the level straight away. Queued after the
  // hook's own focus (its effect runs first, and both wait one task).
  useEffect(() => {
    const timer = window.setTimeout(() => sliderRef.current?.focus(), 0);
    return () => window.clearTimeout(timer);
  }, []);

  // Above the button, its end edge on the button's (the right one, the
  // left one in a right-to-left language), kept inside the window, and
  // placed again whenever the window is resized under it.
  useLayoutEffect(() => {
    const popover = containerRef.current;
    if (!anchor || !popover) return;
    const measure = () => {
      const rect = anchor.getBoundingClientRect();
      setPlace({
        left: leftAligned(rect, popover.offsetWidth, POPOVER_EDGE_PX, "end"),
        bottom: window.innerHeight - rect.top + POPOVER_GAP_PX,
      });
    };
    measure();
    window.addEventListener("resize", measure);
    return () => window.removeEventListener("resize", measure);
  }, [anchor, containerRef]);

  // A press anywhere else closes it. The button is left out: its own
  // click toggles the popover, and closing here first would reopen it.
  useEffect(() => {
    const handlePointerDown = (e: PointerEvent) => {
      const target = e.target as Node | null;
      if (!target) return;
      if (containerRef.current?.contains(target)) return;
      if (anchor?.contains(target)) return;
      onClose();
    };
    document.addEventListener("pointerdown", handlePointerDown, true);
    return () =>
      document.removeEventListener("pointerdown", handlePointerDown, true);
  }, [anchor, containerRef, onClose]);

  // Focus leaving for somewhere else in the window. `relatedTarget` is
  // null when the window itself loses focus, which leaves it open.
  const handleBlur = (e: ReactFocusEvent<HTMLDivElement>) => {
    const next = e.relatedTarget as Node | null;
    if (!next) return;
    if (e.currentTarget.contains(next)) return;
    if (anchor?.contains(next)) return;
    onClose();
  };

  return createPortal(
    <div
      ref={containerRef}
      role="dialog"
      aria-modal="true"
      aria-label={t("player.volume.label")}
      data-volume-popover={id}
      tabIndex={-1}
      onBlur={handleBlur}
      style={{
        left: place?.left ?? 0,
        bottom: place?.bottom ?? 0,
        visibility: place ? undefined : "hidden",
      }}
      className="fixed z-100 flex items-center gap-2 rounded-xl border border-zinc-200 bg-white px-3 py-2 shadow-xl outline-none animate-fade-in dark:border-zinc-800 dark:bg-zinc-900"
    >
      <MuteButton />
      <VolumeSlider sliderRef={sliderRef} className="w-32" />
      <VolumePercent />
    </div>,
    document.body,
  );
}
