import { invoke } from "./invoke";
import type { LyricsLocalizationMode } from "../../hooks/useLyricsLocalization";

import { announceSettingWrite } from "../settingWrites";

export type LyricsFormat = "plain" | "lrc" | "enhanced_lrc" | "ttml";
export type LyricsSource = "embedded" | "lrc_file" | "api" | "manual";

/**
 * Sub-provider identifier returned by the backend on API-sourced rows.
 * Matches `waveflow_syncedlyrics::Provider::as_str()`. Pre-1.5.1 cached
 * rows AND non-API tiers (embedded / sidecar / manual) leave the field
 * `null` — the UI then renders the broad `source` label without a
 * provider chip.
 */
export type LyricsProvider =
  "lrclib" | "genius" | "net_ease" | "megalobiz" | "musixmatch";

/**
 * Stable list of providers the picker UI cycles through. Mirrors
 * `Provider::defaults()` order on the backend — Musixmatch first
 * because it's the only word-timed source, then LRCLIB, then the
 * query-based fallbacks. `refetchLyrics` accepts any of these
 * strings as the override; an `undefined` override re-runs the full
 * waterfall.
 */
export const LYRICS_PROVIDERS: LyricsProvider[] = [
  "musixmatch",
  "lrclib",
  "net_ease",
  "megalobiz",
  "genius",
];

/**
 * A `lyrics.provider` value naming a plugin rather than one of the
 * built-in network providers — `"plugin:"` followed by the plugin id.
 *
 * The two namespaces share the column, so the prefix is what keeps them
 * apart. Anything matching it is NOT in `LYRICS_PROVIDERS` and must not
 * be looked up there; `refetch_lyrics` accepts it and re-runs that
 * plugin.
 */
export type PluginLyricsProvider = `plugin:${string}`;

/**
 * The prefix that distinguishes a plugin id from a built-in provider id
 * in `LyricsPayload.provider`. Kept beside the type so the two cannot
 * drift, and exported because the source badge has to recognise it.
 */
export const PLUGIN_PROVIDER_PREFIX = "plugin:";

/** What an extra document is, relative to the primary lyrics. */
export type AssociatedLyricsKind = "translation" | "pronunciation";

/**
 * A translation or pronunciation that came with the lyrics, as the
 * provider served it (issue #585).
 *
 * `content` is a document in its own right — parse it with the same
 * LRC / TTML path as the primary one rather than assuming it
 * lines up positionally: a localized document may omit lines the
 * original has, so pairing them by index is wrong. `attachAssociatedLyrics`
 * in `lyricsLocalization.ts` pairs them by time.
 */
export interface AssociatedLyrics {
  kind: AssociatedLyricsKind;
  /** BCP-47 tag when the provider named one. */
  language?: string;
  content: string;
  format: LyricsFormat;
}

export interface LyricsPayload {
  track_id: number;
  content: string;
  format: LyricsFormat;
  source: LyricsSource;
  /**
   * Sub-provider that produced this row when `source === "api"`. One
   * of `LYRICS_PROVIDERS`, or `null` / absent for embedded / sidecar
   * / manual / pre-1.5.1 rows. The lyrics panel reads this to render
   * an accurate badge (e.g. "Genius" instead of the hardcoded
   * "LRCLIB" the panel previously always showed) and to drive the
   * default selection of the provider picker.
   */
  provider?: LyricsProvider | PluginLyricsProvider | null;
  /**
   * The page the lyrics come from, when their provider's terms ask for a
   * link back to it wherever they are shown (Megalobiz). Read through
   * `lyricsSourcePage`, which opens nothing but an https page on that
   * provider's own site. Absent for every other source.
   */
  source_url?: string | null;
  /**
   * Set by `save_lyrics` when the user picked destination = `"tag"`
   * but the audio container can't carry the chosen format (currently
   * TTML on MP3/ID3v2). The DB cache is still updated; the UI
   * surfaces a toast so the user knows the file itself wasn't
   * touched. Absent on every other return path.
   */
  tag_write_skipped?: boolean;
  /**
   * Translations and pronunciations cached with these lyrics. Absent
   * or empty for every source that yields a single document, which is
   * all of them except a `waveflow:metadata/v2` or `/v3` plugin.
   * `useTrackLyrics` lays them under the lines as `translation` and
   * `romanization` (`attachAssociatedLyrics`).
   *
   * Cached and replaced as a unit with `content`, so these always come
   * from the same fetch — never a leftover companion from whichever
   * provider answered last time.
   */
  associated?: AssociatedLyrics[];
}

/** Cache-only lookup. Returns null when no row exists yet. */
export function getLyrics(trackId: number): Promise<LyricsPayload | null> {
  return invoke<LyricsPayload | null>("get_lyrics", { trackId }).then(
    showableLyrics,
  );
}

/**
 * Three-tier lookup: cache → embedded tag → LRCLIB.
 * Caches the first hit. Returns null if every tier failed.
 */
/**
 * The genre that keeps this track out of the online lyrics search (#721),
 * or `null`. `fetchLyrics` answers `null` both when nothing was found and
 * when nothing was searched; this tells the two apart for the panel.
 */
export function lyricsExcludedGenre(trackId: number): Promise<string | null> {
  return invoke<string | null>("lyrics_excluded_genre", { trackId });
}

export function fetchLyrics(trackId: number): Promise<LyricsPayload | null> {
  return invoke<LyricsPayload | null>("fetch_lyrics", { trackId }).then(
    showableLyrics,
  );
}

/**
 * Lyrics for a file played without importing it (#1128): its own tag and
 * the sidecar beside it first, then the providers asked by artist and
 * title (the other way round under "prefer LRCLIB"). `path` is the file's
 * path; the backend reads beside it only if the session opened it.
 */
export function fetchFileLyrics(
  path: string,
  artist: string,
  title: string,
  trackId: number,
): Promise<LyricsPayload | null> {
  return invoke<LyricsPayload | null>("fetch_file_lyrics", {
    path,
    artist,
    title,
    trackId,
  }).then(showableLyrics);
}

/**
 * Fetch + cache lyrics for a now-playing Web Radio song.
 *
 * Radio has no library row (negative sentinel id, live stream), so the
 * regular `fetchLyrics` waterfall can't help — this keys a dedicated
 * `radio_lyrics` cache by the (artist, title) parsed from the ICY title
 * and queries the external providers. `trackId` is the radio sentinel id
 * (echoed into the payload, never a cache key). Returns null when the
 * song has no lyrics, when offline with nothing cached, or on a
 * transient provider error. The lyrics may be synced (LRC) but the panel
 * renders them statically — the live stream position can't align to a
 * song the listener joined mid-play.
 */
export function fetchRadioLyrics(
  artist: string,
  title: string,
  trackId: number,
): Promise<LyricsPayload | null> {
  return invoke<LyricsPayload | null>("fetch_radio_lyrics", {
    artist,
    title,
    trackId,
  }).then(showableLyrics);
}

/**
 * Fetch lyrics for a now-playing remote-source track (RFC-005).
 *
 * The server (`GET /api/v2/tracks/{id}/lyrics`) is the priority source;
 * on a miss the backend falls back to LRCLIB + the query chain by
 * (artist, title, duration). Unlike radio, a remote track has a stable
 * identity and known length, so synced lyrics align and the panel renders
 * the karaoke highlight. `trackId` is the negative sentinel echoed into
 * the payload; `remoteTrackId` is the server UUID the lyrics are keyed by.
 * Returns null when neither source has lyrics. `sync_v2` builds only.
 */
export function fetchRemoteLyrics(
  remoteTrackId: string,
  artist: string,
  title: string,
  durationMs: number,
  trackId: number,
): Promise<LyricsPayload | null> {
  return invoke<LyricsPayload | null>("fetch_remote_lyrics", {
    remoteTrackId,
    artist,
    title,
    durationMs,
    trackId,
  }).then(showableLyrics);
}

/**
 * Force a re-fetch for a single track, dropping the cached row first
 * so the waterfall (or single-provider query below) is guaranteed to
 * re-query.
 *
 * - `provider = undefined` → re-runs the full waterfall identical to
 *   the legacy "Clear + Refetch" gesture.
 * - `provider = "<id>"` → bypasses local tiers (embedded / sidecar)
 *   and queries ONLY the named provider. A miss caches an empty row
 *   attributed to the requested provider so the badge reflects what
 *   the user just tried — picking a different provider and trying
 *   again is then the natural next step (issue #284).
 */
export function refetchLyrics(
  trackId: number,
  provider?: LyricsProvider | PluginLyricsProvider,
): Promise<LyricsPayload | null> {
  return invoke<LyricsPayload | null>("refetch_lyrics", {
    trackId,
    provider: provider ?? null,
  }).then(showableLyrics);
}

/**
 * Read a `.lrc` (or text) file from disk and store it as the track's
 * lyrics, replacing whatever was cached. Format is detected from the
 * content (LRC if it has `[mm:ss…]` timestamps).
 */
export function importLrcFile(
  trackId: number,
  filePath: string,
): Promise<LyricsPayload> {
  return invoke<LyricsPayload>("import_lrc_file", { trackId, filePath }).then(
    showableLyrics,
  );
}

/** Drop the cached lyrics row so the next fetch re-runs the waterfall. */
export function clearLyrics(trackId: number): Promise<void> {
  return invoke<void>("clear_lyrics", { trackId });
}

/**
 * Write a serialized lyrics payload (already trimmed + format-encoded)
 * to an arbitrary on-disk path. Used by the Lyrics Editor "Save to
 * file…" affordance so the user can ship the LRC/TXT as a sidecar
 * next to the song file (the in-tag + cache-only options stay
 * available via the existing `saveLyrics` flow). The caller is
 * expected to resolve `targetPath` via the Tauri save dialog
 * (`@tauri-apps/plugin-dialog`'s `save()`); the backend re-validates
 * the parent directory exists before writing.
 */
