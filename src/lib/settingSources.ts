/**
 * The settings that live behind a command of their own, declared once for
 * [`keptSettings`](./keptSettings.ts): how each is read, how it is saved,
 * and what it is taken for when it cannot be read. A page and the
 * onboarding step that show the same setting share the entry here, so
 * they never disagree.
 */
import type { KeptToggle } from "../hooks/useKeptSetting";
import { SETTINGS } from "./settingsRegistry";
import type { KeptChange, KeptSource } from "./keptSettings";
import { getAutoAnalyze, setAutoAnalyze } from "./tauri/analysis";
import { getBackupConfig, type BackupConfig } from "./tauri/backup";
import {
  dlnaGetConfig,
  dlnaGetStatus,
  type DlnaConfig,
  type DlnaStatus,
} from "./tauri/dlna";
import {
  playerGetEq,
  playerSetEqEnabled,
  playerSetEqPreset,
  playerSetParametricEq,
  type EqPresetEntry,
  type EqSnapshot,
  type ParametricEq,
} from "./tauri/eq";
import {
  getBioLanguage,
  getBioSource,
  getDiscordRpcEnabled,
  getLastfmApiKey,
  getLastfmApiSecret,
  getNotificationsTrackChange,
  lastfmGetStatus,
  setDiscordRpcEnabled,
  setNotificationsTrackChange,
  type BioLanguage,
  type BioSource,
  type LastfmStatus,
} from "./tauri/integration";
import { getClipsInLibrary, setClipsInLibrary } from "./tauri/libraryMedia";
import {
  getLyricsDefaultDestination,
  getLyricsTranslationLang,
  getPreferLrclib,
  setPreferLrclib,
  type LyricsDestination,
} from "./tauri/lyrics";
import {
  mpdGetConfig,
  mpdGetStatus,
  type MpdConfig,
  type MpdStatus,
} from "./tauri/mpd";
import { getOfflineMode, setOfflineMode } from "./tauri/offline";
import {
  playerGetAudioSettings,
  playerGetExclusiveOutputState,
  playerGetExtraOutputs,
  playerSetBalance,
  playerSetCrossfade,
  playerSetDsdDop,
  playerSetDsdPrecision,
  playerSetExtraOutput,
  playerSetExtraOutputsEnabled,
  playerSetGapless,
  playerSetKeepAwake,
  playerSetMatchSourceRate,
  playerSetMono,
  playerSetNormalize,
  playerSetPauseOnDeviceLoss,
  playerSetReplayGain,
  playerSetReplayGainMode,
  playerSetReplayGainOptions,
  playerSetStereoWidth,
  type AudioSettingsSnapshot,
  type DsdPrecisionTaps,
  type ExclusiveOutputState,
  type ExtraOutput,
  type ExtraOutputChange,
  type ExtraOutputsSnapshot,
  type ReplayGainMode,
} from "./tauri/player";
import {
  getAutoStart,
  getMinimizeToTray,
  getUiZoom,
  setAutoStart,
  setMinimizeToTray,
} from "./tauri/preferences";
import {
  getAutoMix,
  getDynamicCrossfade,
  getSmartCrossfade,
  setAutoMix,
  setDynamicCrossfade,
  setSmartCrossfade,
} from "./tauri/smartCrossfade";
import { getUpdateChannel, type UpdateChannel } from "./tauri/updater";
import { getVisualizerEnabled, setVisualizerEnabled } from "./tauri/visualizer";
import {
  radioCatalogueStatus,
  type RadioCatalogueStatus,
} from "./tauri/webRadioCatalogue";

// ─── The audio engine ─────────────────────────────────────────────────

/** Everything the engine answers in one command. */
export const AUDIO_SETTINGS: KeptSource<AudioSettingsSnapshot> = {
  name: "audio settings",
  scope: "profile",
  read: playerGetAudioSettings,
  fallback: {
    normalize: SETTINGS["audio.normalize"].defaultValue,
    mono: SETTINGS["audio.mono"].defaultValue,
    balance: SETTINGS["audio.balance"].defaultValue,
    stereo_width: SETTINGS["audio.stereo_width"].defaultValue,
    crossfade_ms: SETTINGS["audio.crossfade_ms"].defaultValue,
    replaygain: SETTINGS["audio.replaygain"].defaultValue,
    replaygain_preamp_db: SETTINGS["audio.replaygain_preamp"].defaultValue,
    replaygain_fallback_db: SETTINGS["audio.replaygain_fallback"].defaultValue,
    replaygain_prevent_clipping:
      SETTINGS["audio.replaygain_prevent_clipping"].defaultValue,
    replaygain_mode: SETTINGS["audio.replaygain_mode"].defaultValue,
    gapless: SETTINGS["audio.gapless"].defaultValue,
    dsd_taps: SETTINGS["audio.dsd_precision"].defaultValue,
    dsd_dop: SETTINGS["audio.dsd_dop"].defaultValue,
    match_source_rate: SETTINGS["audio.match_source_rate"].defaultValue,
    pause_on_device_loss: SETTINGS["audio.pause_on_device_loss"].defaultValue,
    keep_awake: SETTINGS["playback.keep_awake"].defaultValue,
  },
};

