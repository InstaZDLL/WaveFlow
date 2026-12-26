import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { AnimatePresence, motion } from "framer-motion";
import {
  ListPlus,
  MessageSquareQuote,
  MoreHorizontal,
  Users,
  Radio,
  RotateCcw,
  RotateCw,
  Moon,
  SlidersHorizontal,
  X,
  Minus,
  Plus,
} from "lucide-react";

import type { SleepTimerStatus } from "../../hooks/useSleepTimer";
import { useAddPlayingToPlaylist } from "../../hooks/useAddPlayingToPlaylist";
import { useDesktopLyricsStatus } from "../../hooks/useDesktopLyricsStatus";
import { ToggleSwitch } from "../common/ToggleSwitch";
import { usePlayer } from "../../hooks/usePlayer";
import { useRadioTimeshift } from "../../hooks/useRadioTimeshift";
import { getPlayerPosition } from "../../hooks/usePlayerPosition";
import { isPodcastTrack } from "../../lib/playerSources";
import { MAX_PITCH_SEMITONES } from "../../lib/tauri/player";
import { formatDuration } from "../../lib/tauri/track";
import { endCornerOrigin } from "../../lib/direction";
import { AbLoopButton } from "./AbLoopButton";
import { EqPresetPanel } from "./EqPresetButton";
import { PodcastPlayerMenu } from "../podcasts/PodcastPlayerMenu";
import {
  openWaveSyncDialog,
  useWaveSync,
  wavesyncActive,
} from "../../hooks/useWaveSync";

const SLEEP_PRESETS_MIN = [5, 15, 30, 45, 60, 90];
const SPEED_PRESETS = [0.75, 1.0, 1.25, 1.5, 2.0];
const SPEED_MIN = 0.5;
const SPEED_MAX = 2.0;
const PODCAST_BACK_MS = 15_000;
const PODCAST_FORWARD_MS = 30_000;

interface MoreActionsMenuProps {
  /** When `true`, "Add to playlist" has its button in the bar, and is here
   *  only in a window too narrow for that button. */
  pinAddToPlaylist: boolean;
  /** When `true`, A-B loop is pinned as a primary button in the bar
   *  and the overflow menu doesn't duplicate it. */
  pinAbLoop: boolean;
  /** When `true`, sleep timer is pinned as a primary button in the
   *  bar and the overflow menu doesn't duplicate it. */
  pinSleepTimer: boolean;
  /** When `true`, the EQ preset popover is pinned as a primary
   *  button in the bar and the overflow menu doesn't duplicate it. */
  pinEqPreset: boolean;
  sleepTimer: {
    status: SleepTimerStatus;
    onSetDuration: (minutes: number) => void;
    onSetEndOfTrack: () => void;
    onCancel: () => void;
  };
}

/**
 * Overflow popover for the player bar's secondary actions. Hosts "Add to
 * playlist" when the bar does not show its button,
 * Sleep timer, A-B loop, playback speed, EQ presets, the desktop
 * lyrics window (#582) and, during a podcast episode, the jumps back and
 * forward, its chapters and its transcript. Sleep timer / A-B loop / EQ can be pinned to
 * the bar via Settings; speed and desktop lyrics have no pin, so the
 * menu always has something in it.
 */