export function exportLyricsToPath(
  targetPath: string,
  content: string,
): Promise<void> {
  return invoke<void>("export_lyrics_to_path", {
    targetPath,
    content,
  });
}

/**
 * Read the per-profile Musixmatch translation target language.
 * `null` when the user hasn't opted in — the lyrics fetch waterfall
 * then runs without translation enrichment.
 */
export function getLyricsTranslationLang(): Promise<string | null> {
  return invoke<string | null>("get_lyrics_translation_lang");
}

/**
 * Persist the per-profile Musixmatch translation target language.
 * Pass `null` to clear (default: no translation). The backend
 * whitelists the value against the WaveFlow UI locale set; passing
 * anything else rejects with an error so a typo can't silently
 * disable the feature.
 */
export function setLyricsTranslationLang(
  lang: string | null,
): Promise<string | null> {
  return announceSettingWrite(
    invoke<string | null>("set_lyrics_translation_lang", { lang }),
  );
}

/**
 * Read the per-profile "prefer LRCLIB" flag. `true` makes the on-demand
 * lyrics waterfall try the online providers (LRCLIB / Musixmatch / the
 * fallback chain) before the track's own embedded + sidecar lyrics
 * (issue #378). Default `false` — local lyrics win.
 */
export function getPreferLrclib(): Promise<boolean> {
  return invoke<boolean>("get_prefer_lrclib");
}

/**
 * Persist the per-profile "prefer LRCLIB" flag. `false` clears the row
 * and restores the local-first default.
 */
export function setPreferLrclib(enabled: boolean): Promise<void> {
  return announceSettingWrite(invoke<void>("set_prefer_lrclib", { enabled }));
}

/**
 * Where the user wants the editor's output to land. The frontend
 * pre-fills the segmented control with the app-wide default
 * (`getLyricsDefaultDestination`) and lets the user override
 * per-save. Backend mirrors the enum in `LyricsDestination`.
 */
export type LyricsDestination = "tag" | "sidecar" | "db_only";

export interface SaveLyricsPayload {
  content: string;
  format: LyricsFormat;
  /**
   * `tag` embeds in USLT/LYRICS/©lyr (current default, TTML silently
   * skipped on MP3 — see `tag_write_skipped`). `sidecar` writes a
   * sibling `.lrc` / `.txt` next to the audio file (issue #201).
   * `db_only` updates the WaveFlow cache and leaves the filesystem
   * untouched.
   */
  destination: LyricsDestination;
}

/**
 * Persist user-edited lyrics for a track. Always upserts the cache
 * row (source = manual); the on-disk side-effect depends on
 * `destination`.
 */
export function saveLyrics(
  trackId: number,
  payload: SaveLyricsPayload,
): Promise<LyricsPayload> {
  return invoke<LyricsPayload>("save_lyrics", { trackId, payload }).then(
    showableLyrics,
  );
}

/**
 * Read the app-wide default destination the editor pre-fills with.
 * Missing setting → `"tag"` so pre-#201 behaviour is preserved.
 */
export function getLyricsDefaultDestination(): Promise<LyricsDestination> {
  return invoke<LyricsDestination>("get_lyrics_default_destination");
}

/**
 * Persist the app-wide default destination. Backend rejects unknown
 * values; the caller should pass one of the three enum variants
 * literally.
 */
export function setLyricsDefaultDestination(
  destination: LyricsDestination,
): Promise<LyricsDestination> {
  return announceSettingWrite(
    invoke<LyricsDestination>("set_lyrics_default_destination", {
      destination,
    }),
  );
}

export interface LyricsPrefetchProgress {
  processed: number;
  total: number;
  hits: number;
  misses: number;
  failed: number;
  current_title: string | null;
}

export interface LyricsPrefetchSummary {
  processed: number;
  hits: number;
  misses: number;
  failed: number;
  cancelled: boolean;
}

/**
 * Walk every uncached track in the active profile and try to populate
 * its lyric (embedded → LRCLIB, throttled at ~2 req/s). Emits
 * `lyrics:prefetch-progress` events the UI can render as a progress
 * bar. Resolves with a summary once the run finishes (or is cancelled).
 */
export function prefetchLibraryLyrics(): Promise<LyricsPrefetchSummary> {
  return invoke<LyricsPrefetchSummary>("prefetch_library_lyrics");
}

/** Flip the prefetch cancel flag. Returns `true` if one was running. */
export function cancelLyricsPrefetch(): Promise<boolean> {
  return invoke<boolean>("cancel_lyrics_prefetch");
}

// ── Lyrics parsers (LRC + Enhanced LRC + TTML) ──────────────────────

/**
 * One karaoke word within a synchronized line. `endMs` is the
 * timestamp at which the next word becomes active — for the last word
 * of a line it falls back to the next line's `timeMs` (or +∞ on the
 * very last line).
 */
export interface LyricsWord {
  timeMs: number;
  endMs: number;
  /**
   * Where the progressive fill completes, when that is earlier than
   * `endMs`. Only estimated word timing sets it (#750): the last word of
   * an estimated line stays active until the line hands over, but its
   * fill finishes with the delivery, so a singer who stops to breathe is
   * not trailed by a sweep still crawling through the rest. Absent, the
   * fill runs to `endMs`, as it does for real word timing.
   */
  fillEndMs?: number;
  text: string;
}

/**
 * Unified line type returned by every parser. Components that don't
 * care about word-level timing can ignore `words`; the karaoke view
 * uses it when present to drive the per-word highlight animation.
 *
 * Kept structurally compatible with the legacy `LrcLine` shape so
 * existing call sites (`findActiveLineIndex`, panel scroll, etc.)
 * keep working without per-call casts.
 */
/**
 * A second text attached to a line — a romanization, or the background
 * vocals sung over it — which may or may not be broken into timed words.
 *
 * `text` is always usable; `words` is the bonus. For a romanization they
 * are measured to match the line word for word, sharing each word's
 * `timeMs` / `endMs` exactly: across a full Apple document there is one
 * transliterated span per original span with identical bounds. That is
 * why the karaoke fill needs no second timing pass — a romanized word
 * is driven by the clock of the word it reads out. Nothing upstream
 * promises that, though, so a line whose counts disagree keeps its
 * text and loses only the word split. Background vocals are the
 * exception: their words keep their own bounds (see
 * {@link LyricsLine.background}).
 */
export interface LyricsReading {
  text: string;
  words?: LyricsWord[];
}

export interface LyricsLine {
  timeMs: number;
  /** End of this line in ms. -1 if unknown (e.g. last line). */
  endMs: number;
  /**
   * Where the lead voice stops, when its background vocals carry the
   * line on past it — `endMs` then includes them. Absent otherwise: the
   * lead ends with the line.
   */
  leadEndMs?: number;
  /** Plain text — for word-timed lines, this is the joined word text. */
  text: string;
  /** Per-word timestamps when the source format provides them. */
  words?: LyricsWord[];
  /**
   * Latin-script transliteration of this line, when the document
   * carries one (Apple TTML `<transliterations>`).
   *
   * `words` is present only when the document is word-timed, which is
   * a property of the document and not of the transliteration: Apple
   * serves both a line-timed and a syllable-timed lyric, and localizes
   * whichever was asked for. A line-timed one romanizes the line and
   * stops there, so the text always reads even when nothing can be
   * highlighted inside it.
   *
   * A pronunciation a plugin sent beside the lyrics lands here too,
   * paired by time (`attachAssociatedLyrics`).
   */
  romanization?: LyricsReading;
  /**
   * Line-level translation, when the document carries one. Apple gives
   * these as whole lines with no word split — which is also how they
   * read on screen, one block under the line. A translation a plugin
   * sent beside the lyrics lands here too, paired by time
   * (`attachAssociatedLyrics`).
   */
  translation?: string;
  /**
   * Background vocals sung over this line: a TTML `<span
   * ttm:role="x-bg">`. Timed on their own — they often start before the
   * lead — so their words carry their own bounds and are highlighted
   * from the playback position rather than from `activeWordIndex`.
   */
  background?: LyricsReading;
  /**
   * `"end"` for a line sung by the second voice of a duet, which the
   * surfaces align to the other side. Set only when the document names at
   * least two singers (`ttm:agent` of type `person`); the first one to
   * sing, and any group, keep the usual side.
   */
  side?: "end";
  /**
   * The singer an LRC line is marked with (`v1:`, `v2:`, `v1000:`), when
   * the file marks them. Lines on one stamp join a group only with the
   * same singer or none ({@link groupSharedStamps}): another singer on
   * the stamp is a duet, not a translation.
   */
  agent?: string;
  /**
   * Lines the LRC stamped at the same time as this one, in file order:
   * an original's translation, a romanization, a third language (#821).
   * Musixmatch translations arrive the same way, each under its original.
   * Written by whoever made the file, so always shown, under the line and
   * lit with it — unlike `translation` / `romanization`, which belong to
   * the TTML document and to the localization toggle. Set only by
   * {@link groupSharedStamps}.
   */
  companions?: string[];
}

/**
 * A stretch with nothing to sing: before the first line, or between two
 * lines that the document says end and begin that far apart.
 */
export interface LyricsInterlude {
  /** The line the interlude follows; `-1` for the intro. */
  afterIndex: number;
  startMs: number;
  endMs: number;
}

/** How long a silence must last to be shown as an interlude. */
export const INTERLUDE_MIN_MS = 4000;

/**
 * The interludes of a synced lyric. A gap between two lines counts only
 * when the document gives the first line's end: a format without ends
 * (plain LRC) has each line run until the next once parsed, so it shows
 * no gap between lines — only its intro, which every synced format
 * measures.
 */
