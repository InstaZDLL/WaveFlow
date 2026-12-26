import { ThemeProvider } from "./contexts/ThemeContext";
import { ContrastProvider } from "./contexts/ContrastContext";
import { EffectsProvider } from "./contexts/EffectsContext";
import { SkinProvider } from "./contexts/SkinContext";
import { PlayerProvider } from "./contexts/PlayerContext";
import { ProfileProvider } from "./contexts/ProfileContext";
import { LibraryProvider } from "./contexts/LibraryContext";
import { PlaylistProvider } from "./contexts/PlaylistContext";
import { PlaylistPickerProvider } from "./contexts/PlaylistPickerContext";
import { SidebarPinsProvider } from "./contexts/SidebarPinsContext";
import { RemoteSourceProvider } from "./contexts/RemoteSourceContext";
import { AppLayout } from "./components/layout/AppLayout";
import { AccentSync } from "./components/common/AccentSync";

export default function App() {
  return (
    // ProfileProvider on the outside so ThemeProvider + SkinProvider can
    // `useProfile()` to scope theme + skin choices per-profile
    // (persisted in `profile_setting['appearance.{theme,skin}.id']`).
    // First-paint stays flash-free because both providers cache the
    // last-applied id in localStorage and read it synchronously at
    // mount; the DB read is async and just confirms / overrides when
    // the active profile differs from the cached one.
    <ProfileProvider>
      <ThemeProvider>
        {/* Contrast composes with theme and skin rather than replacing
            either -- it owns its own `data-contrast` attribute and
            neither of the two below writes it. Inside ThemeProvider
            because the high-contrast palette differs by mode, so the
            `dark` class has to be settled before it is read. */}
        <ContrastProvider>
          {/* The effects level stamps `data-effects`, which no other
              provider writes either. */}
          <EffectsProvider>
            {/* SkinProvider sits inside ThemeProvider so a future
            theme-aware skin (e.g. a skin that adjusts surface
            contrast for the active theme's mode) can read
            `useTheme()` from inside. Skins themselves don't
            currently depend on themes, but the nesting is the
            cheap-to-keep-right option. */}
            <SkinProvider>
              <LibraryProvider>
                <PlaylistProvider>
                  {/* One read of the sidebar pins per change, for the
                      sidebar, the playlist menus and the grids alike. */}
                  <SidebarPinsProvider>
                    <PlayerProvider>
                      {/* One owner of the remote-source state so a single
                    `waveflow:remote-changed` event fans out one refresh
                    to every consumer (sidebar, create-playlist modal). */}
                      <RemoteSourceProvider>
                        {/* Under PlayerProvider: the cover accent follows
                        the playing track. */}
                        <AccentSync />
                        {/* The "Add to playlist" window every surface opens. */}
                        <PlaylistPickerProvider>
                          <AppLayout />
                        </PlaylistPickerProvider>
                      </RemoteSourceProvider>
                    </PlayerProvider>
                  </SidebarPinsProvider>
                </PlaylistProvider>
              </LibraryProvider>
            </SkinProvider>
          </EffectsProvider>
        </ContrastProvider>
      </ThemeProvider>
    </ProfileProvider>
  );
}
