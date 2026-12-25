import { useCallback, useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { useTranslation } from "react-i18next";
import { AlertTriangle, CheckCircle2, X } from "lucide-react";

import { useProfile } from "../../hooks/useProfile";
import { backendErrorText } from "../../lib/backendError";
import {
  SERVER_PLAYLIST_EVENT,
  type ServerPlaylistNotice,
} from "../../lib/serverPlaylistNotice";
import {
  PLAYLISTS_SETTLED_EVENT,
  remoteDismissOvertakenPlaylist,
  remoteListOvertakenPlaylists,
  type OvertakenPlaylist,
} from "../../lib/tauri/remoteServer";

type Entry = { notice: ServerPlaylistNotice; key: string };

/** Long enough to read three short lines. */
const AUTO_HIDE_MS = 8_000;

/**
 * What "Also create on <server>" did: how many of the playlist's tracks are
 * on the server, how many are not there yet, and a failure, which used to
 * reach the console and nobody else. And a removal or a move the server did
 * not make because another device had changed the playlist first: the push that
 * learns it can run long after the gesture, on any page.
 *
 * Fed by `waveflow:server-playlist`, which the one path that creates a
 * playlist dispatches (`useCreatePlaylistFromModal`), and by what the backend
 * keeps of the changes it dropped, which it may have learnt with no page open.
 * Where the import's notice sits: neither follows the other in one gesture.
 * Goes by itself when all is well, and stays until dismissed when something is
 * missing or failed, in the profile the playlist belongs to and no other.
 */
export function ServerPlaylistToast() {
  const { t } = useTranslation();
  const profileId = useProfile().activeProfile?.id ?? null;
  // In order: one that needs attention is never replaced by the next.
  const [notices, setNotices] = useState<Entry[]>([]);
  const shown = notices.find(({ notice }) => notice.profileId === profileId);
  const asked = useRef(0);
  const answered = useRef(0);

  /** Show what the backend still has to tell. A read that answers after one
   *  asked for later says nothing; one that fails takes nothing away. */
  const readOvertaken = useCallback(async () => {
    const read = ++asked.current;
    let playlists: OvertakenPlaylist[];
    try {
      playlists = await remoteListOvertakenPlaylists();
    } catch {
      // A build without a server source has no such command. A read that
      // failed otherwise is made again at the next event.
      return;
    }
    if (read <= answered.current) return;
    answered.current = read;
    const told = playlists.map((playlist): Entry => ({
      notice: { kind: "overtaken", ...playlist },
      key: `overtaken:${playlist.profileId}:${playlist.id}`,
    }));
    // What the backend no longer tells of goes, the rest keeps its turn, under
    // the name the playlist has now.
    setNotices((kept) => {
      const still = kept.flatMap((entry) =>
        entry.notice.kind === "overtaken"
          ? told.filter(({ key }) => key === entry.key)
          : [entry],
      );
      const known = new Set(still.map(({ key }) => key));
      return [...still, ...told.filter(({ key }) => !known.has(key))];
    });
  }, []);

  const dismiss = useCallback(
    async ({ key, notice }: Entry) => {
      if (notice.kind !== "overtaken") {
        setNotices((kept) => kept.filter((entry) => entry.key !== key));
        return;
      }
      const { profileId, noticeId } = notice;
      try {
        await remoteDismissOvertakenPlaylist(profileId, noticeId);
      } catch (err) {
        // Still to tell, so still on screen.
        console.error("[ServerPlaylistToast] notice not dismissed", err);
        return;
      }
      setNotices((kept) =>
        kept.filter(
          ({ notice: other }) =>
            other.kind !== "overtaken" || other.noticeId !== noticeId,
        ),
      );
      // Those out may have been made before the notice was closed. The next one
      // tells of the one that replaced it, if any.
      answered.current = asked.current;
      void readOvertaken();
    },
    [readOvertaken],
  );

  useEffect(() => {
    let next = 0;
    const onNotice = (event: Event) => {
      const notice = (event as CustomEvent<ServerPlaylistNotice>).detail;
      if (!notice) return;
      next += 1;
      const key = `${next}`;
      setNotices((kept) => [...kept, { notice, key }]);
    };
    window.addEventListener(SERVER_PLAYLIST_EVENT, onNotice);
    return () => window.removeEventListener(SERVER_PLAYLIST_EVENT, onNotice);
  }, []);

  useEffect(() => {
    // Those out were asked of the profile before.
    answered.current = asked.current;
    const read = () => void readOvertaken();
    // A push that dropped a change, and a sync, which brings the name another
    // device gave the playlist, or takes the playlist away.
    const heard = [PLAYLISTS_SETTLED_EVENT, "remote:synced"].map((event) =>
      listen(event, read),
    );
    void Promise.all(heard).then(read);
    // Another account, or none any more, and what this page renames or deletes.
    // Those out may have been asked of the account before.
    const reread = () => {
      answered.current = asked.current;
      read();
    };
    window.addEventListener("waveflow:remote-changed", reread);
    return () => {
      window.removeEventListener("waveflow:remote-changed", reread);
      for (const listening of heard) void listening.then((stop) => stop());
    };
  }, [profileId, readOvertaken]);

  useEffect(() => {
    if (!shown || needsAttention(shown.notice)) return;
    const timer = window.setTimeout(() => void dismiss(shown), AUTO_HIDE_MS);
    return () => window.clearTimeout(timer);
  }, [shown, dismiss]);

  if (!shown) return null;
  const { notice } = shown;
  const attention = needsAttention(notice);

  let title: string;
  let lines: (string | false)[];
  if (notice.kind === "created") {
    const { added, missing, push } = notice.report;
    const refused = push === "refused" || push === "partial";
    title = t(`serverPlaylist.${push}`);
    lines = [
      // Counts of what was put in it, which a refusal contradicts.
      !refused &&
        added + missing > 0 &&
        t("serverPlaylist.added", { n: added }),
      !refused && missing > 0 && t("serverPlaylist.missing", { n: missing }),
      !refused && missing > 0 && t("serverPlaylist.missingHelp"),
      refused && t("serverPlaylist.refusedHelp"),
    ];
  } else if (notice.kind === "overtaken") {
    title = t("errors.playlist_changed");
    lines = [];
  } else {
    title = t("serverPlaylist.failed");
    lines = [
      notice.kind === "not_filled"
        ? t("serverPlaylist.notFilled")
        : notice.error === null
          ? t("serverPlaylist.noAccount")
          : backendErrorText(notice.error, t, t("serverPlaylist.failedHelp")),
    ];
  }

  return (
    <div
      key={shown.key}
      role="status"
      aria-live="polite"
      className="fixed bottom-28 left-1/2 -translate-x-1/2 z-50 w-96 max-w-[calc(100vw-2rem)] rounded-2xl border border-zinc-200 dark:border-zinc-700 bg-white/95 dark:bg-zinc-900/95 backdrop-blur shadow-xl p-4 animate-fade-in"
    >
      <div className="flex items-start gap-3">
        <div
          className={`shrink-0 w-9 h-9 rounded-full flex items-center justify-center ${
            attention
              ? "bg-amber-500/15 text-amber-500"
              : "bg-emerald-500/15 text-emerald-500"
          }`}
        >
          {attention ? <AlertTriangle size={18} /> : <CheckCircle2 size={18} />}
        </div>
        <div className="flex-1 min-w-0">
          <div
            className={`text-sm font-semibold ${
              attention
                ? "text-amber-700 dark:text-amber-500"
                : "text-zinc-900 dark:text-zinc-100"
            }`}
          >
            {title}
          </div>
          <div
            className="text-[11px] text-zinc-400 dark:text-zinc-500 truncate"
            title={notice.name}
          >
            {notice.name}
          </div>
          {lines
            .filter((line): line is string => typeof line === "string")
            .map((line) => (
              <div
                key={line}
                className="text-xs text-zinc-500 dark:text-zinc-400 mt-0.5"
              >
                {line}
              </div>
            ))}
        </div>
        <button
          type="button"
          onClick={() => void dismiss(shown)}
          aria-label={t("common.close")}
          className="shrink-0 p-1 rounded hover:bg-zinc-100 dark:hover:bg-zinc-800 text-zinc-400 hover:text-zinc-700 dark:hover:text-zinc-200 transition-colors"
        >
          <X size={14} />
        </button>
      </div>
    </div>
  );
}

/** Anything the user could be surprised by later: kept until dismissed. */
function needsAttention(notice: ServerPlaylistNotice): boolean {
  return (
    notice.kind !== "created" ||
    notice.report.push !== "sent" ||
    notice.report.missing > 0
  );
}