export function findInterludes(
  lines: LyricsLine[],
  minMs = INTERLUDE_MIN_MS,
): LyricsInterlude[] {
  const out: LyricsInterlude[] = [];
  if (lines.length === 0) return out;
  if (lines[0].timeMs >= minMs) {
    out.push({ afterIndex: -1, startMs: 0, endMs: lines[0].timeMs });
  }
  // Duet lines overlap, so an earlier line can still be sounding when a
  // later one has ended: measure from the latest end so far.
  let reach = -1;
  for (let i = 0; i + 1 < lines.length; i += 1) {
    const end = lineEndMs(lines[i]);
    if (end < 0) continue;
    reach = Math.max(reach, end);
    const next = lines[i + 1].timeMs;
    if (next - reach >= minMs) {
      out.push({ afterIndex: i, startMs: reach, endMs: next });
    }
  }
  return out;
}

/** The last moment anything in the line is sung, its background included. */
function lineEndMs(line: LyricsLine): number {
  let end = line.endMs;
  for (const word of line.background?.words ?? []) {
    end = Math.max(end, word.endMs);
  }
  return end;
}

/** Backwards-compatible alias used across the panel + fullscreen views. */
export type LrcLine = LyricsLine;

/**
 * Scripts written without spaces between words: Han ideographs (with
 * their radicals and extensions), kana, CJK symbols and punctuation, and
 * the full- and half-width forms. Hangul is not among them — Korean puts
 * a space between its words.
 */
const UNSPACED_SCRIPT =
  /[\u2e80-\u2fdf\u3000-\u30ff\u31f0-\u31ff\u3400-\u4dbf\u4e00-\u9fff\uf900-\ufaff\ufe30-\ufe4f\uff00-\uffef\u{20000}-\u{3134f}]/u;

/** Punctuation written against the word before it: `,` `.` `!` `)` `\u00bb`\u2026 */
const CLOSING_PUNCTUATION = /[\p{Pe}\p{Pf},.!?;:%\u2026]/u;

/** Punctuation written against the word after it: `(` `\u00ab` `\u00bf`\u2026 */
const OPENING_PUNCTUATION = /[\p{Ps}\p{Pi}\u00bf\u00a1]/u;

/**
 * Whitespace that collapses when drawn: an ordinary space, a tab, a line
 * break. A wide or non-breaking space (U+3000, U+00A0) does not: it is
 * part of the text it sits in, drawn at its own width inside the word.
 */
const COLLAPSIBLE_SPACE = /[ \t\n\r]/u;

/**
 * A gap between two words that have something to show, with what lies in
 * it: the last character of the first, the first of the second, and any
 * words of nothing but spaces between them. A word of spaces is never a
 * word of its own: before the first word or after the last (a stamp
 * closing the line) it borders no gap.
 */
interface WordGap {
  /** The word before the gap. */
  from: number;
  /** The word after it. */
  to: number;
  edges: string;
}

function wordGaps(words: readonly LyricsWord[]): WordGap[] {
  const gaps: WordGap[] = [];
  let previous = -1;
  words.forEach((word, i) => {
    if (word.text.trim() === "") return;
    if (previous >= 0) {
      const between = words
        .slice(previous + 1, i)
        .map((w) => w.text)
        .join("");
      gaps.push({
        from: previous,
        to: i,
        edges: `${words[previous].text.slice(-1)}${between}${word.text.slice(0, 1)}`,
      });
    }
    previous = i;
  });
  return gaps;
}

/**
 * What goes between each timed word and the next, for every surface that
 * draws a line word by word — `""` or `" "`, one entry per word. {@link
 * joinWords} builds a line's text from the same rule, so a line reads the
 * same whether it is drawn word by word (the line being sung) or as text
 * (every other line).
 *
 * The source decides. Two words with an ordinary space between them —
 * at the end of the first, the start of the second, or in a word of
 * nothing but spaces between them — are separated by one space: that is
 * how a TTML document's whitespace between spans arrives (indentation
 * collapses to one space), and how Enhanced LRC writes `Hello <…>world`.
 * The separator goes just before the second word, after any word of
 * spaces, which draws as an empty box, so the gap stays one space. A wide
 * or non-breaking space is already drawn inside its word, so it gets no
 * second one. Two words with nothing between them are one word sung in
 * parts (`Hel` + `lo`) or two characters of a script that does not space
 * its words, and stay joined. The one source that leaves its spaces out,
 * Enhanced LRC, has them filled in when it is parsed
 * ({@link spaceUnspacedLine}).
 */
export function wordSeparators(words: readonly LyricsWord[]): string[] {
  const separators = words.map(() => "");
  for (const gap of wordGaps(words)) {
    if (COLLAPSIBLE_SPACE.test(gap.edges)) separators[gap.to - 1] = " ";
  }
  return separators;
}

/**
 * Give an Enhanced LRC line the spaces its source left out, in the words
 * themselves, so every reader of them sees the same thing.
 *
 * Some Enhanced LRC sources write `<…>Hello<…>world`, with no space
 * anywhere in the line; a Chinese or Japanese line timed per character
 * has none either, and wants none. A line with any space between its
 * words has said where they go and is left as it is. Only a line with
 * none is spaced by script: a space between two words, except where
 * either side is Han or kana, which are not spaced in writing, and
 * around punctuation timed as a word of its own, which sticks to its
 * neighbour (`Hello` + `,` + `world` is `Hello, world`). TTML is never
 * guessed at: a document writes the whitespace between its spans, so two
 * spans with none between them are one word (`Hel` + `lo`).
 */
function spaceUnspacedLine(words: LyricsWord[]): void {
  const gaps = wordGaps(words);
  if (gaps.some((gap) => /\s/u.test(gap.edges))) return;
  for (const gap of gaps) {
    const before = Array.from(words[gap.from].text).pop() ?? "";
    const after = Array.from(words[gap.to].text)[0] ?? "";
    if (
      !UNSPACED_SCRIPT.test(before) &&
      !UNSPACED_SCRIPT.test(after) &&
      !OPENING_PUNCTUATION.test(before) &&
      !CLOSING_PUNCTUATION.test(after)
    ) {
      words[gap.from].text += " ";
    }
  }
}

/** A word-timed line's text, spaced by {@link wordSeparators}. */
export function joinWords(words: readonly LyricsWord[]): string {
  const separators = wordSeparators(words);
  return words
    .map((word, i) => word.text + separators[i])
    .join("")
    .replace(/[ \t\n\r]+/gu, " ")
    .trim();
}

const LRC_LINE_STAMP_RE = /\[(\d{1,3}):(\d{1,2})(?:[.:](\d{1,3}))?\]/g;
const LRC_WORD_STAMP_RE = /<(\d{1,3}):(\d{1,2})(?:[.:](\d{1,3}))?>/g;
/**
 * The stamps a line opens with: several when it repeats, with `[bg: … ]`
 * parts between them or not.
 */
const LRC_OPENING_STAMPS_RE =
  /^(?:\s*(?:\[bg:[^[\]]*\]\s*)*\[\d{1,3}:\d{1,2}(?:[.:]\d{1,3})?\])+/;
/** The word stamp closing a line: where its last word ends. */
const LRC_CLOSING_WORD_STAMP_RE = /<(\d{1,3}):(\d{1,2})(?:[.:](\d{1,3}))?>\s*$/;
/** A stamp in brackets with text after it, other than another stamp. */
const LRC_BRACKET_WORD_RE =
  /\[\d{1,3}:\d{1,2}(?:[.:]\d{1,3})?\]\s*(?!\s|$|\[\d{1,3}:\d{1,2}(?:[.:]\d{1,3})?\])/;

/** `mm:ss(.xx|:xx)?` → ms. Pads fractions to 3 digits then truncates. */
function lrcStampToMs(
  minutes: string,
  seconds: string,
  fraction?: string,
): number {
  const m = Number(minutes);
  const s = Number(seconds);
  const fracMs = Number((fraction ?? "0").padEnd(3, "0").slice(0, 3));
  return m * 60_000 + s * 1000 + fracMs;
}

/**
 * One line of an LRC file as first read: a stamped line, its text with
 * the `[bg: … ]` parts taken out, and those parts; or `[bg: … ]` on a
 * line of its own, which has no stamp. `endMs` is where a stamp closing
 * the line says it ends, and `bracketed` whether its words are stamped in
 * brackets.
 */
type LrcRow =
  | {
      stamps: number[];
      body: string;
      background: string[];
      endMs?: number;
      bracketed: boolean;
    }
  | { stamps: null; background: string[] };

/**
 * Backing vocals the way files converted from a TTML write them:
 * `[bg:<00:13.10>ooh <00:13.90>]`, on a line of their own after the line
 * they are sung over, or inside it. One left open is text.
 */
function takeLrcBackground(text: string): { text: string; parts: string[] } {
  const parts: string[] = [];
  let kept = "";
  let rest = text;
  for (;;) {
    const open = rest.indexOf("[bg:");
    if (open < 0) break;
    const close = rest.indexOf("]", open);
    if (close < 0) break;
    kept += rest.slice(0, open);
    parts.push(rest.slice(open + 4, close).trim());
    rest = rest.slice(close + 1);
  }
  // The space that set a part off from the words is not one of theirs.
  return { text: parts.length > 0 ? (kept + rest).trimEnd() : text, parts };
}

/**
 * A row's word stamps written `<mm:ss.xx>`, whichever brackets its source
 * used. Some write them as the line stamps are,
 * `[00:01.00]la[00:01.50]la[00:02.00]`: read as line stamps, the line was
 * shown once for each of them. Past the stamps a row opens with, one in
 * brackets is a word stamp; with no word after any of them, they only say
 * where the line ends (`endMs`) and leave the text. The core reader
 * (`angle_word_stamps` in `lyrics::lrc`) follows the same rule.
 */
