import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { listen } from "@tauri-apps/api/event";
import {
  PLAYLISTS_SETTLED_EVENT,
  remoteGetStatus,
  remoteListPlaylists,
} from "../lib/tauri/remoteServer";
import { useProfile } from "../hooks/useProfile";
import {
  RemoteSourceContext,
  type RemoteSourceState,
} from "../hooks/useRemoteSource";

interface Source {
  /** The profile it was read for. */
  profileId: number | null;
  available: boolean;
  serverName: string | null;
  playlists: RemoteSourceState["playlists"];
}

const NO_SOURCE: Source = {
  profileId: null,
  available: false,
  serverName: null,
  playlists: [],
};

/**
 * Single owner of the "Remote source" state (RFC-005). Holds the status +
 * playlist list and the one `waveflow:remote-changed` listener, so every
 * consumer — the sidebar section, the create-playlist modal — reads the
 * same snapshot and one event triggers one refresh, not one per mounted
 * `useRemoteSource` caller.
 *
 * Mounted unconditionally: in a stock build `remote_get_status` is not a
 * registered command, so `available` stays `false` and every consumer
 * renders nothing.
 */
export function RemoteSourceProvider({ children }: { children: ReactNode }) {
  const profileId = useProfile().activeProfile?.id ?? null;
  // The binding is the profile's, and so are the folders its playlists are
  // filed in: what was read for one profile is not shown to another.
  const [source, setSource] = useState<Source>(NO_SOURCE);
  const { available, serverName, playlists } =
    source.profileId === profileId ? source : NO_SOURCE;
  // Monotonic token so a slow pass can't overwrite a newer one: bursts of
  // `waveflow:remote-changed` fire overlapping refreshes, and without this
  // an older status/list response landing last would clobber fresher data.
  const seqRef = useRef(0);
  // The profile on screen: a refresh asked for by what was done in the last
  // one would get this one's playlists under that one's name.
  const shownRef = useRef(profileId);
  const refresh = useCallback(() => {
    if (shownRef.current !== profileId) return;
    const seq = ++seqRef.current;
    const isCurrent = () => seq === seqRef.current;
    void (async () => {
      try {
        const status = await remoteGetStatus();
        if (!isCurrent()) return;
        if (!status.signed_in) {
          setSource(NO_SOURCE);
          return;
        }
        const serverName =
          hostOf(status.server_url) ?? status.username ?? "Remote";
        setSource((prev) => ({
          profileId,
          available: true,
          serverName,
          playlists: prev.profileId === profileId ? prev.playlists : [],
        }));
        try {
          const list = await remoteListPlaylists();
          if (isCurrent()) setSource((prev) => ({ ...prev, playlists: list }));
        } catch {
          // Signed in but the list call failed (offline, transient): keep
          // the section visible with whatever we last had rather than
          // making it vanish under the user.
        }
      } catch {
        // The command may be absent (sync_v2 off), and nothing was ever
        // shown. Once this profile's source has been, the failure is
        // transient: the last state stays instead of flipping off.
      }
    })();
  }, [profileId]);

  useEffect(() => {
    shownRef.current = profileId;
    refresh();
    const onChange = () => refresh();
    window.addEventListener("waveflow:remote-changed", onChange);
    // A playlist's creation left, or was refused, after the gesture that
    // queued it was answered.
    const settled = listen(PLAYLISTS_SETTLED_EVENT, onChange);
    // Another device renamed or made one, or the journal settled a change.
    const synced = listen("remote:synced", onChange);
    return () => {
      window.removeEventListener("waveflow:remote-changed", onChange);
      void settled.then((stop) => stop());
      void synced.then((stop) => stop());
    };
  }, [refresh, profileId]);

  const value = useMemo<RemoteSourceState>(
    () => ({ available, serverName, playlists, refresh }),
    [available, serverName, playlists, refresh],
  );

  return (
    <RemoteSourceContext.Provider value={value}>
      {children}
    </RemoteSourceContext.Provider>
  );
}

function hostOf(url: string | null): string | null {
  if (!url) return null;
  try {
    return new URL(url).host;
  } catch {
    return url;
  }
}
