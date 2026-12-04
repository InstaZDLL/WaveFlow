import { useProfileBooleanSetting } from "./useProfileSetting";
import { SETTINGS } from "../lib/settingsRegistry";

const KEY = "wavesync.allow_private_vpn";

/** Broadcast after a successful write so every mounted consumer
 *  re-reads in one go. */
export const WAVESYNC_VPN_EVENT = "waveflow:wavesync-vpn";

/** Default OFF: the block a mesh VPN numbers its devices from is also the
 *  one carriers number their customers from (RFC-010 decision 1). */
const DEFAULT_ENABLED = SETTINGS[KEY].defaultValue;

export interface WaveSyncVpn {
  enabled: boolean;
  /** `false` until the stored preference has been read for the active
   *  profile. */
  resolved: boolean;
  setEnabled: (next: boolean) => Promise<void>;
}

/**
 * Per-profile preference: WaveSync also lets in, and joins, an address of
 * the shared block `100.64.0.0/10`, which a private mesh VPN numbers its
 * devices from, and only while this machine has an address there itself.
 *
 * The backend reads the same key in `wavesync::allow_private_vpn` when a
 * session starts, joins or looks around, so a change applies from the next
 * of those; a session running keeps the rule it started with.
 */
export function useWaveSyncVpn(): WaveSyncVpn {
  const { value, ready, setValue } = useProfileBooleanSetting({
    key: KEY,
    defaultValue: DEFAULT_ENABLED,
    event: WAVESYNC_VPN_EVENT,
    label: "useWaveSyncVpn",
  });
  return { enabled: value, resolved: ready, setEnabled: setValue };
}