function angleWordStamps(raw: string): {
  raw: string;
  endMs?: number;
  bracketed: boolean;
} {
  const opening = LRC_OPENING_STAMPS_RE.exec(raw)?.[0];
  if (opening === undefined) return { raw, bracketed: false };
  const body = raw.slice(opening.length);
  if (LRC_BRACKET_WORD_RE.test(body)) {
    return {
      raw:
        opening +
        body.replace(LRC_LINE_STAMP_RE, (stamp) => `<${stamp.slice(1, -1)}>`),
      bracketed: true,
    };
  }
  const closing = Array.from(body.matchAll(LRC_LINE_STAMP_RE)).pop();
  if (!closing) return { raw, bracketed: false };
  return {
    raw: opening + body.replace(LRC_LINE_STAMP_RE, ""),
    endMs: lrcStampToMs(closing[1], closing[2], closing[3]),
    bracketed: false,
  };
}

function readLrcRows(content: string): LrcRow[] {
  const rows: LrcRow[] = [];
  for (const row of content.split(/\r?\n/)) {
    const { raw, endMs, bracketed } = angleWordStamps(row);
    LRC_LINE_STAMP_RE.lastIndex = 0;
    const stamps: number[] = [];
    let m: RegExpExecArray | null;
    while ((m = LRC_LINE_STAMP_RE.exec(raw)) !== null) {
      stamps.push(lrcStampToMs(m[1], m[2], m[3]));
    }
    const { text, parts } = takeLrcBackground(
      raw.replace(LRC_LINE_STAMP_RE, ""),
    );
    if (stamps.length > 0) {
      const closing = LRC_CLOSING_WORD_STAMP_RE.exec(text);
      rows.push({
        stamps,
        body: text,
        background: parts,
        endMs: closing
          ? lrcStampToMs(closing[1], closing[2], closing[3])
          : endMs,
        bracketed,
      });
    } else if (parts.length > 0 && text.trim() === "") {
      rows.push({ stamps: null, background: parts });
    }
  }
  return rows;
}

/**
 * A singer's marker opening a line's text, as files converted from a
 * TTML write its `ttm:agent`: `v` and one to four digits and a colon
 * (`v1:`, `v1000:`), before the first word stamp.
 */
const LRC_VOICE_RE = /^\s*(v\d{1,4}):\s*/;

/**
 * The singer of each stamped row, and its text without the marker.
 *
 * A marker right before a word stamp is one wherever it is — no lyric is
 * written that way — and so is one in a line whose words are stamped in
 * brackets, where the first word has no stamp of its own. Otherwise only when the file marks its singers
 * throughout, at least half of its lines with text (a translation on its
 * original's stamp carries none): a plain lyric may open on `v2:` once,
 * a file does not on every other line by chance. The core reader
 * (`lyrics::lrc`) follows the same rule.
 */
function readLrcVoices(
  rows: LrcRow[],
): Array<{ agent: string | null; body: string }> {
  let sung = 0;
  let marked = 0;
  for (const row of rows) {
    if (row.stamps === null || row.body.trim() === "") continue;
    sung += 1;
    if (LRC_VOICE_RE.test(row.body)) marked += 1;
  }
  const throughout = marked > 0 && marked * 2 >= sung;
  return rows.map((row) => {
    if (row.stamps === null) return { agent: null, body: "" };
    const match = LRC_VOICE_RE.exec(row.body);
    if (!match) return { agent: null, body: row.body };
    const rest = row.body.slice(match[0].length);
    LRC_WORD_STAMP_RE.lastIndex = 0;
    const stamp = LRC_WORD_STAMP_RE.exec(rest);
    return throughout || stamp?.index === 0 || (stamp && row.bracketed)
      ? { agent: match[1], body: rest }
      : { agent: null, body: row.body };
  });
}

/**
 * A word stamp moved to a copy of its line, never before the song starts:
 * a line can be stamped earlier than the time its words were written for.
 */
function shiftedStamp(ms: number, shift: number): number {
  return Math.max(0, ms + shift);
}

/**
 * The backing vocals of `[bg: … ]` parts. Word-stamped like a line, each
 * word ends where the next stamp is, the last at its own start when no
 * stamp closes it; a part with text outside its stamps leaves the whole
 * as text only, as {@link ttmlBackground} does with an untimed span.
 * `shift` moves the words to a copy of a line stamped at several times,
 * as its own words are.
 */
function lrcBackground(
  parts: string[],
  shift: number,
): LyricsReading | undefined {
  const timed = parts.map((part) => {
    const stamps = Array.from(part.matchAll(LRC_WORD_STAMP_RE));
    if (stamps.length === 0 || part.slice(0, stamps[0].index).trim() !== "") {
      return undefined;
    }
    const words: LyricsWord[] = [];
    stamps.forEach((stamp, i) => {
      const next = stamps[i + 1];
      const text = part.slice(
        stamp.index + stamp[0].length,
        next ? next.index : part.length,
      );
      if (text.trim() === "") return;
      const timeMs = shiftedStamp(
        lrcStampToMs(stamp[1], stamp[2], stamp[3]),
        shift,
      );
      words.push({
        timeMs,
        endMs: next
          ? shiftedStamp(lrcStampToMs(next[1], next[2], next[3]), shift)
          : timeMs,
        text,
      });
    });
    return words.length > 0 ? words : undefined;
  });
  if (timed.every((words) => words !== undefined)) {
    // Sorted, since two parts can overlap. Two parts are never one word:
    // where one hands over to another, the word before takes a trailing
    // space, as in `ttmlBackground`.
    const tagged = timed
      .flatMap((part, from) => part!.map((word) => ({ word, from })))
      .sort((a, b) => a.word.timeMs - b.word.timeMs);
    tagged.forEach((entry, i) => {
      const next = tagged[i + 1];
      if (next && next.from !== entry.from && !/\s$/.test(entry.word.text)) {
        entry.word.text += " ";
      }
    });
    const words = tagged.map((entry) => entry.word);
    const text = joinWords(words);
    return text ? { text, words } : undefined;
  }
  const text = parts
    .map((part) => part.replace(LRC_WORD_STAMP_RE, "").replace(/\s+/g, " "))
    .map((part) => part.trim())
    .filter(Boolean)
    .join(" ");
  return text ? { text } : undefined;
}

/**
 * Lay the singers and the backing vocals of an LRC file on its lines,
 * which `build` made from each stamped row with text (one per stamp, in
 * row order). Backing vocals alone — on a line of their own, or stamped
 * with nothing else — are sung over the line before, or the first line
 * when none came before; a translation on that line's stamp (no singer,
 * no word stamp) is not the line before, as it is folded into the line
 * it translates. The voices take their sides as a TTML duet's
 * do: from `v1000` an ensemble, as TTML numbers them, which keeps the
 * usual side.
 */
function voicedLrcLines(
  content: string,
  build: (body: string, stamps: number[]) => LyricsLine[],
): LyricsLine[] {
  const rows = readLrcRows(content);
  const voices = readLrcVoices(rows);
  const lines: LyricsLine[] = [];
  const agentOf: Array<string | null> = [];
  const partsOf: string[][] = [];
  const shiftOf: number[] = [];
  let last: number[] = [];
  let lastStamps: number[] = [];
  let lastAgent: string | null = null;
  const pending: string[] = [];
  // Every copy of the first line with text, where backing vocals read
  // before any line go.
  const firstSung: number[] = [];
  rows.forEach((row, r) => {
    const { agent, body } = voices[r];
    if (row.stamps === null || (body.trim() === "" && row.background.length)) {
      if (last.length === 0) pending.push(...row.background);
      for (const i of last) partsOf[i].push(...row.background);
      return;
    }
    // An empty stamp ends the line before, and a translation follows it
    // (no other singer, no word stamp, on its stamps: what
    // `groupSharedStamps` folds into it): backing vocals after either
    // are still that line's.
    LRC_WORD_STAMP_RE.lastIndex = 0;
    const translation =
      (agent === null || agent === lastAgent) &&
      !LRC_WORD_STAMP_RE.test(body) &&
      row.stamps.every((stamp) => lastStamps.includes(stamp));
    const owns = body.trim() !== "" && !translation;
    if (owns) {
      last = [];
      lastStamps = row.stamps;
      lastAgent = agent;
    }
    const opens = firstSung.length === 0 && body.trim() !== "";
    for (const line of build(body, row.stamps)) {
      if (owns) last.push(lines.length);
      if (opens) firstSung.push(lines.length);
      if (agent !== null && body.trim() !== "") line.agent = agent;
      if (row.endMs !== undefined && line.endMs < 0) {
        const end = shiftedStamp(row.endMs, line.timeMs - row.stamps[0]);
        // One before a word starts is stale: that word would never light.
        const stale = line.words?.some((word) => word.timeMs > end) ?? false;
        if (end > line.timeMs && !stale) line.endMs = end;
      }
      lines.push(line);
      agentOf.push(body.trim() === "" ? null : agent);
      partsOf.push([...row.background]);
      shiftOf.push(line.timeMs - row.stamps[0]);
    }
  });
  for (const i of firstSung) partsOf[i].unshift(...pending);
  lines.forEach((line, i) => {
    const background = lrcBackground(partsOf[i], shiftOf[i]);
    if (background) line.background = background;
  });
  const persons = new Set(
    agentOf.filter(
      (agent): agent is string => !!agent && Number(agent.slice(1)) < 1000,
    ),
  );
  assignDuetSides(
    lines,
    agentOf,
    lines.map((line) => line.timeMs),
    persons,
  );
  lines.sort((a, b) => a.timeMs - b.timeMs);
  return fillEndTimestamps(lines).map(overBackground);
}

/**
 * Parse LRC, plain or Enhanced
 * (`[mm:ss.xx]La <mm:ss.xx>nuit <mm:ss.xx>tombe`), into a sorted list of
 * `LyricsLine`. Lines without a timestamp are dropped; a text line opening
 * with several of them yields as many entries. Returns an empty array when
 * no stamps are found — the caller should fall back to plain rendering.
 * Each line keeps its line-level `timeMs` and gets a `words[]` array
 * with one entry per `<mm:ss.xx>word` token (in brackets too, see
 * {@link angleWordStamps}); a line with no word stamp has no `words`.
 *
 * One reader for both, as in the core: lyrics stored as plain LRC before
 * word stamps in brackets were known are read as what they are.
 *
 * A file converted from a TTML marks who sings each line and the backing
 * vocals sung over it (`[00:12.34]v2:<00:12.34>la …`, then
 * `[bg:<00:13.10>ooh <00:13.90>]`): the second singer's lines take the
 * other side, `side: "end"`, and the backing vocals become the line's
 * `background`, as a TTML document's do. Neither stays in the text.
 */
