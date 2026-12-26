import { invoke } from "./invoke";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export interface EqPresetEntry {
  key: string;
  gains: number[];
}

export interface EqSnapshot {
  enabled: boolean;
  bands_db: number[];
  band_freqs: number[];
  max_gain_db: number;
  presets: EqPresetEntry[];
  /** The parametric filters play in place of the six bands. */
  advanced: boolean;
  parametric: ParametricEq;
  profiles: EqProfile[];
  limits: ParametricLimits;
}

export type EqFilterKind = "peaking" | "low_shelf" | "high_shelf";

export interface EqFilter {
  enabled: boolean;
  kind: EqFilterKind;
  freq_hz: number;
  gain_db: number;
  q: number;
}

/** The whole advanced setting. `preamp.db` is the value set by hand, kept
 *  while the automatic preamp is in use. */
export interface ParametricEq {
  preamp: { auto: boolean; db: number };
  filters: EqFilter[];
}

/** An advanced setting the user named. */
export interface EqProfile {
  name: string;
  setting: ParametricEq;
}

/** `[low, high]` */
export type Bounds = readonly [number, number];

export interface ParametricLimits {
  filters: number;
  freq_hz: Bounds;
  gain_db: Bounds;
  q: Bounds;
  preamp_db: Bounds;
  profiles: number;
}

/** What an advanced setting does at the rate of the output. */
export interface EqResponse {
  /** `[Hz, dB]`, the preamp left out, in order of frequency. */
  points: [number, number][];
  /** The preamp in force, automatic or not. */
  preamp_db: number;
  /** How far a full-scale signal can go over full scale; 0 when it
   *  cannot. */
  over_db: number;
}

export type EqSkipReason =
  | "unsupported"
  | "scoped"
  | "out_of_range"
  | "too_many"
  | "unreadable"
  | "unknown_unit"
  | "partial_preamp";

/** What a text file holds. Reading it changes nothing. */
export interface EqImport {
  setting: ParametricEq;
  name: string | null;
  skipped_count: number;
  /** The first of the lines left out. */
  skipped: { number: number; text: string; reason: EqSkipReason }[];
}

export function playerGetEq(): Promise<EqSnapshot> {
  return invoke<EqSnapshot>("player_get_eq");
}

export function playerSetEqEnabled(enabled: boolean): Promise<void> {
  return invoke<void>("player_set_eq_enabled", { enabled });
}

export function playerSetEqBand(index: number, gainDb: number): Promise<void> {
  return invoke<void>("player_set_eq_band", { index, gainDb });
}

export function playerSetEqPreset(presetKey: string): Promise<void> {
  return invoke<void>("player_set_eq_preset", { presetKey });
}

export function playerSetEqAdvanced(
  advanced: boolean,
  expectedProfileId: number | null = null,
): Promise<void> {
  return invoke<void>("player_set_eq_advanced", {
    advanced,
    expectedProfileId,
  });
}

export function playerSetParametricEq(
  setting: ParametricEq,
  expectedProfileId: number | null = null,
): Promise<void> {
  return invoke<void>("player_set_parametric_eq", {
    setting,
    expectedProfileId,
  });
}

export function playerEqResponse(setting: ParametricEq): Promise<EqResponse> {
  return invoke<EqResponse>("player_eq_response", { setting });
}

/** `name` as the backend keeps it (`profile_name`): one line, at most 60
 *  characters, a single space between words. Empty when nothing is left. */
export function eqProfileName(name: string): string {
  const line = name
    .split(/[\p{White_Space}\p{Cc}]+/u)
    .filter(Boolean)
    .join(" ");
  return [...line].slice(0, 60).join("").trimEnd();
}

/** Keep `setting` under `name`. Fails when another one has that name,
 *  unless it is to be `replace`d. */
export function playerSaveEqProfile(
  name: string,
  setting: ParametricEq,
  replace: boolean,
  expectedProfileId: number | null = null,
): Promise<void> {
  return invoke<void>("player_save_eq_profile", {
    name,
    setting,
    replace,
    expectedProfileId,
  });
}

export function playerDeleteEqProfile(
  name: string,
  expectedProfileId: number | null = null,
): Promise<void> {
  return invoke<void>("player_delete_eq_profile", { name, expectedProfileId });
}

/** Read a file in the Equalizer APO / AutoEQ text format. */
export function playerReadEqFile(path: string): Promise<EqImport> {
  return invoke<EqImport>("player_read_eq_file", { path });
}

/** Write `setting` in that format, with the preamp in force. */
export function playerWriteEqFile(
  path: string,
  setting: ParametricEq,
): Promise<void> {
  return invoke<void>("player_write_eq_file", { path, setting });
}

/** Whether two advanced settings sound the same. */
export function sameParametricEq(a: ParametricEq, b: ParametricEq): boolean {
  return (
    a.preamp.auto === b.preamp.auto &&
    // The value set by hand does nothing while the preamp is automatic.
    (a.preamp.auto || a.preamp.db === b.preamp.db) &&
    a.filters.length === b.filters.length &&
    a.filters.every((f, i) => {
      const g = b.filters[i];
      return (
        f.enabled === g.enabled &&
        f.kind === g.kind &&
        f.freq_hz === g.freq_hz &&
        f.gain_db === g.gain_db &&
        f.q === g.q
      );
    })
  );
}

/** Whether two advanced settings are the same in everything they hold, the
 *  preamp kept for later included. */
export function identicalParametricEq(
  a: ParametricEq,
  b: ParametricEq,
): boolean {
  return a.preamp.db === b.preamp.db && sameParametricEq(a, b);
}

/**
 * Subscribe to backend-broadcast EQ snapshots. Fired after every change
 * of the equalizer, six bands and advanced alike, so a
 * second surface (e.g. the player-bar popup) that mutated the engine
 * doesn't leave the Settings card showing stale state — and vice
 * versa. See issue #166.
 */
export function playerOnEq(
  handler: (snapshot: EqSnapshot) => void,
): Promise<UnlistenFn> {
  return listen<EqSnapshot>("player:eq", (event) => handler(event.payload));
}
