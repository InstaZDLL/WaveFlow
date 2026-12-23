import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { ProfileContext } from "../hooks/useProfile";
import {
  createProfile as apiCreateProfile,
  deleteProfile as apiDeleteProfile,
  getActiveProfile,
  listProfiles,
  renameProfile as apiRenameProfile,
  setProfileAvatar as apiSetProfileAvatar,
  clearProfileAvatar as apiClearProfileAvatar,
  switchProfile as apiSwitchProfile,
  type CreateProfileInput,
  type Profile,
} from "../lib/tauri/profile";
import {
  keptProfileSwitchEnded,
  keptProfileSwitchStarted,
} from "../lib/keptSettings";
import { refreshHiResBadgeVisibility } from "../hooks/useHiResBadgeVisibility";
import { forgetProfileRows } from "../lib/profileRows";

export function ProfileProvider({ children }: { children: ReactNode }) {
  const [profiles, setProfiles] = useState<Profile[]>([]);
  const [activeProfile, setActiveProfile] = useState<Profile | null>(null);
  const [isLoading, setIsLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  // Bumped as a switch starts and ends: an answer asked for before does
  // not say where the last one left things.
  const switchSeq = useRef(0);

  const refresh = useCallback(async () => {
    const seq = switchSeq.current;
    try {
      const [list, active] = await Promise.all([
        listProfiles(),
        getActiveProfile(),
      ]);
      setProfiles(list);
      if (seq === switchSeq.current) setActiveProfile(active);
      setError(null);
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      setError(message);
      console.error("[ProfileContext] failed to load profiles", err);
    }
  }, []);

  // Initial load: fires once on mount, after the backend has finished
  // bootstrapping (which guarantees at least one profile is active).
  useEffect(() => {
    let cancelled = false;
    (async () => {
      setIsLoading(true);
      try {
        const [list, active] = await Promise.all([
          listProfiles(),
          getActiveProfile(),
        ]);
        if (cancelled) return;
        setProfiles(list);
        setActiveProfile(active);
        setError(null);
      } catch (err) {
        if (cancelled) return;
        const message = err instanceof Error ? err.message : String(err);
        setError(message);
        console.error("[ProfileContext] initial load failed", err);
      } finally {
        if (!cancelled) setIsLoading(false);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, []);

  // A switch to `target` failed. The backend can fail after the new profile
  // is up (recording it as the last one used comes last), so it says which
  // one it answers for, and what is shown follows. Asked until it does:
  // the settings of the page stay as they are meanwhile, neither read nor
  // changed, since they could be the other profile's.
  const settleFailedSwitch = useCallback(async (target: number) => {
    for (;;) {
      const seq = switchSeq.current;
      const active = await getActiveProfile().catch(() => null);
      if (active && seq === switchSeq.current) {
        if (active.id === target) {
          forgetProfileRows();
          refreshHiResBadgeVisibility();
          setActiveProfile(active);
        }
        keptProfileSwitchEnded(active.id);
        return;
      }
      await new Promise((resolve) => window.setTimeout(resolve, 1000));
    }
  }, []);

  const switchProfile = useCallback(
    async (profileId: number) => {
      try {
        // The settings kept from one page to the next are the profile's:
        // told around the switch, so nothing read across it is kept.
        keptProfileSwitchStarted();
        switchSeq.current += 1;
        let updated: Profile;
        try {
          updated = await apiSwitchProfile(profileId);
        } catch (err) {
          switchSeq.current += 1;
          void settleFailedSwitch(profileId);
          throw err;
        }
        switchSeq.current += 1;
        forgetProfileRows();
        refreshHiResBadgeVisibility();
        keptProfileSwitchEnded(updated.id);
        setActiveProfile(updated);
        // `last_used_at` changed, so the ordering of `profiles` may differ.
        await refresh();
      } catch (err) {
        const message = err instanceof Error ? err.message : String(err);
        setError(message);
        throw err;
      }
    },
    [refresh, settleFailedSwitch],
  );

  const createProfile = useCallback(
    async (input: CreateProfileInput) => {
      try {
        const created = await apiCreateProfile(input);
        await refresh();
        return created;
      } catch (err) {
        const message = err instanceof Error ? err.message : String(err);
        setError(message);
        throw err;
      }
    },
    [refresh],
  );

  const deleteProfile = useCallback(
    async (profileId: number) => {
      try {
        await apiDeleteProfile(profileId);
        await refresh();
      } catch (err) {
        const message = err instanceof Error ? err.message : String(err);
        setError(message);
        throw err;
      }
    },
    [refresh],
  );

  const renameProfile = useCallback(
    async (profileId: number, name: string) => {
      try {
        const updated = await apiRenameProfile(profileId, name);
        // Optimistic update so the sidebar/header reflect the new name
        // before the next list fetch resolves.
        setActiveProfile((current) =>
          current && current.id === profileId ? updated : current,
        );
        await refresh();
        return updated;
      } catch (err) {
        const message = err instanceof Error ? err.message : String(err);
        setError(message);
        throw err;
      }
    },
    [refresh],
  );

  // The returned row replaces the one held, in the list and as the active
  // profile, so every avatar repaints at once; the list is not re-read,
  // since a picture changes neither its order nor its members. A refusal
  // is the caller's to show, not the provider's `error`.
  const applyUpdated = useCallback((updated: Profile) => {
    setProfiles((list) => list.map((p) => (p.id === updated.id ? updated : p)));
    setActiveProfile((current) =>
      current && current.id === updated.id ? updated : current,
    );
    return updated;
  }, []);

  const setProfileAvatar = useCallback(
    async (profileId: number, filePath: string) =>
      applyUpdated(await apiSetProfileAvatar(profileId, filePath)),
    [applyUpdated],
  );

  const clearProfileAvatar = useCallback(
    async (profileId: number) =>
      applyUpdated(await apiClearProfileAvatar(profileId)),
    [applyUpdated],
  );

  return (
    <ProfileContext.Provider
      value={{
        profiles,
        activeProfile,
        isLoading,
        error,
        refresh,
        switchProfile,
        createProfile,
        deleteProfile,
        renameProfile,
        setProfileAvatar,
        clearProfileAvatar,
      }}
    >
      {children}
    </ProfileContext.Provider>
  );
}
