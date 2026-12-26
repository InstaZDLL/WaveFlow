import { useEffect, type RefObject } from "react";

/** Set by a table, called by the view's "Show the current track" button. */
export type LocateRowRef = RefObject<(() => void) | null>;

/**
 * Hands the view a way to scroll the page to the playing row of a
 * virtualized table: only the table has the virtualizer, and only the view
 * has room for the button. `index` is the row among those the table shows,
 * `-1` when it is not one of them; the button is not drawn then.
 */
export function useLocateRow(
  locateRef: LocateRowRef | undefined,
  virtualizer: {
    scrollToIndex: (index: number, options: { align: "center" }) => void;
  },
  index: number,
) {
  useEffect(() => {
    if (!locateRef) return;
    locateRef.current = () => {
      if (index >= 0) virtualizer.scrollToIndex(index, { align: "center" });
    };
    return () => {
      locateRef.current = null;
    };
  }, [locateRef, virtualizer, index]);
}
