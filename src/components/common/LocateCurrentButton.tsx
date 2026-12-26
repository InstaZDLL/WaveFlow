import { LocateFixed } from "lucide-react";
import { useTranslation } from "react-i18next";
import type { LocateRowRef } from "../../hooks/useLocateRow";

/**
 * "Show the current track", above a table whose list may hold the playing
 * row far from what is on screen. The view draws it only when the row is in
 * the list; the table does the scrolling (`useLocateRow`).
 */
export function LocateCurrentButton({
  locateRef,
}: {
  locateRef: LocateRowRef;
}) {
  const { t } = useTranslation();
  return (
    <button
      type="button"
      onClick={() => locateRef.current?.()}
      className="flex items-center gap-2 px-3 py-1.5 rounded-lg text-sm font-medium text-zinc-600 hover:text-zinc-900 hover:bg-zinc-100 dark:text-zinc-300 dark:hover:text-white dark:hover:bg-zinc-800 transition-colors focus:outline-none focus-visible:ring-2 focus-visible:ring-emerald-500"
    >
      <LocateFixed size={16} aria-hidden="true" />
      <span>{t("trackActions.locateCurrent")}</span>
    </button>
  );
}
