import {
  useProfileSetting,
  type ProfileSettingOptions,
} from "./useProfileSetting";

/** `recent`: last added to first. `name`: alphabetical, in folders. */
export type PlaylistPickerSort = "recent" | "name";

const DEFAULT: PlaylistPickerSort = "recent";

const OPTIONS: ProfileSettingOptions<PlaylistPickerSort> = {
  key: "ui.playlist_picker_sort",
  defaultValue: DEFAULT,
  parse: (raw) => (raw === "name" || raw === "recent" ? raw : DEFAULT),
  serialize: (value) => value,
  valueType: "string",
  event: "waveflow:playlist-picker-sort-changed",
  label: "usePlaylistPickerSort",
};

/** How the "Add to playlist" window lists the playlists, per profile. A
 *  control of that window, like a table's sort, and not a Settings entry. */
export function usePlaylistPickerSort() {
  const { value, setValue } = useProfileSetting(OPTIONS);
  return [value, setValue] as const;
}
