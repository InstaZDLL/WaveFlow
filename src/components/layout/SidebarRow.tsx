import type { KeyboardEvent, MouseEvent, ReactNode } from "react";

/** One row of the sidebar's own-music sections. */
export function SidebarRow({
  icon,
  label,
  subtext,
  active,
  onClick,
  onContextMenu,
  onKeyDown,
  collapsed,
  kind,
  expanded,
  trailing,
  highlighted,
}: {
  /** What the row stands for, for the skins that lay the two kinds out
   *  differently: the pinned pair as tiles, every other row — a
   *  playlist, a folder of them, or an album or artist pinned by the
   *  user — as a row with its cover. */
  kind: "pinned" | "playlist";
  icon: ReactNode;
  label: string;
  subtext?: string;
  active?: boolean;
  /** The tile alone; the name stays the button's name and its tooltip. */
  collapsed?: boolean;
  onClick?: () => void;
  /** Optional: a row given neither has no menu. */
  onContextMenu?: (event: MouseEvent) => void;
  onKeyDown?: (event: KeyboardEvent) => void;
  /** For a row that folds what is under it. */
  expanded?: boolean;
  /** After the name; dropped with it when the sidebar is narrow. */
  trailing?: ReactNode;
  /** A dragged playlist would land here. */
  highlighted?: boolean;
}) {
  return (
    <button
      type="button"
      data-sidebar-row={kind}
      data-active={active ? "" : undefined}
      onClick={onClick}
      onContextMenu={onContextMenu}
      onKeyDown={onKeyDown}
      title={collapsed ? label : undefined}
      aria-expanded={expanded}
      className={`w-full flex items-center p-2 rounded-xl text-start transition-colors ${
        collapsed ? "justify-center" : "space-x-3"
      } ${
        active
          ? "bg-emerald-50 dark:bg-emerald-900/20"
          : "hover:bg-zinc-50 dark:hover:bg-zinc-800/40"
      } ${highlighted ? "ring-2 ring-inset ring-emerald-500" : ""}`}
    >
      <div className="shrink-0">{icon}</div>
      <div className={collapsed ? "sr-only" : "flex-1 min-w-0"}>
        <div
          className={`text-sm font-medium truncate ${
            active
              ? "text-emerald-700 dark:text-emerald-400"
              : "text-zinc-800 dark:text-zinc-200"
          }`}
        >
          {label}
        </div>
        {subtext && (
          <div className="text-[11px] text-zinc-500 truncate">{subtext}</div>
        )}
      </div>
      {!collapsed && trailing}
    </button>
  );
}
