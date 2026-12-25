/**
 * Work only the main page holds, which a rebuilt page would not have: the
 * tag workshop's edits not yet applied, a lyrics or track edit not yet
 * saved, a new playlist being filled and made on the server, a music video
 * playing. With "Free
 * memory in the background" on, close-to-tray asks the page before its
 * webview goes (`main-window:release-ask`), and the page answers from here.
 *
 * Kept in this module, written from layout effects as the page changes, so
 * the answer is what the page holds when the question arrives, not what it
 * reported to the backend some time before.
 */
const holders = new Set<string>();

/** `key` holds work (or stopped holding it). */
export function holdMainPageWork(key: string, holds: boolean): void {
  if (holds) holders.add(key);
  else holders.delete(key);
}

/** Whether anything in the page holds work right now. */
export function mainPageHoldsWork(): boolean {
  return holders.size > 0;
}