type AudioChange = KeptChange<AudioSettingsSnapshot>;

const AUDIO_SWITCHES = {
  normalize: playerSetNormalize,
  mono: playerSetMono,
  replaygain: playerSetReplayGain,
  gapless: playerSetGapless,
  dsd_dop: playerSetDsdDop,
  match_source_rate: playerSetMatchSourceRate,
  pause_on_device_loss: playerSetPauseOnDeviceLoss,
  keep_awake: playerSetKeepAwake,
} satisfies Partial<
  Record<
    keyof AudioSettingsSnapshot,
    (on: boolean, profileId: number | null) => Promise<void>
  >
>;

export type AudioSwitch = keyof typeof AUDIO_SWITCHES;

// The sliders fire on every pixel of a drag and each write is a database
// row, so theirs waits for a pause.
const CROSSFADE_DELAY_MS = 300;
const REPLAYGAIN_DELAY_MS = 250;
const STEREO_DELAY_MS = 150;

/** One lane per field: changes of the same one replace each other while
 *  they wait, changes of two do not. */
export const audioChange = {
  toggle: (field: AudioSwitch, on: boolean): AudioChange => ({
    lane: field,
    apply: (s) => ({ ...s, [field]: on }),
    write: (s, profileId) => AUDIO_SWITCHES[field](s[field], profileId),
  }),
  crossfade: (seconds: number, now = false): AudioChange => ({
    lane: "crossfade",
    delayMs: now ? undefined : CROSSFADE_DELAY_MS,
    apply: (s) => ({ ...s, crossfade_ms: seconds * 1000 }),
    write: (s, profileId) =>
      playerSetCrossfade(Math.round(s.crossfade_ms / 1000), profileId),
  }),
  /** The three go in one command, hence in one lane. */
  replayGainOptions: (
    options: Partial<
      Pick<
        AudioSettingsSnapshot,
        | "replaygain_preamp_db"
        | "replaygain_fallback_db"
        | "replaygain_prevent_clipping"
      >
    >,
  ): AudioChange => ({
    lane: "replaygain options",
    part: Object.keys(options).sort().join(),
    delayMs: REPLAYGAIN_DELAY_MS,
    apply: (s) => ({ ...s, ...options }),
    write: (s, profileId) =>
      playerSetReplayGainOptions(
        {
          preampDb: s.replaygain_preamp_db,
          fallbackDb: s.replaygain_fallback_db,
          preventClipping: s.replaygain_prevent_clipping,
        },
        profileId,
      ),
  }),
  replayGainMode: (mode: ReplayGainMode): AudioChange => ({
    lane: "replaygain mode",
    apply: (s) => ({ ...s, replaygain_mode: mode }),
    write: (s, profileId) =>
      playerSetReplayGainMode(s.replaygain_mode, profileId),
  }),
  dsdPrecision: (taps: DsdPrecisionTaps): AudioChange => ({
    lane: "dsd precision",
    apply: (s) => ({ ...s, dsd_taps: taps }),
    write: (_, profileId) => playerSetDsdPrecision(taps, profileId),
  }),
  balance: (value: number, now = false): AudioChange => ({
    lane: "balance",
    delayMs: now ? undefined : STEREO_DELAY_MS,
    apply: (s) => ({ ...s, balance: value }),
    write: (s, profileId) => playerSetBalance(s.balance, profileId),
  }),
  stereoWidth: (value: number, now = false): AudioChange => ({
    lane: "stereo width",
    delayMs: now ? undefined : STEREO_DELAY_MS,
    apply: (s) => ({ ...s, stereo_width: value }),
    write: (s, profileId) => playerSetStereoWidth(s.stereo_width, profileId),
  }),
};

/**
 * Shared or exclusive, and whether the device took it. The engine rebuilds
 * the output on its own (a device lost, another one picked, issue #405)
 * and says so without a payload, hence the event.
 */
