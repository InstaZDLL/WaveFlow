import {
  type ReactNode,
  type CSSProperties,
  type MouseEvent as ReactMouseEvent,
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { createPortal } from "react-dom";
import { motion } from "framer-motion";
import { ChevronRight } from "lucide-react";
import { elementUnder, scrollMovesElement } from "../../lib/anchorScroll";
import { interfaceIsRtl, leftAtPoint, leftBeside } from "../../lib/direction";

/**
 * Anchor point for a context menu — typically the right-click event's
 * `clientX` / `clientY`. The menu positions itself so it stays within
 * the viewport, flipping its origin when needed.
 */
export interface ContextMenuPoint {
  x: number;
  y: number;
}

interface ContextMenuRootProps {
  point: ContextMenuPoint;
  onClose: () => void;
  children: ReactNode;
  /** Width hint for centering / flip math; defaults to 240px. */
  width?: number;
}

const MENU_VERTICAL_MARGIN = 8;
const MENU_HORIZONTAL_MARGIN = 8;

/**
 * Root container for a Spotify-style context menu. Renders at a viewport
 * point, traps Escape to close, and dismisses on click-outside.
 *
 * Positioning is computed after first render so we can read the actual
 * rendered size — the menu height varies with the number of items and
 * any submenu indicators.
 *
 * **Rendered through a portal into `document.body`** (issue #390). The
 * menu is `position: fixed`, but `fixed` only escapes layout flow — not
 * a stacking context. Any ancestor with `backdrop-filter` / `transform`
 * / `opacity` creates one, and the menu's `z-index` then only competes
 * *inside* it, so a lower-`z-index` sibling of that ancestor still paints
 * on top. The Pulse and Liquid skins put `backdrop-filter` on chrome
 * containers, which trapped the menu under the PlayerBar (`footer`,
 * `z-50`) and made the bottom items unreachable. Portalling to `body`
 * removes the dependency on ancestors entirely.
 *
 * Skin CSS still applies: every skin rule is rooted at
 * `:root[data-skin="…"] :where(…)`, and `body` is still a descendant of
 * `:root`, so the portalled subtree keeps matching.
 */
export function ContextMenu({
  point,
  onClose,
  children,
  width = 240,
}: ContextMenuRootProps) {
  const ref = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState<CSSProperties>({
    top: -9999,
    left: -9999,
    visibility: "hidden",
    position: "fixed",
    width,
  });

  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const place = () => {
      // Use the untransformed layout size — `getBoundingClientRect()`
      // returns the post-transform box, and the motion.div below mounts
      // at `scale: 0.96`, so the rect would be ~4 % smaller than the
      // settled menu and the flip would misfire near the viewport edges.
      const menuWidth = el.offsetWidth;
      const menuHeight = el.offsetHeight;
      const vh = window.innerHeight;
      // Opens toward the reading direction's end: right of the pointer,
      // or left of it in a right-to-left language.
      const left = leftAtPoint(point.x, menuWidth, MENU_HORIZONTAL_MARGIN);
      let top = point.y;
      if (top + menuHeight + MENU_VERTICAL_MARGIN > vh) {
        top = Math.max(
          MENU_VERTICAL_MARGIN,
          vh - menuHeight - MENU_VERTICAL_MARGIN,
        );
      }
      setPos({ top, left, position: "fixed", width });
    };
    place();
    // An item can arrive after the menu opened (a track's music video,
    // found once the disk has answered): placed with its first height, a
    // menu near the bottom of the window would push its last items off it.
    const observer = new ResizeObserver(place);
    observer.observe(el);
    return () => observer.disconnect();
  }, [point.x, point.y, width]);

  // Focus management. A menu opened from the keyboard is useless if the
  // keyboard can't then reach its items, and a menu opened by mouse is
  // no worse off for being focusable (issue #436).
  //
  // The opener is captured on mount and refocused on unmount, so
  // dismissing the menu returns the caret to the row it came from
  // rather than dropping focus to <body> — which would send the next
  // Tab back to the top of the page.
  const openerRef = useRef<HTMLElement | null>(null);

  useEffect(() => {
    openerRef.current = document.activeElement as HTMLElement | null;
    return () => {
      // `isConnected` guards the case where the opener itself went away
      // while the menu was open (a row removed by the action just taken).
      const opener = openerRef.current;
      if (opener?.isConnected) opener.focus();
    };
  }, []);

  const menuItems = useCallback((): HTMLElement[] => {
    const el = ref.current;
    if (!el) return [];
    return Array.from(
      el.querySelectorAll<HTMLElement>('[role="menuitem"]:not([disabled])'),
    );
  }, []);

  // Focus the first item once the menu is positioned. Deferred to an
  // effect (not the layout pass) so the entry animation has its element
  // in place; focusing a not-yet-positioned menu makes the browser
  // scroll the page to -9999px.
  useEffect(() => {
    const items = menuItems();
    items[0]?.focus();
  }, [menuItems]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        onClose();
        return;
      }
      // Arrow / Home / End move between items and wrap, which is what a
      // `role="menu"` is expected to do. Tab closes: menus are not tab
      // stops, and letting Tab escape into the page behind an open menu
      // is worse than dismissing it.
      const items = menuItems();
      if (items.length === 0) return;
      const current = items.indexOf(document.activeElement as HTMLElement);
      switch (e.key) {
        case "ArrowDown":
          e.preventDefault();
          items[(current + 1 + items.length) % items.length]?.focus();
          break;
        case "ArrowUp":
          e.preventDefault();
          items[(current - 1 + items.length) % items.length]?.focus();
          break;
        case "Home":
          e.preventDefault();
          items[0]?.focus();
          break;
        case "End":
          e.preventDefault();
          items[items.length - 1]?.focus();
          break;
        case "Tab":
          e.preventDefault();
          onClose();
          break;
        default:
          break;
      }
    };
    const onMouseDown = (e: MouseEvent) => {
      const target = e.target as HTMLElement | null;
      if (target?.closest("[data-context-menu]")) return;
      onClose();
    };
    // Close when what the menu opened on scrolls — keeps the menu glued
    // to its anchor without chasing the page. The listener captures every
    // scroll, so not when it is inside the menu itself (the playlist
    // submenu's own list closed the menu the moment it moved), nor in a
    // region that does not hold the element at the point it opened at
    // (the lyrics panel following the song, #1135).
    const anchor = elementUnder(point.x, point.y, "[data-context-menu]");
    const onScroll = (e: Event) => {
      const target = e.target;
      if (target instanceof Element && target.closest("[data-context-menu]")) {
        return;
      }
      if (!scrollMovesElement(e, anchor)) return;
      onClose();
    };
    // `mousedown` instead of `click` so dragging doesn't accidentally
    // dismiss before the user releases.
    window.addEventListener("keydown", onKey);
    window.addEventListener("mousedown", onMouseDown);
    window.addEventListener("scroll", onScroll, true);
    window.addEventListener("resize", onClose);
    return () => {
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("mousedown", onMouseDown);
      window.removeEventListener("scroll", onScroll, true);
      window.removeEventListener("resize", onClose);
    };
  }, [onClose, menuItems, point.x, point.y]);

  return createPortal(
    <motion.div
      ref={ref}
      data-context-menu
      role="menu"
      style={pos}
      initial={{ opacity: 0, scale: 0.96, y: 4 }}
      animate={{ opacity: 1, scale: 1, y: 0 }}
      transition={{ type: "spring", stiffness: 520, damping: 32, mass: 0.45 }}
      className="z-100 rounded-lg border border-zinc-200 bg-white shadow-2xl dark:border-zinc-700 dark:bg-zinc-900 dark:shadow-black/60 py-1 text-sm"
      onContextMenu={(e) => e.preventDefault()}
    >
      {children}
    </motion.div>,
    document.body,
  );
}