export function parseLrc(content: string): LyricsLine[] {
  return voicedLrcLines(content, (body, lineStamps) => {
    const lines: LyricsLine[] = [];
    LRC_WORD_STAMP_RE.lastIndex = 0;
    const wordStamps: Array<{ at: number; timeMs: number }> = [];
    let wm: RegExpExecArray | null;
    while ((wm = LRC_WORD_STAMP_RE.exec(body)) !== null) {
      wordStamps.push({
        at: wm.index,
        timeMs: lrcStampToMs(wm[1], wm[2], wm[3]),
      });
    }

    if (wordStamps.length === 0) {
      // Plain LRC line — keep the text as-is.
      const text = body.trim();
      for (const timeMs of lineStamps) {
        lines.push({ timeMs, endMs: -1, text });
      }
      return lines;
    }

    // Slice the body between consecutive word stamps to recover the
    // word text. The slice from `wordStamps[i]` end to the next stamp
    // start is the displayed word.
    const built: LyricsWord[] = [];

    // Any text before the first inline word stamp is sung at the
    // line's own timestamp — common when a tool emits
    // `[mm:ss]First <mm:ss>second`. Treat it as a virtual leading
    // word; its timeMs is rewritten per-duplicate-line in the loop
    // below so that `[00:01][00:30]Hello <00:31>world` doesn't make
    // every clone inherit the same first-word time.
    const prefix = body.slice(0, wordStamps[0].at);
    const hasPrefix = prefix.length > 0 && prefix.trim().length > 0;
    if (hasPrefix) {
      built.push({
        timeMs: -1, // placeholder, set per-line below
        endMs: wordStamps[0].timeMs,
        text: prefix,
      });
    }

    for (let i = 0; i < wordStamps.length; i += 1) {
      const start =
        wordStamps[i].at + matchedStampLength(body, wordStamps[i].at);
      const end =
        i + 1 < wordStamps.length ? wordStamps[i + 1].at : body.length;
      built.push({
        timeMs: wordStamps[i].timeMs,
        endMs: i + 1 < wordStamps.length ? wordStamps[i + 1].timeMs : -1,
        text: body.slice(start, end),
      });
    }

    // A closing stamp before a word begins is stale: kept, it would take
    // over from the last word at once, which would never light.
    const closing = built[built.length - 1];
    const sung = built.slice(0, -1);
    if (
      closing.text.trim() === "" &&
      sung.some(
        (w) => (w.timeMs < 0 ? lineStamps[0] : w.timeMs) > closing.timeMs,
      )
    ) {
      built.pop();
      sung[sung.length - 1].endMs = -1;
    }

    // Drop trailing empty segments without timing (artefact of a
    // trailing space after the last stamp).
    const words = built.filter((w) => w.text.length > 0 || w.timeMs >= 0);
    spaceUnspacedLine(words);
    const text = joinWords(words);

    // Deep-clone the words array per line entry so `fillEndTimestamps`
    // can mutate each independently. A line stamped at several times
    // repeats its word stamps relative to the first, as the core reader
    // takes them; for prefix-bearing lines, the virtual first word
    // inherits the current line stamp instead of a shared placeholder.
    for (const timeMs of lineStamps) {
      const shift = timeMs - lineStamps[0];
      const clonedWords = words.map((w, idx) => ({
        ...w,
        timeMs: hasPrefix && idx === 0 ? timeMs : shiftedStamp(w.timeMs, shift),
        endMs: w.endMs >= 0 ? shiftedStamp(w.endMs, shift) : w.endMs,
      }));
      lines.push({ timeMs, endMs: -1, text, words: clonedWords });
    }
    return lines;
  });
}

/** Length of the `<mm:ss(.xx)?>` token starting at `at` in `body`. */
function matchedStampLength(body: string, at: number): number {
  const close = body.indexOf(">", at);
  return close < 0 ? 0 : close - at + 1;
}

/**
 * An element's name without its namespace prefix.
 *
 * `localName` is the right question to ask of an XML document, and
 * `getElementsByTagName` is the wrong one: it matches the QUALIFIED
 * name, so it finds `<translation>` and misses `<itunes:translation>`
 * even though they are the same element. Lowercased as a courtesy to
 * the HTML-ish documents users import by hand; XML itself is
 * case-sensitive, and TTML spells these lowercase.
 */
function localNameOf(el: Element): string {
  return withoutPrefix(el.localName || el.tagName);
}

/**
 * `name` lowercased, without any `prefix:`. A browser's XML parser
 * already strips the prefix from `localName`; not every DOM does, and
 * one that keeps it would make every prefixed name look unknown.
 */
function withoutPrefix(name: string): string {
  return name.slice(name.lastIndexOf(":") + 1).toLowerCase();
}

/** Every descendant with this local name, prefix or not. */
function byLocalName(root: Element | Document, local: string): Element[] {
  return Array.from(root.getElementsByTagName("*")).filter(
    (el) => localNameOf(el) === local,
  );
}

/**
 * The value of `el`'s attribute with this local name, whatever its
 * prefix, or `null`.
 *
 * Line keys and timing sit in a private namespace that depends on who
 * wrote the document: Apple's own is `itunes:key`, while a document
 * relayed from elsewhere declares its own (`lrc:key`). Reading by
 * namespace URI or by one prefix silently loses every localization of
 * the second kind — the lines still parse, only the romanization never
 * attaches.
 */
function attrByLocalName(el: Element, local: string): string | null {
  for (const attr of Array.from(el.attributes)) {
    if (withoutPrefix(attr.localName || attr.name) === local) {
      return attr.value;
    }
  }
  return null;
}

/** A `<span ttm:role="x-bg">`: background vocals, not a word of the lead. */
function isBackgroundSpan(el: Element): boolean {
  return localNameOf(el) === "span" && attrByLocalName(el, "role") === "x-bg";
}

/**
 * The direct `<span>` children of `el` as karaoke words, or `undefined`
 * when it has none.
 *
 * Nested spans are folded into their parent's text — TTML allows
 * `<span>` inside `<span>` for char-level timing, which we don't
 * animate. Shared by the lines themselves, their transliterated twins,
 * which Apple gives the same shape, and their background vocals. A
 * background span is never a word of the line holding it: it is read
 * on its own ({@link LyricsLine.background}).
 */
function ttmlWords(el: Element): LyricsWord[] | undefined {
  const words: LyricsWord[] = [];
  for (const child of Array.from(el.children)) {
    if (localNameOf(child) !== "span" || isBackgroundSpan(child)) continue;
    const begin = parseTtmlTime(child.getAttribute("begin"));
    if (begin < 0) continue;
    const end = parseTtmlTime(child.getAttribute("end"));
    // Re-attach what sits between this span and the next, so words
    // render with their natural spacing. Normalised rather than
    // replaced by a fixed space: the usual case is XML indentation,
    // which collapses to exactly that anyway, but a document that puts
    // punctuation between the spans instead of inside them would
    // otherwise lose it. Only XML's own whitespace collapses: a wide
    // (U+3000) or no-break space is a character of the line and keeps
    // its width.
    const raw = (child.textContent ?? "").replace(/[ \t\n\r]+/g, " ");
    const next = child.nextSibling;
    const trailing =
      next?.nodeType === Node.TEXT_NODE
        ? (next.textContent ?? "").replace(/[ \t\n\r]+/g, " ")
        : "";
    words.push({
      timeMs: begin,
      endMs: end >= 0 ? end : -1,
      text: raw + trailing,
    });
  }
  return words.length > 0 ? words : undefined;
}

/**
 * Whether two readings of a line say the same thing.
 *
 * Apple localizes every line of a song, including the ones already in
 * the target script or language: in a Korean song, an English line
 * comes back transliterated as itself and translated to English as
 * itself. Shown, that is a line printed twice — and worse than a plain
 * duplicate when the syllable split differs from the word split, since
 * the eye reads a discrepancy where there is none. Apple Music hides
 * these, and so do we.
 *
 * Spacing is ignored precisely because the split is where the two
 * disagree; case is ignored because neither a transliterator nor a
 * translator has reason to preserve it.
 */
export function saysTheSameThing(one: string, other: string): boolean {
  const strip = (value: string) => value.replace(/\s+/g, "").toLowerCase();
  return strip(one) === strip(other);
}

/**
 * The romanization to actually attach to a line, or `undefined`.
 *
 * Two things can be wrong with one, and they cost different amounts.
 *
 * It may say nothing the line does not already say — Apple localizes
 * every line, including those already in Latin script, so those come
 * back as themselves. Printed under the line that is a duplicate, and a
 * near-duplicate whenever the syllable split differs from the word
 * split, where the eye reads a discrepancy that is not there. Nothing
 * is lost by dropping it entirely.
 *
 * Or its word split may not match the line's. Measured on a full Apple
 * document it always matches — same count, same bounds — but nothing
 * upstream promises it, and pairing words up as far as they go would
 * put the highlight on the wrong one, which reads as a broken
 * transliteration rather than a missing feature. That costs the split
 * only: the text still reads correctly under the line, so it is kept
 * unsplit rather than thrown away.
 */
export function usableRomanization(
  romanized: LyricsReading | undefined,
  words: LyricsWord[] | undefined,
  text: string,
): LyricsReading | undefined {
  if (!romanized || saysTheSameThing(romanized.text, text)) return undefined;
  if (!romanized.words) return romanized;
  if (words && romanized.words.length === words.length) return romanized;
  return { text: romanized.text };
}

interface ParsedLocalizations {
  translationByKey: Map<string, string>;
  romanizationByKey: Map<string, LyricsReading>;
}

