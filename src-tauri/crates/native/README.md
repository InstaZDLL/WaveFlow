# WaveFlow Native · Studio experiment

This workspace member runs the Studio desktop interface in Rust and GPUI. It does not link the Tauri application or a WebView. The native app reuses WaveFlow Core for local audio decoding, resampling, metadata, cover art, and lyrics parsing. CPAL connects that pipeline to the default audio device.

From the repository root:

```sh
cargo run --locked --manifest-path src-tauri/Cargo.toml -p waveflow-native
```

Use **Import folder** on Home, or pass a directory for a temporary session:

```sh
cargo run --locked --manifest-path src-tauri/Cargo.toml -p waveflow-native -- \
  --library "$HOME/.wf-bench/library"
```

The default app stores its imported folders, preferences, theme, volume, likes, history, playlists, radio stations and favourites, and Release Radar cache under the OS configuration directory in `waveflow-native/studio.json`. It does not read or modify the Tauri profile. Cover art from tags is cached in the native app’s own cache directory. The `--library` and `--reference` modes do not write to the saved native profile.

Studio includes light and dark themes, the library views, album details, search, likes and listening history, local playback with seek and queue controls, and synced lyrics. The player’s cover opens the immersive view, which has tabs for lyrics, queue, and the current album’s tracklist. The mini-player is a separate GPUI window sharing the same transport. Its pin requests floating behavior above the main WaveFlow window, subject to the window manager. It closes with the main window.

Open **Settings** from the profile menu or with `Ctrl+,` (`Cmd+,` on macOS). Native preferences include the profile picture, theme, single-click play, immersive layout, mini-player floating, volume, and lyric following. The lyrics panel automatically reads LRC and TTML sidecars and supports opening a lyrics file manually. `Space` toggles playback and `Ctrl+F` or `Cmd+F` focuses global search.

Studio opens local playlists from the sidebar and the Library’s **Playlists** tab. Create a playlist, save the current queue under a name, or import an M3U/M3U8 playlist of local files. A track’s menu and the album header can add library tracks to an existing or a new playlist. The playlist page can play or shuffle, edit the name and description, reorder or remove tracks, export an M3U8, and delete the playlist without touching music files. Paths not yet in the library remain visible but cannot be played until the files are scanned. Saved queues from earlier native builds are read as playlists. The smart playlist editor supports the entire library or one rule based on artist, genre, album, likes, a minimum rating, or lossless audio, with a match count, sort order and optional track limit. The regular playlist editor has a live cover, header colour and icon preview. Lists refresh on a rescan and when the relevant local metadata changes. The share button copies the artist and title list without file paths. Publishing to a server and the full Tauri smart rule tree are not available.

Web Radio can search Radio Browser, save and favourite stations, import M3U/PLS station lists, and play compatible direct HTTP(S) audio streams. HLS is not supported. Release Radar checks MusicBrainz on demand for up to 12 of the most represented artists in the local library, stores the results, and plays matching local releases. The Extensions page can read the official WaveFlow catalogue and show declared permissions. It does not install or run plugins. Offline Mode is shared by the three screens and leaves local music playback available. Directory and catalogue requests are made on demand.

This is not a drop-in replacement for Tauri. Network libraries, multiple profiles, plugin execution, tag editing, exclusive devices, Mood Radio analysis, and the other skins are out of scope for the current port. A few Studio buttons remain visible for layout comparison but do not implement their original actions.

On Linux the standard window uses Studio’s own title strip with native minimize, maximize/restore and close actions where supported by the window manager. The profile menu links to local profile settings, statistics, general settings, the in-app Feedback page and About. The track menu provides queue actions, library radio, ratings, moods and file properties. The transport menu can select an audio device, change speed or pitch, use EQ presets, set an A–B loop or pause playback on a timer. Live radio does not change speed or transpose. The Appearance section previews Studio themes and supports an independent accent palette.

## Checks

```sh
cargo fmt --manifest-path src-tauri/Cargo.toml -p waveflow-native -- --check
cargo check --locked --manifest-path src-tauri/Cargo.toml -p waveflow-native --all-targets
cargo test --locked --manifest-path src-tauri/Cargo.toml -p waveflow-native
```

The Linux build uses the Wayland or X11 backend selected by the session. The Fedora xkbcommon build fallback supplies a link name in Cargo’s build directory when the host has the versioned runtime library but no unversioned symlink. No system file is changed. Windows and macOS have not been validated.

### Visual comparison

The reference scripts use a separate Tauri sandbox and WaveFlow’s synthetic music library. They do not use your real music. Build the Tauri release app first or pass its binary to `capture.ts`.

```sh
bash scripts/bench/webkitgtk/gen-library.sh "$HOME/.wf-bench/library"
bun scripts/native-reference/capture.ts --out "$HOME/.wf-native/reference/local"
```

With X11 or Xvfb, Python Xlib, Pillow, and ImageMagick installed:

```sh
python3 scripts/native-reference/compare-native.py \
  --reference "$HOME/.wf-native/reference/local" \
  --out /tmp/waveflow-studio-comparison
```

The script opens each of the 17 reference states with a frozen native transport instead of playing audio. It records native PNGs, absolute pixel differences, and exact-match and error statistics by region at 1440×900. Use `--only albums,tracks,home-lyrics` to check individual screens. An Xvfb screen of at least 3200×2000 also supports `--scale 1.25`, `--scale 1.5`, or `--scale 2`. Those runs validate the native render and physical dimensions. They require same-size Tauri captures for pixel comparison.

The reference is a visual target, not a pass threshold. Fonts and image sampling differ by renderer. The Home modules, tabs at narrower widths, and right-side panels still have measurable differences.


For the additional interfaces, capture a second reference session and compare just the ported states:

```sh
bun scripts/native-reference/capture.ts --extras --out "$HOME/.wf-native/reference/interfaces"
python3 scripts/native-reference/compare-native.py --extras \
  --reference "$HOME/.wf-native/reference/interfaces" \
  --out /tmp/waveflow-studio-interfaces
```

The immersive view uses a precomputed cover background and synced lyrics but does not yet implement Canvas, motion covers, theater auto-hide or the spectrum visualizer. The mini-player floats relative to WaveFlow where supported, not necessarily above other applications. The Radio, Release Radar and Extensions comparison uses offline states to keep screenshots independent of network responses.

For the playlist reference, use a separate Tauri sandbox. The capture seeds eight tracks from the fixture library into a playlist named Studio Sessions.

```sh
bun scripts/native-reference/capture.ts --only playlist \
  --sandbox "$HOME/.wf-native/playlist-sandbox" --out /tmp/waveflow-playlist-reference
python3 scripts/native-reference/compare-native.py --only playlist \
  --reference /tmp/waveflow-playlist-reference --out /tmp/waveflow-playlist-comparison
```
