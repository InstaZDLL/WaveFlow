import {
  useEffect,
  useLayoutEffect,
  useRef,
  useSyncExternalStore,
} from "react";

/**
 * Modal accessibility helper. Wires up the three behaviours every
 * modal in the app needs:
 *
 * 1. **Escape closes the modal.** Skipped automatically when an
 *    inner control swallows the event (e.g. an open `<select>`)
 *    because the listener fires on the document, not on `window`,
 *    and bubbles cleanly.
 * 2. **Focus is trapped inside the modal.** Tab / Shift+Tab cycle
 *    through the focusable descendants of the returned ref instead
 *    of leaking back to the page underneath.
 * 3. **Focus is restored on close.** The element that had focus when
 *    the modal opened gets it back so keyboard-only users don't end
 *    up at the top of the document.
 *
 * Returns a ref the caller attaches to the modal's container — the
 * element whose subtree should hold the focus.
 */
/** The modals open right now, the innermost last. Every one listens on
 *  `document`, where a `stopPropagation` cannot keep the others from
 *  hearing the same key: only the top one may answer Escape and trap Tab,
 *  or a dialog opened over another (an excerpt picker over the immersive
 *  view) closes both. */
const openModals: symbol[] = [];

const openModalListeners = new Set<() => void>();

function subscribeOpenModals(listener: () => void) {
  openModalListeners.add(listener);
  return () => {
    openModalListeners.delete(listener);
  };
}

/** Whether any modal is open, for what must wait until none is (the "What's
 *  new" panel, which opens on its own and never over someone's dialog). */
export function useAnyModalOpen(): boolean {
  return useSyncExternalStore(
    subscribeOpenModals,
    () => openModals.length > 0,
    () => false,
  );
}

export function useModalA11y<T extends HTMLElement>(
  isOpen: boolean,
  onClose: () => void,
) {
  const containerRef = useRef<T | null>(null);
  const lastFocusedRef = useRef<HTMLElement | null>(null);
  // Latest-onClose ref so the effect below depends ONLY on `isOpen`.
  // Callers typically pass an inline lambda (`onClose={() =>
  // setOpen(false)}`), which would otherwise re-run the focus-trap
  // setup on every parent re-render — yanking focus back to the first
  // input mid-typing (the playlist edit modal symptom).
  const onCloseRef = useRef(onClose);
  useLayoutEffect(() => {
    onCloseRef.current = onClose;
  });

  useEffect(() => {
    if (!isOpen) return;

    // Stash whoever had focus, then move focus into the modal so
    // screen readers announce its content immediately.
    lastFocusedRef.current = document.activeElement as HTMLElement | null;
    const container = containerRef.current;
    if (container) {
      const first = getFocusable(container)[0] ?? container;
      // setTimeout 0 because the modal may animate in; without it
      // some browsers race and focus an element that's about to be
      // re-rendered.
      window.setTimeout(() => first.focus(), 0);
    }

    const token = Symbol("modal");
    openModals.push(token);
    openModalListeners.forEach((listener) => listener());

    const onKeyDown = (e: KeyboardEvent) => {
      if (openModals[openModals.length - 1] !== token) return;
      if (e.key === "Escape") {
        e.stopPropagation();
        onCloseRef.current();
        return;
      }
      if (e.key !== "Tab" || !containerRef.current) return;
      const focusables = getFocusable(containerRef.current);
      if (focusables.length === 0) {
        e.preventDefault();
        return;
      }
      const first = focusables[0];
      const last = focusables[focusables.length - 1];
      const active = document.activeElement as HTMLElement | null;
      if (e.shiftKey) {
        if (active === first || !containerRef.current.contains(active)) {
          e.preventDefault();
          last.focus();
        }
      } else if (active === last) {
        e.preventDefault();
        first.focus();
      }
    };

    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("keydown", onKeyDown);
      openModals.splice(openModals.indexOf(token), 1);
      openModalListeners.forEach((listener) => listener());
      // Restore focus on close. Guarded against the previous element
      // being detached (e.g. a context menu that spawned the modal
      // and then re-rendered), and left alone when the focus has
      // already gone to another control outside the modal: a popover
      // that closes because the focus left it (the folded volume's)
      // would otherwise take the focus back from where it went. A
      // modal removed with its focused control leaves the focus on
      // `body`, which still restores.
      const prev = lastFocusedRef.current;
      const active = document.activeElement;
      const focusMovedOn =
        active != null &&
        active !== document.body &&
        !(container?.contains(active) ?? false);
      if (prev && document.contains(prev) && !focusMovedOn) prev.focus();
    };
  }, [isOpen]);

  return containerRef;
}

/** Tab-order list of focusable descendants. Mirrors the WAI-ARIA
 * authoring-practices selector with the practical exclusions
 * (negative tabindex, disabled, hidden). */
function getFocusable(root: HTMLElement): HTMLElement[] {
  const SELECTOR = [
    "a[href]",
    "button:not([disabled])",
    "input:not([disabled]):not([type='hidden'])",
    "select:not([disabled])",
    "textarea:not([disabled])",
    "[tabindex]:not([tabindex='-1'])",
  ].join(",");
  const nodes = Array.from(root.querySelectorAll<HTMLElement>(SELECTOR)).filter(
    (el) => {
      if (el.hasAttribute("aria-hidden")) return false;
      // Under an `inert` layer (what a dialog covers with a layer of its
      // own, such as the immersive view under a music video): the browser
      // refuses it focus, and the trap must not count on it.
      if (el.closest("[inert]")) return false;
      // `offsetParent` is null for `display: none` ancestors. Cheaper
      // than `getComputedStyle` in a tab-trap loop.
      return el.offsetParent !== null || el === document.activeElement;
    },
  );
  return nodes;
}