/**
 * Read the `<translations>` and `<transliterations>` Apple hides in
 * `<head>`, keyed by the line key each entry points at.
 *
 * Both are optional, and a document that asked for neither still
 * carries an empty `<translations>` container — so absence is the
 * normal case, not an error.
 *
 * Only the FIRST of each is read, and within it the first entry per
 * line key. Apple returns one container per request because the
 * language is chosen in the call; a document carrying several would
 * need the user to pick one, which is a question this parser has no way
 * to ask. The per-key half of the rule matters less but has to agree
 * with it: `Map.set` alone would keep the LAST entry for a duplicated
 * key, which is the opposite policy in the same function.
 */
function readTtmlLocalizations(doc: Document): ParsedLocalizations {
  const translationByKey = new Map<string, string>();
  const romanizationByKey = new Map<string, LyricsReading>();

  const translation = byLocalName(doc, "translation")[0];
  if (translation) {
    for (const entry of byLocalName(translation, "text")) {
      const key = entry.getAttribute("for");
      const text = (entry.textContent ?? "").replace(/\s+/g, " ").trim();
      // First entry wins, matching the "first container wins" rule
      // above. Nothing should point two entries at one line, but
      // `Map.set` would silently keep the last, which is the opposite
      // policy in the same function.
      if (key && text && !translationByKey.has(key)) {
        translationByKey.set(key, text);
      }
    }
  }

  const transliteration = byLocalName(doc, "transliteration")[0];
  if (transliteration) {
    for (const entry of byLocalName(transliteration, "text")) {
      const key = entry.getAttribute("for");
      if (!key) continue;
      // Spans are how a word-timed document splits the reading, and a
      // line-timed one has none. Keep the text either way: it reads
      // perfectly well under the line, it just cannot be highlighted
      // word by word — which is equally true of the line above it in
      // such a document.
      const words = ttmlWords(entry);
      const text = words
        ? joinWords(words)
        : (entry.textContent ?? "").replace(/\s+/g, " ").trim();
      if (text && !romanizationByKey.has(key)) {
        romanizationByKey.set(key, { text, words });
      }
    }
  }

  return { translationByKey, romanizationByKey };
}

/**
 * The text of a TTML document none of whose lines carries a `begin`,
 * as plain lyrics: one line per `<p>`, a blank line between the `<div>`
 * stanzas that hold them. `null` when the document does not parse, is
 * not rooted at `<tt>`, or has no text in its lines.
 *
 * Apple serves lyrics it has no timing for this way
 * (`itunes:timing="None"`). {@link parseTtml} skips every untimed line,
 * so such a document parsed to nothing, and every surface that falls
 * back to the raw content for unsynced lyrics showed the XML itself.
 *
 * The root check matters because the backend's format sniff accepts any
 * content opening with `<?xml`: an XHTML error page labelled `ttml` would
 * otherwise have its paragraphs shown as lyrics.
 */
function untimedTtmlText(content: string): string | null {
  if (typeof DOMParser === "undefined") return null;
  const doc = new DOMParser().parseFromString(content, "application/xml");
  if (doc.querySelector("parsererror")) return null;
  if (localNameOf(doc.documentElement) !== "tt") return null;
  const stanzas: string[][] = [];
  let stanzaOf: Element | null = null;
  for (const p of byLocalName(doc, "p")) {
    const text = (p.textContent ?? "").replace(/\s+/g, " ").trim();
    if (!text) continue;
    let div: Element | null = p.parentElement;
    while (div && localNameOf(div) !== "div") div = div.parentElement;
    if (stanzas.length === 0 || div !== stanzaOf) {
      stanzas.push([]);
      stanzaOf = div;
    }
    stanzas[stanzas.length - 1].push(text);
  }
  if (stanzas.length === 0) return null;
  return stanzas.map((lines) => lines.join("\n")).join("\n\n");
}

/**
 * Every payload the backend returns passes through here before a surface
 * sees it. A TTML document with no timed line is handed on as the plain
 * text it is, so the panel, the immersive view, the mini-player and the
 * editor all read it as unsynced lyrics instead of each rendering the
 * markup. The stored document is untouched: a timed TTML, or one this
 * cannot read, goes through as it came.
 */
function showableLyrics<T extends LyricsPayload | null>(payload: T): T {
  if (!payload || payload.format !== "ttml") return payload;
  if (parseTtml(payload.content).length > 0) return payload;
  const text = untimedTtmlText(payload.content);
  if (text === null) return payload;
  return { ...payload, format: "plain", content: text };
}

/** `el`'s text without that of the `exclude`d children, whitespace collapsed. */
function textOutside(el: Element, exclude: Element[]): string {
  let text = "";
  for (const node of Array.from(el.childNodes)) {
    if (!exclude.includes(node as Element)) text += node.textContent ?? "";
  }
  return text.replace(/\s+/g, " ").trim();
}

/**
 * The background vocals a line's `<span ttm:role="x-bg">`s hold, if any,
 * as one reading: a line can carry several — one before the lead and one
 * after it — and they are drawn together under it, in the order sung.
 * Words are kept only when every span has them, so a highlight never
 * skips a part that has no timing.
 */
function ttmlBackground(spans: Element[]): LyricsReading | undefined {
  // Put the spans in the order sung once, and build the text and the
  // words from that same order: a highlight walking one order over a
  // text written in another would light the wrong part. Only the timed
  // spans are reordered, among the places timed spans held; a span with
  // no timing keeps its place in the document.
  const inDocument = spans.map((span) => {
    const words = ttmlWords(span);
    const begin =
      words?.[0]?.timeMs ?? parseTtmlTime(span.getAttribute("begin"));
    return { span, words, begin };
  });
  const bySung = inDocument
    .filter((part) => part.begin >= 0)
    .sort((a, b) => a.begin - b.begin);
  let next = 0;
  const parts = inDocument.map((part) =>
    part.begin >= 0 ? bySung[next++] : part,
  );
  const timed = parts.every((part) => part.words !== undefined);
  let words: LyricsWord[] | undefined;
  let text: string;
  if (timed) {
    // Every word timed: they are sorted themselves, since two spans can
    // overlap, and the active-word lookup walks them in time order. Where
    // one span hands over to another, the word before the handover takes
    // a trailing space: two parts are never one word, and a word that
    // carries its space is drawn spaced everywhere (`wordSeparators`).
    const tagged = parts
      .flatMap((part, span) => part.words!.map((word) => ({ word, span })))
      .sort((a, b) => a.word.timeMs - b.word.timeMs);
    tagged.forEach((entry, i) => {
      const next = tagged[i + 1];
      if (next && next.span !== entry.span && !/\s$/.test(entry.word.text)) {
        entry.word.text += " ";
      }
    });
    words = tagged.map((entry) => entry.word);
    text = joinWords(words);
  } else {
    text = parts
      .map((part) =>
        part.words
          ? joinWords(part.words)
          : (part.span.textContent ?? "").replace(/\s+/g, " ").trim(),
      )
      .filter(Boolean)
      .join(" ");
  }
  if (!text) return undefined;
  // A background word that states no end runs to the next one, and the
  // last to the end of the last stated one: they are highlighted from
  // the clock, and a `-1` would keep a word lit for the rest of the line.
  if (words) {
    for (let i = 0; i < words.length; i += 1) {
      if (words[i].endMs >= 0) continue;
      words[i].endMs =
        i + 1 < words.length ? words[i + 1].timeMs : words[i].timeMs;
    }
  }
  return { text, words };
}

/**
 * The ids of the singers the document declares (`<ttm:agent
 * type="person" xml:id="v1"/>` in its head). A `group` agent — "all
 * together" — is not one.
 */
function ttmlPersonAgents(doc: Document): Set<string> {
  const ids = new Set<string>();
  for (const agent of byLocalName(doc, "agent")) {
    const id = attrByLocalName(agent, "id");
    if (id && attrByLocalName(agent, "type") === "person") ids.add(id);
  }
  return ids;
}

/** Who sings `p`: its own `ttm:agent`, or the nearest ancestor's. */
function lineAgent(p: Element): string | null {
  for (let el: Element | null = p; el; el = el.parentElement) {
    const agent = attrByLocalName(el, "agent");
    if (agent) return agent;
  }
  return null;
}

/**
 * Mark the lines of the second voice of a duet. The singer heard first
 * keeps the usual side and every other singer takes the other one, as
 * Apple Music lays a duet out; lines sung together (a `group` agent) and
 * unattributed ones stay on the usual side. A document with a single
 * singer — the common case — is left untouched.
 *
 * "Heard first" is measured on each `<p>`'s own `begin` (`beginOf`), not
 * on the line's start: background vocals can move that earlier, and
 * they may belong to the other voice.
 */
function assignDuetSides(
  lines: LyricsLine[],
  agentOf: Array<string | null>,
  beginOf: number[],
  persons: Set<string>,
): void {
  const singing = new Set(
    agentOf.filter((agent): agent is string => !!agent && persons.has(agent)),
  );
  if (singing.size < 2) return;
  let first: string | null = null;
  let earliest = Infinity;
  lines.forEach((_line, i) => {
    const agent = agentOf[i];
    if (agent && persons.has(agent) && beginOf[i] < earliest) {
      earliest = beginOf[i];
      first = agent;
    }
  });
  lines.forEach((line, i) => {
    const agent = agentOf[i];
    if (agent && persons.has(agent) && agent !== first) line.side = "end";
  });
}

/**
 * Parse Apple-Music-style TTML. Walks `<p>` for lines and `<span>` for
 * words. `begin`/`end` accept `HH:MM:SS.mmm`, `MM:SS.mmm`, plain
 * seconds (`12.5s`), or a bare number of seconds.
 *
 * Char-level spans (TTML lets `<span>` nest inside `<span>`) are
 * collapsed into the outer word — we don't animate character-by-char
 * in v1.
 *
 * A `<span ttm:role="x-bg">` becomes the line's `background`, not one of
 * its words, and a document naming two singers marks the second one's
 * lines with `side: "end"`.
 *
 * Returns an empty array if the document has no parseable lines.
 */
