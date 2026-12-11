import { useState } from "react";

import { LyricsShareModal } from "../components/common/LyricsShareModal";
import type { LyricsPayload } from "../lib/tauri/lyrics";
import type { Track } from "../lib/tauri/track";

/** The lyrics the lines were read from, and the last load's error: what
 *  `LyricsSourceLink` needs to link the page they come from. */
export interface LyricsShareSource {
  payload: LyricsPayload | null | undefined;
  error: string | null | undefined;
}

interface Snapshot {
  track: Track;
  lines: string[];
  from: number;
  source: LyricsShareSource;
  /** A new dialog per opening, so it reads its first selection afresh. */
  seq: number;
}

/**
 * The lyrics excerpt dialog for a surface that shows lyrics: the lyrics
 * panel and the immersive view's share menu.
 *
 * The track, its lines and the lyrics they come from are taken when the
 * dialog opens and held until it closes. The selection is a set of line indices, and a track that
 * changes under an open dialog would otherwise point them at another
 * song's lines. The snapshot outlives the closing so the dialog can
 * animate out with what it showed.
 */
export function useLyricsShare() {
  const [open, setOpen] = useState(false);
  const [snapshot, setSnapshot] = useState<Snapshot | null>(null);

  const openShare = (
    track: Track,
    lines: string[],
    from: number,
    source: LyricsShareSource,
  ) => {
    setSnapshot((prev) => ({
      track,
      lines,
      from,
      source,
      seq: (prev?.seq ?? 0) + 1,
    }));
    setOpen(true);
  };

  const render = () =>
    snapshot && (
      <LyricsShareModal
        key={snapshot.seq}
        isOpen={open}
        onClose={() => setOpen(false)}
        track={snapshot.track}
        lines={snapshot.lines}
        initialIndex={snapshot.from}
        source={snapshot.source}
      />
    );

  return { open: openShare, render };
}