interface ContextMenuItemProps {
  icon?: ReactNode;
  label: string;
  shortcut?: string;
  disabled?: boolean;
  danger?: boolean;
  onSelect: () => void;
}

export function ContextMenuItem({
  icon,
  label,
  shortcut,
  disabled,
  danger,
  onSelect,
}: ContextMenuItemProps) {
  const handleClick = (e: ReactMouseEvent<HTMLButtonElement>) => {
    e.stopPropagation();
    if (disabled) return;
    onSelect();
  };
  return (
    <button
      type="button"
      role="menuitem"
      onClick={handleClick}
      disabled={disabled}
      className={`w-full flex items-center justify-between gap-3 px-3 py-2 text-start transition-colors ${
        disabled
          ? "text-zinc-300 dark:text-zinc-600 cursor-not-allowed"
          : danger
            ? "text-rose-500 hover:bg-rose-50 dark:hover:bg-rose-500/10"
            : "text-zinc-700 dark:text-zinc-200 hover:bg-zinc-100 dark:hover:bg-zinc-800"
      }`}
    >
      <span className="flex items-center gap-3 min-w-0">
        {icon != null && (
          <span className="shrink-0 text-zinc-400 dark:text-zinc-500 flex items-center">
            {icon}
          </span>
        )}
        <span className="truncate">{label}</span>
      </span>
      {shortcut && (
        <span className="text-xs text-zinc-400 tabular-nums">{shortcut}</span>
      )}
    </button>
  );
}