export const EXCLUSIVE_OUTPUT: KeptSource<ExclusiveOutputState> = {
  name: "exclusive output",
  scope: "profile",
  read: playerGetExclusiveOutputState,
  fallback: {
    requested: SETTINGS["audio.exclusive_output"].defaultValue,
    engaged: false,
    refusal: null,
  },
  events: ["player:audio-mode-changed"],
};

/**
 * The simultaneous audio outputs: the switch, what blocks them, and each
 * device with what it is doing. Shown by the device menu, the Settings
 * card and the player bar's marker, and told of every change by the
 * engine, which opens and loses devices on its own.
 *
 * No fallback: a switch drawn "off" before it is known could be flipped
 * into sending music to another device.
 */
export const EXTRA_OUTPUTS: KeptSource<ExtraOutputsSnapshot> = {
  name: "extra outputs",
  scope: "profile",
  read: playerGetExtraOutputs,
  events: ["player:extra-outputs"],
};

/** A slider or a number field fires on every step: one write per pause. */
const EXTRA_OUTPUT_DELAY_MS = 150;

type ExtraOutputsChange = KeptChange<ExtraOutputsSnapshot>;

/** What `change` makes of the device `id`, as the backend will answer. */
function withExtraOutput(
  snapshot: ExtraOutputsSnapshot,
  device: Pick<ExtraOutput, "id" | "name">,
  change: ExtraOutputChange,
): ExtraOutputsSnapshot {
  const known = snapshot.outputs.find((output) => output.id === device.id);
  const before: ExtraOutput = known ?? {
    id: device.id,
    name: device.name,
    selected: false,
    volume: 100,
    delay_ms: 0,
    state: "off",
  };
  const after: ExtraOutput = {
    ...before,
    name: device.name || before.name,
    selected: change.selected ?? before.selected,
    volume: change.volume ?? before.volume,
    delay_ms: change.delayMs ?? before.delay_ms,
  };
  const outputs = known
    ? snapshot.outputs.map((output) =>
        output.id === device.id ? after : output,
      )
    : [...snapshot.outputs, after];
  // Deselecting the last device turns the outputs off: the backend's rule,
  // shown before it answers. Selecting one never turns them on.
  const enabled = snapshot.enabled && outputs.some((output) => output.selected);
  return { ...snapshot, outputs, enabled };
}

/**
 * Turn the simultaneous outputs off now, around the store, before the
 * same change is handed to it. The store sends one write at a time, so an
 * "off" given to it alone would wait behind a write still on its way (a
 * volume being saved while a scan keeps the database busy, a turn-on still
 * reading its devices), and the music would go on reaching the other
 * device meanwhile. The backend takes this one without waiting for
 * anything; what it refuses, the store's own write reports.
 */
export function extraOutputsOffNow(profileId: number | null): void {
  void playerSetExtraOutputsEnabled(false, profileId).catch(() => {});
}

/** The changes of [`EXTRA_OUTPUTS`]. Each command answers with where
 *  things stand, which is what the store then holds. */
export const extraOutputsChange = {
  enabled: (on: boolean): ExtraOutputsChange => ({
    lane: "switch",
    apply: (s) => ({ ...s, enabled: on }),
    write: (_s, profileId) => playerSetExtraOutputsEnabled(on, profileId),
  }),
  /** Tick or untick one device. A lane of its own, sent as it was asked
   *  and in the order it was asked: a volume moved afterwards must not
   *  carry the tick past a switch turned off in between. */
  select: (
    device: Pick<ExtraOutput, "id" | "name">,
    selected: boolean,
  ): ExtraOutputsChange => ({
    lane: `select ${device.id}`,
    apply: (s) => withExtraOutput(s, device, { selected }),
    write: (_s, profileId) =>
      playerSetExtraOutput(
        device.id,
        device.name || null,
        { selected },
        profileId,
      ),
  }),
  /** One device's volume or delay, which come from a drag and wait for a
   *  pause. */
  adjust: (
    device: Pick<ExtraOutput, "id" | "name">,
    change: Pick<ExtraOutputChange, "volume" | "delayMs">,
  ): ExtraOutputsChange => ({
    lane: `adjust ${device.id}`,
    part: Object.keys(change).sort().join(),
    delayMs: EXTRA_OUTPUT_DELAY_MS,
    apply: (s) => withExtraOutput(s, device, change),
    // From the value as it stands: a volume and a delay moved within the
    // same pause go in one command. Never the tick.
    write: (s, profileId) => {
      const output = s.outputs.find((o) => o.id === device.id);
      return playerSetExtraOutput(
        device.id,
        device.name || null,
        output ? { volume: output.volume, delayMs: output.delay_ms } : change,
        profileId,
      );
    },
  }),
};