export function parseTtml(content: string): LyricsLine[] {
  if (typeof window === "undefined" || typeof DOMParser === "undefined") {
    return [];
  }
  const doc = new DOMParser().parseFromString(content, "application/xml");
  if (doc.querySelector("parsererror")) return [];

  const localizations = readTtmlLocalizations(doc);
  const personAgents = ttmlPersonAgents(doc);
  const out: LyricsLine[] = [];
  // Parallel to `out`, until the sides are known: who sings each line,
  // and when its `<p>` says it begins.
  const agentOf: Array<string | null> = [];
  const beginOf: number[] = [];
  // By local name like everything else here. A document that prefixes
  // its TTML elements parsed to nothing before, so this loses no
  // behaviour — but a parser that understood prefixes for the
  // localizations and not for the lines they attach to would be the
  // kind of half-rule that reads as a bug later.
  const paragraphs = byLocalName(doc, "p");
  for (const p of paragraphs) {
    const lineBegin = parseTtmlTime(p.getAttribute("begin"));
    if (lineBegin < 0) continue;
    const lineEnd = parseTtmlTime(p.getAttribute("end"));

    const words = ttmlWords(p);
    const backgroundSpans = Array.from(p.children).filter(isBackgroundSpan);
    const text =
      words !== undefined ? joinWords(words) : textOutside(p, backgroundSpans);
    const background =
      backgroundSpans.length > 0 ? ttmlBackground(backgroundSpans) : undefined;

    if (!text && (!words || words.length === 0) && !background) continue;

    // The line starts with whatever is sung first, its own words or its
    // background vocals. Those can lead the line, and a `<p begin>` that
    // misses them would activate it late — after its first words had gone
    // by.
    const lineStart = Math.min(
      lineBegin,
      ...[
        ...(words ?? []).map((word) => word.timeMs),
        ...backgroundSpans.map((span) =>
          parseTtmlTime(span.getAttribute("begin")),
        ),
        ...(background?.words ?? []).map((word) => word.timeMs),
      ].filter((ms) => ms >= 0),
    );
    // And it ends with whatever is sung last. A background part can
    // outlast the `<p end>`; kept, that end lets an interlude after the
    // line start where the voices actually stop. Only a stated `<p end>`
    // is extended: without one the line runs to the next, and a
    // background end alone says nothing about when the lead stops.
    const lineStop =
      lineEnd < 0
        ? -1
        : Math.max(
            lineEnd,
            ...backgroundSpans
              .filter((span) => (span.textContent ?? "").trim() !== "")
              .map((span) => parseTtmlTime(span.getAttribute("end"))),
            ...(background?.words ?? []).map((word) => word.endMs),
          );
    // The lead's own last word still stops at `<p end>`: left open, it
    // would be closed at the line's end, and so stay lit while only the
    // background sings on.
    const lastWord = words?.[words.length - 1];
    if (lastWord && lastWord.endMs < 0 && lineEnd >= 0) {
      lastWord.endMs = lineEnd;
    }

    // Apple keys every line so its localizations can point back at it.
    // Joining on that key rather than on position is the whole reason
    // this is safe: a localized document may omit a line, and matching
    // by index would then shift every following translation onto the
    // wrong line without anything looking broken.
    const key = attrByLocalName(p, "key");
    const romanized = key
      ? localizations.romanizationByKey.get(key)
      : undefined;
    const translated = key
      ? localizations.translationByKey.get(key)
      : undefined;

    out.push({
      timeMs: lineStart,
      endMs: lineStop,
      leadEndMs: lineStop > lineEnd ? lineEnd : undefined,
      text,
      words,
      romanization: usableRomanization(romanized, words, text),
      translation:
        translated && !saysTheSameThing(translated, text)
          ? translated
          : undefined,
      background,
    });
    agentOf.push(lineAgent(p));
    beginOf.push(lineBegin);
  }

  assignDuetSides(out, agentOf, beginOf, personAgents);
  out.sort((a, b) => a.timeMs - b.timeMs);
  fillEndTimestamps(out);

  // Only now, because `fillEndTimestamps` closes the `endMs` a source
  // left open — on the line's own words, which it knows about, and not
  // on the romanization, which it does not. Copying the bounds after it
  // has run makes `LyricsReading`'s promise true by construction rather
  // than by trusting the document: the two are measured identical
  // anyway, so this changes no timing. It removes the way they could
  // quietly stop being identical.
  //
  // Nothing reads these bounds today — the rendering follows
  // `activeWordIndex`, computed from the line. They are here for
  // whatever gives the romanization its own progressive fill, which is
  // precisely the reader a leftover `-1` would bite.
  for (const line of out) {
    const romanized = line.romanization?.words;
    if (!romanized || !line.words || romanized.length !== line.words.length) {
      continue;
    }
    for (let i = 0; i < romanized.length; i += 1) {
      romanized[i].timeMs = line.words[i].timeMs;
      romanized[i].endMs = line.words[i].endMs;
    }
  }

  return out;
}

/**
 * Parse a TTML `begin`/`end` clock value into milliseconds. Accepts:
 *   - `HH:MM:SS.mmm`
 *   - `MM:SS.mmm` / `MM:SS`
 *   - `123.5s` (seconds, decimal allowed)
 *   - `1500ms`
 *   - bare seconds (`"5"` → 5000 ms)
 * Returns -1 for null / empty / unparseable input.
 */
function parseTtmlTime(value: string | null): number {
  if (value == null) return -1;
  const s = value.trim();
  if (!s) return -1;

  if (s.endsWith("ms")) {
    const n = Number(s.slice(0, -2));
    return Number.isFinite(n) ? Math.round(n) : -1;
  }
  if (s.endsWith("s")) {
    const n = Number(s.slice(0, -1));
    return Number.isFinite(n) ? Math.round(n * 1000) : -1;
  }

  if (s.includes(":")) {
    const parts = s.split(":");
    if (parts.length === 2) {
      const [mm, ss] = parts;
      const m = Number(mm);
      const sec = Number(ss);
      if (Number.isFinite(m) && Number.isFinite(sec)) {
        return Math.round(m * 60_000 + sec * 1000);
      }
      return -1;
    }
    if (parts.length === 3) {
      const [hh, mm, ss] = parts;
      const h = Number(hh);
      const m = Number(mm);
      const sec = Number(ss);
      if (Number.isFinite(h) && Number.isFinite(m) && Number.isFinite(sec)) {
        return Math.round(h * 3_600_000 + m * 60_000 + sec * 1000);
      }
      return -1;
    }
    return -1;
  }

  const n = Number(s);
  return Number.isFinite(n) ? Math.round(n * 1000) : -1;
}

/**
 * Fill each line's `endMs` with the next line's `timeMs` (and the last
 * word of each line gets the line's `endMs`). Pure helper used by every
 * parser so the karaoke view can interpolate without special-casing the
 * last entry.
 */
function fillEndTimestamps(lines: LyricsLine[]): LyricsLine[] {
  for (let i = 0; i < lines.length; i += 1) {
    if (lines[i].endMs < 0) {
      lines[i].endMs = i + 1 < lines.length ? lines[i + 1].timeMs : -1;
    }
    const words = lines[i].words;
    if (words && words.length > 0) {
      for (let w = 0; w < words.length; w += 1) {
        if (words[w].endMs < 0) {
          words[w].endMs =
            w + 1 < words.length ? words[w + 1].timeMs : lines[i].endMs;
        }
      }
    }
  }
  return lines;
}

/**
 * Dispatcher consumed by every UI component. Picks the right parser
 * for `format`. Plain text returns a single line at t=0 with no
 * `words`. Unknown / empty content returns an empty array.
 */
export function parseLyrics(
  content: string,
  format: LyricsFormat,
): LyricsLine[] {
  if (!content.trim()) return [];
  switch (format) {
    case "lrc":
    case "enhanced_lrc":
      return parseLrc(content);
    case "ttml":
      return parseTtml(content);
    case "plain":
    default:
      return [];
  }
}

/**
 * Fold the lines an LRC stamps at the same time into one line (#821).
 *
 * An original and its translation, or a lyric, its translation and its
 * romanization, often share one stamp. Read one by one, each but the last
 * ends where the next begins, at the same instant: they last 0 ms and only
 * the last of the group ever lights. Here the first line of the group in
 * file order stays the line, the others become its `companions`, and the
 * line ends where the group did, unless the file gives its own end.
 *
 * Only a line with no word timing joins a group: two karaoke lines on one
 * stamp (a duet) keep their own words and stay apart, as before. Nor does
 * a line marked with another singer than the group's (`agent`): it is a
 * duet too, and the line before runs on with it rather than ending at its
 * start, so the two voices light together. A line that joins brings its
 * backing vocals to the group's. Applied
 * to the displayed lines only — the lyrics editor and the untimed check
 * read the lines as the file has them.
 */