export function MoreActionsMenu({
  pinAddToPlaylist,
  pinAbLoop,
  pinSleepTimer,
  pinEqPreset,
  sleepTimer,
}: MoreActionsMenuProps) {
  const { t } = useTranslation();
  const {
    playbackSpeed,
    setPlaybackSpeed,
    keepPitch,
    setKeepPitch,
    pitchSemitones,
    setPitchSemitones,
    currentTrack,
    durationMs,
    seek,
    openTranscript,
    playbackState,
  } = usePlayer();
  const isPodcast = isPodcastTrack(currentTrack);
  // A stopped episode stays on the bar, and the decoder ignores a seek with nothing
  // open: the bar would show a place nothing plays from.
  const canJump =
    isPodcast && (playbackState === "playing" || playbackState === "paused");
  // An episode plays untransposed, whatever the setting says for the music, and
  // nothing here may suggest otherwise. The setting comes back with the next track.
  const { view: wavesync } = useWaveSync();
  // A WaveSync session, hosted or joined, plays at 1× and untransposed for
  // everyone; the user's own settings come back when it ends (RFC-010).
  const sessionHoldsTime = wavesync?.status === "active";
  const heardSemitones = isPodcast || sessionHoldsTime ? 0 : pitchSemitones;
  const desktopLyrics = useDesktopLyricsStatus();
  const timeshift = useRadioTimeshift();
  const { openRightPanel } = usePlayer();
  const [isOpen, setIsOpen] = useState(false);
  const [customMinutes, setCustomMinutes] = useState("");
  const containerRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const addPlaying = useAddPlayingToPlaylist();

  useEffect(() => {
    if (!isOpen) return;
    const onPointer = (event: MouseEvent) => {
      if (
        containerRef.current &&
        !containerRef.current.contains(event.target as Node)
      ) {
        setIsOpen(false);
      }
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") setIsOpen(false);
    };
    document.addEventListener("mousedown", onPointer);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onPointer);
      document.removeEventListener("keydown", onKey);
    };
  }, [isOpen]);

  const showSleepInMenu = !pinSleepTimer;
  const showAbInMenu = !pinAbLoop;
  const showEqInMenu = !pinEqPreset;

  const sleepArmed = sleepTimer.status.kind !== "off";
  const sleepBadge =
    sleepTimer.status.kind === "duration"
      ? formatRemaining(sleepTimer.status.remainingMs)
      : sleepTimer.status.kind === "end-of-track"
        ? t("sleepTimer.endOfTrackBadge")
        : null;

  // Trigger badge priority: sleep-timer countdown > non-default speed >
  // transposition. All in the same corner so the user always sees the most
  // time-sensitive signal first.
  const isOffSpeed = Math.abs(playbackSpeed - 1.0) > 0.001;
  const speedBadge = isOffSpeed
    ? formatSpeed(playbackSpeed)
    : heardSemitones !== 0
      ? formatSemitones(heardSemitones)
      : null;
  const triggerBadge = sleepBadge && showSleepInMenu ? sleepBadge : speedBadge;
  const triggerBadgeTone =
    sleepBadge && showSleepInMenu
      ? "bg-emerald-500 text-white"
      : "bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 border border-emerald-500/40";

  // Read when pressed rather than subscribed to: the menu has no reason to
  // re-render four times a second for two buttons.
  const jump = (deltaMs: number) => {
    const target = getPlayerPosition() + deltaMs;
    const last = durationMs > 0 ? durationMs : target;
    seek(Math.max(0, Math.min(target, last))).catch((err) =>
      console.error("[MoreActionsMenu] jump failed", err),
    );
  };

  const handleCustomSleep = (event: React.FormEvent) => {
    event.preventDefault();
    const minutes = parseInt(customMinutes, 10);
    if (Number.isFinite(minutes) && minutes > 0 && minutes <= 720) {
      sleepTimer.onSetDuration(minutes);
      setCustomMinutes("");
      setIsOpen(false);
    }
  };

  return (
    <div ref={containerRef} className="relative">
      <button
        ref={triggerRef}
        type="button"
        onClick={() => setIsOpen((open) => !open)}
        data-tour="more"
        aria-label={t("playerBar.moreActions")}
        aria-haspopup="dialog"
        aria-expanded={isOpen}
        title={t("playerBar.moreActions")}
        className={`relative p-2 rounded-lg transition-colors ${
          isOpen
            ? "text-emerald-500"
            : (sleepArmed && showSleepInMenu) ||
                isOffSpeed ||
                heardSemitones !== 0
              ? "text-emerald-500 hover:text-emerald-400"
              : "text-zinc-400 hover:text-zinc-800 dark:hover:text-white"
        }`}
      >
        <MoreHorizontal size={20} />
        {triggerBadge && (
          <span
            className={`absolute -top-1 -end-1 px-1 min-w-[18px] h-[16px] flex items-center justify-center rounded-full text-[9px] font-bold leading-none ${triggerBadgeTone}`}
          >
            {triggerBadge}
          </span>
        )}
      </button>

      <AnimatePresence>
        {isOpen && (
          <motion.div
            role="dialog"
            aria-label={t("playerBar.moreActions")}
            initial={{ opacity: 0, scale: 0.96, y: 6 }}
            animate={{ opacity: 1, scale: 1, y: 0 }}
            exit={{ opacity: 0, scale: 0.97, y: 4 }}
            transition={{
              type: "spring",
              stiffness: 480,
              damping: 30,
              mass: 0.5,
            }}
            style={{ transformOrigin: endCornerOrigin("bottom") }}
            className="absolute bottom-full end-0 mb-3 w-72 max-h-[calc(100dvh-7rem)] overflow-y-auto overscroll-contain p-1 rounded-xl bg-white dark:bg-zinc-900 border border-zinc-200 dark:border-zinc-800 shadow-xl z-50"
          >
            {addPlaying && (
              <div className={pinAddToPlaylist ? "min-[1100px]:hidden" : ""}>
                <button
                  type="button"
                  aria-disabled={addPlaying.refused || undefined}
                  onClick={() => {
                    if (addPlaying.refused || !triggerRef.current) return;
                    setIsOpen(false);
                    addPlaying.openFromMenu(triggerRef.current);
                  }}
                  className={`w-full flex items-center gap-2 px-3 py-2 rounded-lg text-start text-sm transition-colors ${
                    addPlaying.refused
                      ? "text-zinc-400 dark:text-zinc-500 cursor-not-allowed"
                      : "text-zinc-700 dark:text-zinc-200 hover:bg-zinc-100 dark:hover:bg-zinc-800"
                  }`}
                >
                  <ListPlus
                    size={14}
                    className="shrink-0 text-zinc-400"
                    aria-hidden="true"
                  />
                  {addPlaying.label}
                </button>
                <div className="my-1 h-px bg-zinc-100 dark:bg-zinc-800" />
              </div>
            )}

            {/* Back to a paused station's live edge: only while behind
                it, so the menu does not offer what would change nothing. */}
            {timeshift.isBehind && (
              <>
                <button
                  type="button"
                  onClick={() => {
                    setIsOpen(false);
                    timeshift
                      .goLive()
                      .catch((err) =>
                        console.error(
                          "[MoreActionsMenu] back to live failed",
                          err,
                        ),
                      );
                  }}
                  className="w-full flex items-center justify-between gap-2 px-3 py-2 rounded-lg text-start hover:bg-zinc-100 dark:hover:bg-zinc-800 transition-colors"
                >
                  <span className="flex items-center gap-2 text-sm text-zinc-700 dark:text-zinc-200">
                    <Radio
                      size={14}
                      className="text-red-500"
                      aria-hidden="true"
                    />
                    {t("player.live.goLive")}
                  </span>
                  <span className="text-xs tabular-nums text-zinc-400">
                    −{formatDuration(timeshift.behindMs)}
                  </span>
                </button>
                <div className="my-1 h-px bg-zinc-100 dark:bg-zinc-800" />
              </>
            )}

            {/* Only an episode: a jump this long means nothing in a song. Stays
                open on a press, since the next jump is usually one away. */}
            {canJump && (
              <>
                <div className="grid grid-cols-2 gap-1 p-1">
                  <button
                    type="button"
                    onClick={() => jump(-PODCAST_BACK_MS)}
                    className="flex items-center justify-center gap-2 px-2 py-2 rounded-lg text-sm text-zinc-700 dark:text-zinc-200 hover:bg-zinc-100 dark:hover:bg-zinc-800 transition-colors"
                  >
                    <RotateCcw size={14} aria-hidden="true" />
                    {t("player.podcast.back15")}
                  </button>
                  <button
                    type="button"
                    onClick={() => jump(PODCAST_FORWARD_MS)}
                    className="flex items-center justify-center gap-2 px-2 py-2 rounded-lg text-sm text-zinc-700 dark:text-zinc-200 hover:bg-zinc-100 dark:hover:bg-zinc-800 transition-colors"
                  >
                    <RotateCw size={14} aria-hidden="true" />
                    {t("player.podcast.forward30")}
                  </button>
                </div>
                <div className="my-1 h-px bg-zinc-100 dark:bg-zinc-800" />
              </>
            )}

            {isPodcast && currentTrack?.podcast_episode_id != null && (
              <PodcastPlayerMenu
                episodeId={currentTrack.podcast_episode_id}
                canJump={canJump}
                onOpenTranscript={() => {
                  setIsOpen(false);
                  if (currentTrack.podcast_episode_id != null) {
                    openTranscript(currentTrack.podcast_episode_id);
                  }
                }}
              />
            )}

            <div className="px-3 py-2 space-y-2">
              <div className="flex items-center justify-between">
                <div className="text-xs font-bold uppercase tracking-widest text-zinc-400">
                  {t("player.speed.title")}
                </div>
                <span className="text-sm font-bold tabular-nums text-emerald-600 dark:text-emerald-400">
                  {formatSpeed(playbackSpeed)}
                </span>
              </div>
              {sessionHoldsTime && (
                <div className="text-xs text-zinc-400">
                  {t("player.speed.heldBySession")}
                </div>
              )}

              <input
                type="range"
                // An audio slider, like the volume: left to right in every
                // language; its label and value still follow the page.
                dir="ltr"
                min={SPEED_MIN}
                max={SPEED_MAX}
                step={0.05}
                value={playbackSpeed}
                onChange={(e) => setPlaybackSpeed(parseFloat(e.target.value))}
                disabled={sessionHoldsTime}
                aria-label={t("player.speed.slider")}
                className="w-full accent-emerald-500 disabled:opacity-40"
              />

              <div className="grid grid-cols-5 gap-1">
                {SPEED_PRESETS.map((preset) => {
                  const active = Math.abs(playbackSpeed - preset) < 0.001;
                  return (
                    <button
                      key={preset}
                      type="button"
                      onClick={() => setPlaybackSpeed(preset)}
                      disabled={sessionHoldsTime}
                      className={`py-1 disabled:opacity-40 disabled:pointer-events-none text-[11px] font-semibold tabular-nums rounded-md transition-colors ${
                        active
                          ? "bg-emerald-500 text-white"
                          : "bg-zinc-100 dark:bg-zinc-800 text-zinc-700 dark:text-zinc-300 hover:bg-zinc-200 dark:hover:bg-zinc-700"
                      }`}
                    >
                      {formatSpeed(preset)}
                    </button>
                  );
                })}
              </div>

              <div className="flex items-center justify-between gap-3 pt-1">
                <span className="text-sm text-zinc-700 dark:text-zinc-300">
                  {t("player.speed.keepPitch")}
                </span>
                <ToggleSwitch
                  enabled={keepPitch}
                  onToggle={() => setKeepPitch(!keepPitch)}
                  label={t("player.speed.keepPitch")}
                />
              </div>

              <div className="flex items-center justify-between gap-3">
                <div className="min-w-0">
                  <div className="text-sm text-zinc-700 dark:text-zinc-300">
                    {t("player.speed.transpose")}
                  </div>
                  {isPodcast && (
                    <div className="text-xs text-zinc-400">
                      {t("player.speed.transposeNotForEpisodes")}
                    </div>
                  )}
                </div>
                <div className="flex items-center gap-1">
                  <button
                    type="button"
                    onClick={() => setPitchSemitones(pitchSemitones - 1)}
                    disabled={
                      isPodcast ||
                      sessionHoldsTime ||
                      pitchSemitones <= -MAX_PITCH_SEMITONES
                    }
                    aria-label={t("player.speed.transposeDown")}
                    title={t("player.speed.transposeDown")}
                    className="w-7 h-7 flex items-center justify-center rounded-md bg-zinc-100 dark:bg-zinc-800 text-zinc-700 dark:text-zinc-300 hover:bg-zinc-200 dark:hover:bg-zinc-700 disabled:opacity-40 disabled:pointer-events-none transition-colors"
                  >
                    <Minus size={14} />
                  </button>
                  <button
                    type="button"
                    onClick={() => setPitchSemitones(0)}
                    disabled={heardSemitones === 0}
                    aria-label={t("player.speed.transposeReset")}
                    title={t("player.speed.transposeReset")}
                    className={`min-w-9 h-7 px-1 rounded-md text-sm font-bold tabular-nums transition-colors ${
                      heardSemitones === 0
                        ? "text-zinc-400"
                        : "text-emerald-600 dark:text-emerald-400 hover:bg-zinc-100 dark:hover:bg-zinc-800"
                    }`}
                  >
                    {formatSemitones(heardSemitones)}
                  </button>
                  <button
                    type="button"
                    onClick={() => setPitchSemitones(pitchSemitones + 1)}
                    disabled={
                      isPodcast ||
                      sessionHoldsTime ||
                      pitchSemitones >= MAX_PITCH_SEMITONES
                    }
                    aria-label={t("player.speed.transposeUp")}
                    title={t("player.speed.transposeUp")}
                    className="w-7 h-7 flex items-center justify-center rounded-md bg-zinc-100 dark:bg-zinc-800 text-zinc-700 dark:text-zinc-300 hover:bg-zinc-200 dark:hover:bg-zinc-700 disabled:opacity-40 disabled:pointer-events-none transition-colors"
                  >
                    <Plus size={14} />
                  </button>
                </div>
              </div>
            </div>

            {(showEqInMenu || showAbInMenu || showSleepInMenu) && (
              <div className="my-1 h-px bg-zinc-100 dark:bg-zinc-800" />
            )}

            {/* EQ preset list — same panel as the primary-pin popover,
              rendered inline here when the user hasn't pinned the EQ
              button. Bypass toggle + 20 built-in presets. The full
              draggable curve still lives in Settings → Lecture. */}
            {showEqInMenu && (
              <div className="px-3 py-2 space-y-2">
                <div className="flex items-center gap-2 text-xs font-bold uppercase tracking-widest text-zinc-400">
                  <SlidersHorizontal size={14} />
                  {t("playerBar.eqPreset")}
                </div>
                <div className="rounded-lg border border-zinc-100 dark:border-zinc-800 overflow-hidden">
                  <EqPresetPanel collapsible onPick={() => setIsOpen(false)} />
                </div>
              </div>
            )}

            {showEqInMenu && (showAbInMenu || showSleepInMenu) && (
              <div className="my-1 h-px bg-zinc-100 dark:bg-zinc-800" />
            )}

            {showAbInMenu && (
              <div className="flex items-center justify-between gap-2 px-3 py-2 rounded-lg hover:bg-zinc-100 dark:hover:bg-zinc-800 transition-colors">
                <span className="text-sm text-zinc-700 dark:text-zinc-200">
                  {t("playerBar.abLoop")}
                </span>
                <AbLoopButton />
              </div>
            )}

            {showSleepInMenu && showAbInMenu && (
              <div className="my-1 h-px bg-zinc-100 dark:bg-zinc-800" />
            )}

            {showSleepInMenu && (
              <div className="px-3 py-2 space-y-2">
                <div className="flex items-center justify-between">
                  <div className="flex items-center gap-2 text-xs font-bold uppercase tracking-widest text-zinc-400">
                    <Moon size={14} />
                    {t("sleepTimer.title")}
                  </div>
                  {sleepArmed && (
                    <button
                      type="button"
                      onClick={() => {
                        sleepTimer.onCancel();
                        setIsOpen(false);
                      }}
                      className="flex items-center space-x-1 text-xs text-rose-500 hover:text-rose-400"
                    >
                      <X size={12} />
                      <span>{t("sleepTimer.cancel")}</span>
                    </button>
                  )}
                </div>

                <div className="grid grid-cols-3 gap-2">
                  {SLEEP_PRESETS_MIN.map((m) => (
                    <button
                      key={m}
                      type="button"
                      onClick={() => {
                        sleepTimer.onSetDuration(m);
                        setIsOpen(false);
                      }}
                      className="px-2 py-1.5 rounded-lg text-xs font-medium text-zinc-700 dark:text-zinc-200 bg-zinc-100 dark:bg-zinc-800 hover:bg-zinc-200 dark:hover:bg-zinc-700 transition-colors"
                    >
                      {t("sleepTimer.minutes", { count: m })}
                    </button>
                  ))}
                </div>

                <button
                  type="button"
                  onClick={() => {
                    sleepTimer.onSetEndOfTrack();
                    setIsOpen(false);
                  }}
                  className="w-full px-3 py-1.5 rounded-lg text-xs font-medium text-zinc-700 dark:text-zinc-200 bg-zinc-100 dark:bg-zinc-800 hover:bg-zinc-200 dark:hover:bg-zinc-700 transition-colors"
                >
                  {t("sleepTimer.endOfTrack")}
                </button>

                <form onSubmit={handleCustomSleep} className="flex gap-2">
                  <input
                    type="number"
                    min={1}
                    max={720}
                    value={customMinutes}
                    onChange={(e) => setCustomMinutes(e.target.value)}
                    placeholder={t("sleepTimer.customPlaceholder")}
                    aria-label={t("sleepTimer.customAriaLabel")}
                    className="flex-1 px-2 py-1.5 rounded-lg text-xs bg-white border border-zinc-200 text-zinc-800 placeholder-zinc-400 focus:outline-none focus:border-emerald-500 dark:bg-zinc-800 dark:border-zinc-700 dark:text-zinc-100 dark:placeholder-zinc-500"
                  />
                  <button
                    type="submit"
                    className="px-3 py-1.5 rounded-lg text-xs font-medium bg-emerald-500 text-white hover:bg-emerald-600 transition-colors disabled:opacity-50"
                    disabled={!customMinutes}
                  >
                    {t("sleepTimer.start")}
                  </button>
                </form>
              </div>
            )}

            <div className="my-1 h-px bg-zinc-100 dark:bg-zinc-800" />

            {/* WaveSync (RFC-010): always here, the one way in. A session
              running opens its panel; otherwise the start / join dialog. */}
            <button
              type="button"
              onClick={() => {
                setIsOpen(false);
                if (wavesyncActive(wavesync)) openRightPanel("wavesync");
                else openWaveSyncDialog();
              }}
              className="flex w-full items-center justify-between gap-2 rounded-lg px-3 py-2 text-sm text-zinc-700 hover:bg-zinc-100 dark:text-zinc-200 dark:hover:bg-zinc-800"
            >
              <span className="flex items-center gap-2">
                <Users size={14} className="text-zinc-400" />
                {wavesyncActive(wavesync)
                  ? "WaveSync"
                  : t("wavesync.menu.open")}
              </span>
              {wavesyncActive(wavesync) && (
                <span className="rounded-full bg-emerald-500/15 px-2 py-0.5 text-[10px] font-semibold text-emerald-600 dark:text-emerald-400">
                  {t("wavesync.menu.live")}
                </span>
              )}
            </button>

            <div className="my-1 h-px bg-zinc-100 dark:bg-zinc-800" />

            {/* Desktop lyrics (#582). The lock row is here as well as in
              Settings and the tray on purpose: a locked overlay ignores
              the mouse, so every surface that can lock it has to be one
              that can also unlock it. */}
            <div className="px-3 py-2 space-y-2">
              <div className="flex items-center justify-between gap-2">
                <span className="flex items-center gap-2 text-sm text-zinc-700 dark:text-zinc-200">
                  <MessageSquareQuote size={14} className="text-zinc-400" />
                  {t("desktopLyrics.title")}
                </span>
                <ToggleSwitch
                  enabled={desktopLyrics.status.open}
                  onToggle={desktopLyrics.toggleOpen}
                  label={t("desktopLyrics.title")}
                />
              </div>
              {desktopLyrics.status.open && (
                <div className="flex items-center justify-between gap-2">
                  <span className="text-sm text-zinc-700 dark:text-zinc-200">
                    {t("desktopLyrics.lock")}
                  </span>
                  <ToggleSwitch
                    enabled={desktopLyrics.status.locked}
                    onToggle={() =>
                      desktopLyrics.setLocked(!desktopLyrics.status.locked)
                    }
                    label={t("desktopLyrics.lock")}
                  />
                </div>
              )}
            </div>
          </motion.div>
        )}
      </AnimatePresence>
    </div>
  );
}

function formatRemaining(ms: number): string {
  // totalSec uses ceil so the final second of countdown still reads
  // "1s" rather than "0s". h/m branches use floor so "1h 1m" shows
  // as "1h" instead of misleadingly rounding up to "2h".
  const totalSec = Math.max(0, Math.ceil(ms / 1000));
  if (totalSec >= 3600) {
    const h = Math.floor(totalSec / 3600);
    return `${h}h`;
  }
  if (totalSec >= 60) {
    const m = Math.floor(totalSec / 60);
    return `${m}m`;
  }
  return `${totalSec}s`;
}

function formatSemitones(value: number): string {
  return value > 0 ? `+${value}` : `${value}`;
}

function formatSpeed(value: number): string {
  const trimmed = Number.isInteger(value) ? value.toFixed(0) : value.toFixed(2);
  return `${trimmed.replace(/(\.\d)0$/, "$1")}×`;
}