/** The equaliser, also changed from the player bar's popup. Its fallback
 *  is the engine's own frame with every band at rest, and no preset. */
export const EQUALIZER: KeptSource<EqSnapshot> & { fallback: EqSnapshot } = {
  name: "equalizer",
  scope: "profile",
  read: playerGetEq,
  fallback: {
    enabled: SETTINGS["audio.eq_enabled"].defaultValue,
    bands_db: [...SETTINGS["audio.eq_bands"].defaultValue],
    band_freqs: [60, 150, 400, 1000, 2400, 15000],
    max_gain_db: 12,
    presets: [],
    advanced: SETTINGS["audio.eq_advanced"].defaultValue,
    parametric: SETTINGS["audio.eq_parametric"].defaultValue,
    profiles: [],
    limits: {
      filters: 32,
      freq_hz: [10, 24000],
      gain_db: [-30, 30],
      q: [0.1, 30],
      preamp_db: [-40, 12],
      profiles: 50,
    },
  },
  events: ["player:eq"],
};

/** What both the Settings card and the player bar's panel change, in the
 *  same lanes: of two changes, from one or from each, the last one asked
 *  for is the one kept. */
export const EQUALIZER_CHANGES = {
  enabled: (next: boolean): KeptChange<EqSnapshot> => ({
    lane: "enabled",
    apply: (held) => ({ ...held, enabled: next }),
    write: (_value, profileId) => playerSetEqEnabled(next, profileId),
  }),
  preset: ({ key, gains }: EqPresetEntry): KeptChange<EqSnapshot> => ({
    lane: "preset",
    apply: (held) => ({ ...held, bands_db: gains }),
    write: (_value, profileId) => playerSetEqPreset(key, profileId),
  }),
  parametric: (next: ParametricEq): KeptChange<EqSnapshot> => ({
    lane: "parametric",
    apply: (held) => ({ ...held, parametric: next }),
    write: (_value, profileId) => playerSetParametricEq(next, profileId),
  }),
};

// ─── On/off settings ──────────────────────────────────────────────────

type SwitchDefinition = [
  name: string,
  scope: KeptSource<boolean>["scope"],
  read: () => Promise<boolean>,
  write: KeptToggle["write"],
  fallback: boolean,
];

function toggle(...definition: SwitchDefinition): KeptToggle {
  const [name, scope, read, write, fallback] = definition;
  return { source: { name, scope, read, fallback }, write };
}

export const SMART_CROSSFADE = toggle(
  "smart crossfade",
  "profile",
  getSmartCrossfade,
  setSmartCrossfade,
  SETTINGS["audio.smart_crossfade"].defaultValue,
);
export const DYNAMIC_CROSSFADE = toggle(
  "dynamic crossfade",
  "profile",
  getDynamicCrossfade,
  setDynamicCrossfade,
  SETTINGS["audio.dynamic_crossfade"].defaultValue,
);
export const AUTOMIX = toggle(
  "automix",
  "profile",
  getAutoMix,
  setAutoMix,
  SETTINGS["audio.automix"].defaultValue,
);
export const VISUALIZER = toggle(
  "visualizer",
  "profile",
  getVisualizerEnabled,
  setVisualizerEnabled,
  SETTINGS["ui.visualizer"].defaultValue,
);
// These two commands take no expected profile: a write still waiting is
// dropped at a switch, one already sent cannot be refused.
export const AUTO_ANALYZE = toggle(
  "auto analyze",
  "profile",
  getAutoAnalyze,
  (on) => setAutoAnalyze(on),
  SETTINGS["audio.auto_analyze"].defaultValue,
);
export const PREFER_LRCLIB = toggle(
  "prefer lrclib",
  "profile",
  getPreferLrclib,
  (on) => setPreferLrclib(on),
  SETTINGS["lyrics.prefer_lrclib"].defaultValue,
);