export function groupSharedStamps(lines: LyricsLine[]): LyricsLine[] {
  const out: LyricsLine[] = [];
  for (const line of lines) {
    const head = out[out.length - 1];
    const joins =
      head !== undefined &&
      line.timeMs === head.timeMs &&
      (line.agent === undefined || line.agent === head.agent) &&
      (line.words?.length ?? 0) === 0;
    if (!joins) {
      out.push(line);
      continue;
    }
    // An end past the stamp they share is one the file gives, since an end
    // only inferred is that stamp: the head keeps it, or the silence after
    // a closed line would go.
    const given = (head.leadEndMs ?? head.endMs) > head.timeMs;
    let merged = given
      ? { ...head }
      : runOnTo(head, line.leadEndMs ?? line.endMs);
    if (line.background) {
      merged = overBackground({
        ...merged,
        background: mergeReadings(head.background, line.background),
      });
    }
    // A blank line on the stamp says nothing, but it still joins: left on
    // its own it would end the head at its own start, 0 ms again. And a
    // blank head gives its place to the first line with text.
    if (line.text.trim() !== "") {
      if (head.text.trim() === "" && !head.words?.length) {
        merged.text = line.text;
      } else {
        merged.companions = [...(head.companions ?? []), line.text];
      }
    }
    out[out.length - 1] = merged;
  }
  // Singers kept apart on one stamp end with the last of them, rather
  // than each at the next one's start, 0 ms after it began: where that
  // last one ends, taken before any of them changes. The last line of
  // the song has no end to share: a voice beside it closes on its own
  // word stamps, and one with none keeps what it had.
  for (let i = 0; i < out.length;) {
    let j = i;
    while (j + 1 < out.length && out[j + 1].timeMs === out[i].timeMs) j += 1;
    const shared = out[j].leadEndMs ?? out[j].endMs;
    for (let k = i; k < j; k += 1) {
      const line = out[k];
      if ((line.leadEndMs ?? line.endMs) !== line.timeMs) continue;
      const end = shared >= 0 ? shared : lastWordStamp(line);
      if (end > line.timeMs) out[k] = runOnTo(line, end);
    }
    i = j + 1;
  }
  return out;
}

/** The latest time a line's own word stamps give, or `-1`. */
function lastWordStamp(line: LyricsLine): number {
  return Math.max(
    -1,
    ...(line.words ?? []).map((word) => Math.max(word.timeMs, word.endMs)),
  );
}

/**
 * `line` with its lead ending at `endMs` instead. `fillEndTimestamps`
 * ended its last word with the lead: that word is carried along. Backing
 * vocals still singing after it keep the line lit, as {@link overBackground}
 * has it.
 */
function runOnTo(line: LyricsLine, endMs: number): LyricsLine {
  const lead = line.leadEndMs ?? line.endMs;
  const lastWord = line.words?.[line.words.length - 1];
  const words =
    lastWord && lastWord.endMs === lead
      ? [...line.words!.slice(0, -1), { ...lastWord, endMs }]
      : line.words;
  return overBackground({
    ...line,
    endMs,
    leadEndMs: endMs,
    ...(words ? { words } : {}),
  });
}

/**
 * A line whose timed backing vocals sing on past its lead lasts until
 * they stop, as a TTML line does and as the core reader resolves it, so a
 * duet's overlap keeps it lit while they sing: `endMs` then includes
 * them, and `leadEndMs` keeps where the lead stops, for its own words.
 * The last line, which runs until the song does, stays open.
 */
function overBackground(line: LyricsLine): LyricsLine {
  const { leadEndMs, ...rest } = line;
  const lead = leadEndMs ?? line.endMs;
  const sung = Math.max(
    -1,
    ...(line.background?.words ?? []).map((word) => word.endMs),
  );
  return lead >= 0 && sung > lead
    ? { ...rest, endMs: sung, leadEndMs: lead }
    : { ...rest, endMs: lead };
}

/**
 * Two readings sung over one line, as one: the words of both in the order
 * sung when both are timed, the text alone otherwise.
 */
function mergeReadings(
  one: LyricsReading | undefined,
  other: LyricsReading,
): LyricsReading {
  if (!one) return other;
  if (!one.words || !other.words) return { text: `${one.text} ${other.text}` };
  // Two readings are never one word: the last of each takes a trailing
  // space, as in `lrcBackground`, and the text follows the words' order.
  const spaced = (words: LyricsWord[]) =>
    words.map((word, i) =>
      i === words.length - 1 && !/\s$/.test(word.text)
        ? { ...word, text: word.text + " " }
        : word,
    );
  const words = [...spaced(one.words), ...spaced(other.words)].sort(
    (a, b) => a.timeMs - b.timeMs,
  );
  return { text: joinWords(words), words };
}

/**
 * A line as plain text: its words, then each on a line of its own, in the
 * order the synced views draw them, the backing vocals sung over it, the
 * romanization when that is the reading shown, its companions (a
 * translation or another reading on its stamp, #821) and the translation
 * when that is the reading shown, where a view without timing has nowhere
 * else to show them. `reading` is the mode to render with, already
 * resolved against what the lines carry (`effectiveLocalizationMode`).
 * Lines read before the grouping have no companions yet, so nothing is
 * said twice.
 */
export function lineAsPlainText(
  line: LyricsLine,
  reading: LyricsLocalizationMode = "off",
): string {
  return [
    line.text,
    line.background?.text,
    reading === "romanization" ? line.romanization?.text : undefined,
    ...(line.companions ?? []),
    reading === "translation" ? line.translation : undefined,
  ]
    .filter((part): part is string => part !== undefined && part !== "")
    .join("\n");
}

/**
 * Lines written `original^translation`, as some LRCLIB answers carry
 * them: the part after the `^` becomes the line's first companion, shown
 * under it and lit with it like a translation stamped on its own line
 * (#821).
 *
 * Only when the file does it on purpose — at least half of its lines with
 * text carry a `^` — because a single caret in a lyric is a character, not
 * a separator. Word-timed lines are left whole: their words are the
 * original's, and splitting the text would leave them pointing past it.
 */
export function splitCaretTranslations(lines: LyricsLine[]): LyricsLine[] {
  const plain = lines.filter(
    (l) => !(l.words?.length ?? 0) && l.text.trim() !== "",
  );
  const withCaret = plain.filter((l) => l.text.includes("^")).length;
  if (withCaret === 0 || withCaret * 2 < plain.length) return lines;
  return lines.map((line) => {
    if (line.words?.length) return line;
    const at = line.text.indexOf("^");
    if (at < 0) return line;
    const original = line.text.slice(0, at).trim();
    const translation = line.text.slice(at + 1).trim();
    if (original === "") return line;
    return {
      ...line,
      text: original,
      ...(translation !== ""
        ? { companions: [translation, ...(line.companions ?? [])] }
        : {}),
    };
  });
}

/**
 * LRC that carries stamps but no timing: more than half of its sung lines
 * share one time. Some sources stamp every line `[00:00.00]`; read as
 * synced, only the last line would ever light up. Shown as plain text
 * instead. The backend applies the same rule (`lrc_has_timing` in
 * `commands/lyrics/format.rs`) so such an answer does not end the search for
 * real timing.
 */
export function isUntimedLrc(lines: LyricsLine[]): boolean {
  // Enhanced LRC words stamped at two or more different times are timing
  // however the lines are stamped, so those lyrics stay synced. Only words
  // with text count: the stamp closing a line marks its end, not a word.
  const wordTimes = new Set<number>();
  for (const line of lines) {
    for (const word of line.words ?? []) {
      if (word.text.trim() !== "") wordTimes.add(word.timeMs);
    }
    if (wordTimes.size >= 2) return false;
  }
  const sung = lines.filter((line) => line.text.trim() !== "");
  if (sung.length < 2) return false;
  const counts = new Map<number, number>();
  let top = 0;
  for (const line of sung) {
    const n = (counts.get(line.timeMs) ?? 0) + 1;
    counts.set(line.timeMs, n);
    if (n > top) top = n;
  }
  return top * 2 > sung.length;
}

/**
 * Find the index of the line that should currently be highlighted
 * given a playback position. Uses a simple linear-scan from the hint
 * (the previous index) — synchronized lyrics rarely jump backwards
 * mid-track so this is O(1) amortized.
 *
 * Returns `-1` when the position is before the first line.
 */
export function findActiveLineIndex(
  lines: LyricsLine[],
  positionMs: number,
  hint = 0,
): number {
  if (lines.length === 0 || positionMs < lines[0].timeMs) return -1;
  // Walk forward from the hint until the next line's timestamp is in
  // the future. Cap at lines.length - 1.
  let i = Math.max(0, Math.min(hint, lines.length - 1));
  // Walk backwards if the user seeked.
  while (i > 0 && lines[i].timeMs > positionMs) i--;
  while (i + 1 < lines.length && lines[i + 1].timeMs <= positionMs) i++;
  return i;
}

/** How far back a line still being sung is looked for. */
const OVERLAP_LOOKBACK = 3;

/**
 * How long a line has to run past the start of the next for both to be
 * lit. Measured on Apple documents, most overlaps are a word's tail
 * running over by 5 to 200 ms, which lit twice would only flicker; the
 * two voices really singing at once ran 0.7 to 4 s.
 */
const OVERLAP_MIN_MS = 400;

/**
 * The line before the active one that is still being sung, or `-1`.
 *
 * In a duet the voices overlap: one singer holds the end of a line while
 * the other starts the next. `findActiveLineIndex` names the latest line
 * only, which switched the first off while it was still being sung. A
 * line counts here only when the document says it runs well past the
 * start of the active one — a stated end, as TTML gives — so a format that
 * has each line run until the next never has one. The most recent such line
 * wins: two voices are drawn, not a crowd.
 */
export function findOverlappingLineIndex(
  lines: LyricsLine[],
  activeIndex: number,
  positionMs: number,
): number {
  const active = lines[activeIndex];
  if (!active) return -1;
  for (
    let i = activeIndex - 1;
    i >= Math.max(0, activeIndex - OVERLAP_LOOKBACK);
    i -= 1
  ) {
    const end = lines[i].endMs;
    if (end > positionMs && end - active.timeMs >= OVERLAP_MIN_MS) return i;
  }
  return -1;
}

/**
 * Find the index of the active word within a line's `words` array
 * given a playback position. Returns `-1` when the position is before
 * the first word (so the line is highlighted but no word yet).
 */
export function findActiveWordIndex(
  words: LyricsWord[],
  positionMs: number,
  hint = 0,
): number {
  if (words.length === 0 || positionMs < words[0].timeMs) return -1;
  let i = Math.max(0, Math.min(hint, words.length - 1));
  while (i > 0 && words[i].timeMs > positionMs) i--;
  while (i + 1 < words.length && words[i + 1].timeMs <= positionMs) i++;
  return i;
}
