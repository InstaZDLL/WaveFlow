import { useEffect } from "react";
import { listen } from "@tauri-apps/api/event";
import { mainPageHoldsWork } from "../lib/mainPageWork";
import { answerMainWindowRelease } from "../lib/tauri/preferences";

/**
 * Answer the backend's question before it lets the main window's webview go
 * in the tray: whether the page holds work a rebuilt one would not have.
 * Unanswered, the window only stays hidden.
 */
export function useAnswerReleaseAsk(): void {
  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | undefined;
    listen<number>("main-window:release-ask", (event) => {
      void answerMainWindowRelease(event.payload, mainPageHoldsWork()).catch(
        (err) => console.error("[mainWindow] release answer failed", err),
      );
    })
      .then((fn) => {
        if (disposed) fn();
        else unlisten = fn;
      })
      .catch((err) =>
        console.error("[mainWindow] release-ask listener failed", err),
      );
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);
}