export const AUTO_START = toggle(
  "auto start",
  "app",
  getAutoStart,
  setAutoStart,
  SETTINGS["app.auto_start"].defaultValue,
);
export const MINIMIZE_TO_TRAY = toggle(
  "minimize to tray",
  "app",
  getMinimizeToTray,
  setMinimizeToTray,
  SETTINGS["app.minimize_to_tray"].defaultValue,
);
export const OFFLINE_MODE = toggle(
  "offline mode",
  "app",
  getOfflineMode,
  setOfflineMode,
  SETTINGS["network.offline_mode"].defaultValue,
);
export const DISCORD_RPC = toggle(
  "discord rpc",
  "app",
  getDiscordRpcEnabled,
  setDiscordRpcEnabled,
  SETTINGS["integrations.discord_rpc"].defaultValue,
);
export const TRACK_CHANGE_NOTIFICATION = toggle(
  "track change notification",
  "app",
  getNotificationsTrackChange,
  setNotificationsTrackChange,
  SETTINGS["notifications.track_change"].defaultValue,
);
export const CLIPS_IN_LIBRARY = toggle(
  "clips in library",
  "app",
  getClipsInLibrary,
  setClipsInLibrary,
  SETTINGS["media.clips_in_library"].defaultValue,
);

// ─── Choices ──────────────────────────────────────────────────────────

/** `""` is off: `null` already says that it has not been read. */
export const LYRICS_TRANSLATION: KeptSource<string> = {
  name: "lyrics translation",
  scope: "profile",
  read: async () => (await getLyricsTranslationLang()) ?? "",
  fallback: SETTINGS["lyrics.translation_lang"].defaultValue ?? "",
};
export const LYRICS_DESTINATION: KeptSource<LyricsDestination> = {
  name: "lyrics destination",
  scope: "app",
  read: getLyricsDefaultDestination,
  fallback: SETTINGS["lyrics.default_destination"].defaultValue,
};
export const BIO_SOURCE: KeptSource<BioSource> = {
  name: "bio source",
  scope: "app",
  read: getBioSource,
  fallback: SETTINGS["metadata.bio_source"].defaultValue,
};
export const BIO_LANGUAGE: KeptSource<BioLanguage> = {
  name: "bio language",
  scope: "app",
  read: getBioLanguage,
  fallback: SETTINGS["metadata.bio_language"].defaultValue,
};
export const UPDATE_CHANNEL: KeptSource<UpdateChannel> = {
  name: "update channel",
  scope: "app",
  read: getUpdateChannel,
  fallback: SETTINGS["updater.channel"].defaultValue,
};
export const UI_ZOOM: KeptSource<number> = {
  name: "ui zoom",
  scope: "app",
  read: getUiZoom,
  fallback: SETTINGS["ui.zoom_level"].defaultValue,
};

// ─── Services ─────────────────────────────────────────────────────────

export const DLNA_CONFIG: KeptSource<DlnaConfig> = {
  name: "dlna config",
  scope: "app",
  read: dlnaGetConfig,
  fallback: {
    enabled: SETTINGS["dlna.enabled"].defaultValue,
    server_name: SETTINGS["dlna.server_name"].defaultValue,
    port: SETTINGS["dlna.port"].defaultValue,
  },
};
export const DLNA_STATUS: KeptSource<DlnaStatus> = {
  name: "dlna status",
  scope: "app",
  read: dlnaGetStatus,
};
/** Holds the server's password, like the card did: never log a value. */
export const MPD_CONFIG: KeptSource<MpdConfig> = {
  name: "mpd config",
  scope: "app",
  read: mpdGetConfig,
  fallback: {
    enabled: SETTINGS["mpd.enabled"].defaultValue,
    port: SETTINGS["mpd.port"].defaultValue,
    password: "",
  },
};
export const MPD_STATUS: KeptSource<MpdStatus> = {
  name: "mpd status",
  scope: "app",
  read: mpdGetStatus,
};

export const BACKUP_CONFIG: KeptSource<BackupConfig> = {
  name: "backup config",
  scope: "app",
  read: getBackupConfig,
};
/** An empty catalogue when it cannot be read, so the card can say so. */
export const RADIO_CATALOGUE: KeptSource<RadioCatalogueStatus> = {
  name: "radio catalogue",
  scope: "app",
  read: radioCatalogueStatus,
  fallback: { count: 0, lastSyncedAt: null, localFirst: false },
};

export interface LastfmCredentials {
  key: string;
  secret: string;
}
/** The API key is the installation's; the session is the profile's. */
export const LASTFM_CREDENTIALS: KeptSource<LastfmCredentials> = {
  name: "lastfm credentials",
  scope: "app",
  read: async () => {
    const [key, secret] = await Promise.all([
      getLastfmApiKey(),
      getLastfmApiSecret(),
    ]);
    return { key: key ?? "", secret: secret ?? "" };
  },
  fallback: { key: "", secret: "" },
};
export const LASTFM_STATUS: KeptSource<LastfmStatus> = {
  name: "lastfm status",
  scope: "profile",
  read: lastfmGetStatus,
};