export function ContextMenuSeparator() {
  return (
    <div role="separator" className="my-1 h-px bg-zinc-100 dark:bg-zinc-800" />
  );
}

interface ContextMenuSubProps {
  icon?: ReactNode;
  label: string;
  /** Renders the submenu content lazily when the user hovers/opens. */
  children: ReactNode;
  /** Greyed out, with no submenu until it is enabled. */
  disabled?: boolean;
  /** Width hint for the submenu panel. */
  width?: number;
}

/**
 * Item that opens a submenu when hovered (or focused). The submenu
 * pops out after the item in reading order (to the right, or to the left
 * in a right-to-left language), flipping if it would overflow the viewport.
 */
export function ContextMenuSub({
  icon,
  label,
  children,
  disabled = false,
  width = 220,
}: ContextMenuSubProps) {
  const [wanted, setOpen] = useState(false);
  const open = wanted && !disabled;
  const itemRef = useRef<HTMLButtonElement>(null);
  const subRef = useRef<HTMLDivElement>(null);
  const closeTimer = useRef<number | null>(null);
  const [subPos, setSubPos] = useState<CSSProperties>({
    visibility: "hidden",
    position: "fixed",
  });

  const cancelClose = useCallback(() => {
    if (closeTimer.current != null) {
      window.clearTimeout(closeTimer.current);
      closeTimer.current = null;
    }
  }, []);

  const scheduleClose = useCallback(() => {
    cancelClose();
    closeTimer.current = window.setTimeout(() => setOpen(false), 120);
  }, [cancelClose]);

  useLayoutEffect(() => {
    if (!open) return;
    const trigger = itemRef.current;
    const sub = subRef.current;
    if (!trigger || !sub) return;
    // Trigger isn't transformed → its rect is the layout rect.
    const tRect = trigger.getBoundingClientRect();
    // Submenu mounts at `scale: 0.96`, so `getBoundingClientRect()`
    // would underestimate its size — use the untransformed layout
    // dimensions for the flip math (see the root menu for the same
    // pattern).
    const subWidth = sub.offsetWidth;
    const subHeight = sub.offsetHeight;
    const vh = window.innerHeight;
    const left = leftBeside(tRect, subWidth, MENU_HORIZONTAL_MARGIN);
    let top = tRect.top;
    if (top + subHeight + MENU_VERTICAL_MARGIN > vh) {
      top = Math.max(
        MENU_VERTICAL_MARGIN,
        vh - subHeight - MENU_VERTICAL_MARGIN,
      );
    }
    setSubPos({ top, left, position: "fixed", width });
  }, [open, width]);

  return (
    <div
      onMouseEnter={() => {
        cancelClose();
        setOpen(true);
      }}
      onMouseLeave={scheduleClose}
    >
      <button
        ref={itemRef}
        type="button"
        role="menuitem"
        aria-haspopup="menu"
        aria-expanded={open}
        disabled={disabled}
        onClick={() => setOpen((v) => !v)}
        // Dimmed by opacity: the skins set a menu item's colour themselves,
        // and a grey asked for here would not show.
        className="w-full flex items-center justify-between gap-3 px-3 py-2 text-start text-zinc-700 dark:text-zinc-200 hover:bg-zinc-100 dark:hover:bg-zinc-800 transition-colors disabled:pointer-events-none disabled:opacity-40"
      >
        <span className="flex items-center gap-3 min-w-0">
          {icon != null && (
            <span className="shrink-0 text-zinc-400 dark:text-zinc-500 flex items-center">
              {icon}
            </span>
          )}
          <span className="truncate">{label}</span>
        </span>
        <ChevronRight size={14} className="text-zinc-400 rtl:rotate-180" />
      </button>
      {open && (
        <motion.div
          ref={subRef}
          data-context-menu
          role="menu"
          // The width is applied on every render, the first included: the
          // placement measures the panel at its final width, not at its
          // content's, or it would sit over its item or apart from it.
          style={{ ...subPos, width }}
          initial={{
            opacity: 0,
            scale: 0.96,
            x: interfaceIsRtl() ? 4 : -4,
          }}
          animate={{ opacity: 1, scale: 1, x: 0 }}
          transition={{
            type: "spring",
            stiffness: 520,
            damping: 32,
            mass: 0.45,
          }}
          className="z-101 rounded-lg border border-zinc-200 bg-white shadow-2xl dark:border-zinc-700 dark:bg-zinc-900 dark:shadow-black/60 py-1"
          onMouseEnter={cancelClose}
          onMouseLeave={scheduleClose}
        >
          {children}
        </motion.div>
      )}
    </div>
  );
}
