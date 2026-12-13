import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { holdMainPageWork } from "../../lib/mainPageWork";
import { createPortal } from "react-dom";
import { useTranslation } from "react-i18next";
import { motion } from "framer-motion";
import {
  ExternalLink,
  ImageUp,
  Pencil,
  RotateCcw,
  Save,
  Sparkles,
  TriangleAlert,
  X,
} from "lucide-react";
import { revealItemInDir } from "@tauri-apps/plugin-opener";
import {
  displayTrackPath,
  isNetworkPath,
  useNetworkSources,
} from "../../lib/networkTracks";
import { Artwork } from "./Artwork";
import { HiResBadge } from "./HiResBadge";
import {
  formatDuration,
  getTrack,
  getTrackArtists,
  getTrackCredits,
  getTrackFileStamp,
  getTrackGenres,
  isFileChangedOnDisk,
  rereadTrackFolder,
  setTrackRating,
  updateTrackCover,
  updateTrackTags,
  type Track,
  type TrackCredits,
  type TrackEdit,
} from "../../lib/tauri/track";
import { StarRating } from "./StarRating";
import { TagCombobox, type SuggestionGroup } from "./TagCombobox";
import { splitGenres } from "../../lib/genres";
import {
  listGenres,
  searchAlbums,
  searchArtists,
} from "../../lib/tauri/browse";
import { GENRE_PRESETS } from "../../lib/genrePresets";
import { pickFile } from "../../lib/tauri/dialog";
import { useTrackUpdated } from "../../hooks/useTrackUpdated";
import {
  getTrackMusicBrainzCredits,
  type TrackCredit,
} from "../../lib/tauri/enrichment";
import { useModalA11y } from "../../hooks/useModalA11y";
import { TrackSpectrogramPanel } from "./TrackSpectrogram";
import { formatMusicalKey } from "../../lib/musicalKey";
import {
  analyzeTrack,
  getTrackAnalysis,
  type TrackAnalysis,
} from "../../lib/tauri/analysis";
import { backendErrorText } from "../../lib/backendError";

interface TrackPropertiesModalProps {
  track: Track | null;
  onClose: () => void;
}

/**
 * Foobar2000-style "Properties" dialog. Renders every spec we know
 * about a track: file metadata (title / album / artist / year / track
 * number), audio characteristics (codec / bit depth / sample rate /
 * channels / bitrate) and on-disk info (path / size / added at).
 *
 * Hidden when `track` is null so the parent can keep the modal
 * mounted and just clear the track to dismiss.
 */
export function TrackPropertiesModal({
  track: trackProp,
  onClose,
}: TrackPropertiesModalProps) {
  const { t, i18n } = useTranslation();
  // Local mirror of the prop track so the cover / metadata can refresh
  // in-place after a save without forcing the parent to refetch and
  // pass new props down. The parent re-keys this component on
  // `track.id`, so we just lazy-init from the prop here and let the
  // `track:updated` listener below refetch when the user saves —
  // never sync the prop back through a useEffect (would trip the
  // cascading-render lint AND be redundant given the key strategy).
  const [track, setTrack] = useState<Track | null>(trackProp);
  // Modal a11y — Escape to close + focus trap. `track != null` doubles
  // as the open state since the modal returns `null` when there's no
  // track (see early-return at the bottom of the function).
  const dialogRef = useModalA11y<HTMLDivElement>(track != null, onClose);
  // Whether the form is open, read by the listener below (`editing` is
  // declared further down), and a bulk change seen while it was.
  const editingRef = useRef(false);
  const refreshAfterEdit = useRef(false);
  useTrackUpdated(
    useCallback(
      // `null`: many tracks changed at once, this one maybe among them.
      async (id: number | null) => {
        if (track == null || (id !== null && id !== track.id)) return;
        // A new row rehydrates the form and closes it. A bulk change (a
        // rating copied from the server) is not worth a draft: the rating
        // is not on the form, so the row is read once the form closes.
        if (id === null && editingRef.current) {
          refreshAfterEdit.current = true;
          return;
        }
        try {
          const fresh = await getTrack(track.id);
          // A bulk change read while the form opened: applying it now would
          // replace the draft, so it waits for the form to close. A change
          // to this track alone (its cover, written from this dialog) is
          // applied as before, since it also renews the file stamp the
          // next save is checked against.
          if (id === null && editingRef.current) {
            refreshAfterEdit.current = true;
            return;
          }
          if (fresh) setTrack(fresh);
        } catch (err) {
          console.error("[TrackProperties] get_track failed", err);
        }
      },
      [track],
    ),
  );

  const [analysis, setAnalysis] = useState<TrackAnalysis | null>(null);
  const [analyzing, setAnalyzing] = useState(false);

  // Optimistic rating override — clicking a star paints the new value
  // immediately and rolls back if the backend rejects the write. Kept
  // separate from `track.rating` so the rollback can fall back to the
  // server-truth without an extra fetch.
  const [ratingOverride, setRatingOverride] = useState<number | null | "none">(
    "none",
  );
  const handleSetRating = useCallback(
    async (next: number | null) => {
      if (!track) return;
      setRatingOverride(next);
      try {
        await setTrackRating(track.id, next);
        // Server emits `track:updated` → useTrackUpdated refetches →
        // track.rating reflects the new value → drop the override.
        setRatingOverride("none");
      } catch (err) {
        console.error("[TrackProperties] set_track_rating failed", err);
        setRatingOverride("none");
      }
    },
    [track],
  );

  // Edit mode state. The form is keyed on the parent-supplied
  // `track`, so opening the modal on a fresh track resets every
  // input via the parent's re-mount (see the props.key on
  // `<TrackPropertiesModal>`). Saving fires `track:updated` from
  // the backend; consuming views listen and refetch.
  const [editing, setEditing] = useState(false);
  const [saving, setSaving] = useState(false);
  // The form being edited lives only in this page: close-to-tray keeps the
  // window hidden rather than letting its webview go while it is open.
  const holdsWork = editing || saving;
  useEffect(() => {
    editingRef.current = editing;
    if (editing || !refreshAfterEdit.current || track == null) return;
    const trackId = track.id;
    getTrack(trackId)
      .then((fresh) => {
        // Reopened meanwhile: the request stands for the next close.
        if (editingRef.current) return;
        refreshAfterEdit.current = false;
        if (fresh) setTrack(fresh);
      })
      .catch((err) =>
        console.error("[TrackProperties] get_track failed", err),
      );
  }, [editing, track]);
  useLayoutEffect(() => {
    if (!holdsWork) return;
    holdMainPageWork("track-properties", true);
    return () => holdMainPageWork("track-properties", false);
  }, [holdsWork]);
  // Last save failure, rendered under the form. Writing tags can fail
  // for reasons the user can act on — a read-only file, a container we
  // can't tag — and the dialog used to swallow all of them into a
  // console line while looking like nothing had happened.
  const [saveError, setSaveError] = useState<string | null>(null);
  // The file's stamp (size + modification time) as of the values the
  // dialog shows, handed back with the save. The form writes the title,
  // numbers and year back whether or not they were touched, so a file
  // another tagger rewrote while the dialog was open would lose that
  // change; with the stamp, the backend refuses the save instead.
  // `null` until loaded, and Save stays disabled until then: the stamp
  // has to be the one read with the values the form shows. Taken at the
  // click instead, it would already include the change it is meant to
  // catch.
  const networkSources = useNetworkSources();
  const [fileStamp, setFileStamp] = useState<string | null>(null);
  // The stamp could not be read: the file is gone, moved or unreadable.
  // Save stays disabled, and the dialog says why and offers to reload.
  // Reload, not just re-stamp: a file that comes back may have been
  // retagged meanwhile, and a fresh stamp over the form's old values
  // would let the save overwrite that change after all.
  const [stampUnavailable, setStampUnavailable] = useState(false);
  // The stamp a reload validated against the values it put in the form.
  // The reload changes `track`, which re-runs the stamp fetch below; that
  // fetch must hand this one back rather than read the file again, or a
  // write landing in between would be stamped over the older values.
  const reloadedStampRef = useRef<string | null>(null);
  // Set once the file is known to differ from the form (a save refused,
  // or a reload that saw the file move). Until a reload whose two stamps
  // agree clears it, no stamp is restored, not by a fetch already in
  // flight nor by one a later `track:updated` starts, since those would
  // re-enable Save over the stale values.
  const staleRef = useRef(false);
  // Set when a save was refused for that reason: the error then offers
  // to reload the values from the file instead of repeating the save.
  const [fileChanged, setFileChanged] = useState(false);
  // Genres as they stand in the database, loaded alongside the track.
  // `null` means "not loaded yet", which is what gates the save below.
  const [genres, setGenres] = useState<string[] | null>(null);
  // Whether the user typed in the genre field since it was last saved.
  // The prefill and the field can differ without anyone touching it: a
  // genre stored before #729 ("Alternative\\Rock") splits into a
  // different list than the one row it is, and a save made for the title
  // alone must not rewrite the genres.
  const [genreTouched, setGenreTouched] = useState(false);
  // The credited artists, from their own fetch: see `getTrackArtists`.
  const [artists, setArtists] = useState<string[] | null>(null);
  // Album Artist and composer, from their own fetch too: neither is on
  // the `Track` row. `null` until it lands, which keeps both fields
  // locked and out of the payload, for the reason the genre is.
  const [credits, setCredits] = useState<TrackCredits | null>(null);
  // The track as it is now, for the credits fetch: a refresh can land
  // while it is in flight, and the display form to replace is the new one.
  const trackRef = useRef(track);
  useEffect(() => {
    trackRef.current = track;
  }, [track]);
  // Read by the form hydration, which can run after the credits landed:
  // a closure would still see them missing and put "A, B" back.
  const artistsRef = useRef(artists);
  useEffect(() => {
    artistsRef.current = artists;
  }, [artists]);
  const [form, setForm] = useState<{
    title: string;
    artist: string;
    album: string;
    year: string;
    track_number: string;
    disc_number: string;
    genre: string;
    album_artist: string;
    composer: string;
  }>({
    title: "",
    artist: "",
    album: "",
    year: "",
    track_number: "",
    disc_number: "",
    genre: "",
    album_artist: "",
    composer: "",
  });

  // Fetch the cached analysis whenever the dialog opens on a new
  // track. The parent re-mounts this component (keyed on track.id)
  // so we don't need a reset path here — every fresh mount starts
  // with `analysis = null` and `analyzing = false`.
  useEffect(() => {
    if (!track) return;
    let cancelled = false;
    getTrackAnalysis(track.id)
      .then((row) => {
        if (!cancelled) setAnalysis(row);
      })
      .catch((err) =>
        console.error("[TrackProperties] get_track_analysis failed", err),
      );
    return () => {
      cancelled = true;
    };
  }, [track]);

  // Re-read with every refresh of the track, which is what the form is
  // hydrated from: a save of our own, a rating or a new cover all
  // rewrite the file and emit `track:updated`, and the stamp has to move
  // with them or the next save would be refused by our own change.
  useEffect(() => {
    if (!track) return;
    const reloaded = reloadedStampRef.current;
    if (reloaded != null) {
      reloadedStampRef.current = null;
      setFileStamp(reloaded);
      setStampUnavailable(false);
      return;
    }
    let cancelled = false;
    getTrackFileStamp(track.id)
      .then((stamp) => {
        if (cancelled) return;
        setStampUnavailable(stamp == null);
        setFileStamp(staleRef.current ? null : stamp);
      })
      .catch((err) => {
        console.error("[TrackProperties] get_track_file_stamp failed", err);
        if (!cancelled) {
          setFileStamp(null);
          setStampUnavailable(true);
        }
      });
    return () => {
      cancelled = true;
    };
  }, [track]);

  // What the library already holds, offered while editing so a value is
  // picked rather than retyped — a typo in an artist name makes a second
  // artist. A failed lookup only means fewer suggestions.
  //
  // Genres are few, so the whole list is loaded the first time the form
  // opens (not with the dialog: most openings only look). Artists and
  // albums can run to thousands, so they are searched on the backend as
  // the user types — the same bounded, prefix-first search the top bar
  // uses — rather than all loaded to be filtered here.
  const [knownGenres, setKnownGenres] = useState<string[] | null>(null);
  const wantsGenres = editing && knownGenres == null;
  useEffect(() => {
    if (!wantsGenres) return;
    let cancelled = false;
    listGenres(null)
      .then((rows) => {
        if (cancelled) return;
        const names = new Set(
          rows.map((g) => g.name).filter((n) => n.trim() !== ""),
        );
        setKnownGenres([...names].sort((a, b) => a.localeCompare(b)));
      })
      .catch((err) => {
        console.error("[TrackProperties] list_genres failed", err);
        if (!cancelled) setKnownGenres([]);
      });
    return () => {
      cancelled = true;
    };
  }, [wantsGenres]);

  const artistHits = useSearchHits(
    editing ? form.artist : "",
    (q) => searchArtists(q, null, SUGGESTION_LIMIT),
    (a) => a.name,
  );
  const albumHits = useSearchHits(
    editing ? form.album : "",
    (q) => searchAlbums(q, null, SUGGESTION_LIMIT),
    (a) => a.title,
  );
  const albumArtistHits = useSearchHits(
    editing ? form.album_artist : "",
    (q) => searchArtists(q, null, SUGGESTION_LIMIT),
    (a) => a.name,
  );

  const inLibrary = t("trackProperties.suggestions.library");
  const genreGroups: SuggestionGroup[] = [
    { label: inLibrary, values: knownGenres ?? [] },
    { label: t("trackProperties.suggestions.presets"), values: GENRE_PRESETS },
  ];
  const artistGroups: SuggestionGroup[] = [
    { label: inLibrary, values: artistHits, matched: true },
  ];
  const albumGroups: SuggestionGroup[] = [
    { label: inLibrary, values: albumHits, matched: true },
  ];
  const albumArtistGroups: SuggestionGroup[] = [
    { label: inLibrary, values: albumArtistHits, matched: true },
  ];

  // The genre isn't on the `Track` row (it lives in `track_genre`), so
  // it takes its own fetch. A failure leaves `genres` null, which keeps
  // the genre out of the payload entirely rather than sending an empty
  // string the backend would read as "erase it".
  const trackId = track?.id;
  useEffect(() => {
    if (trackId == null) return;
    let cancelled = false;
    getTrackGenres(trackId)
      .then((rows) => {
        if (cancelled) return;
        setGenres(rows);
        // Don't stomp on the user: the fetch is a millisecond-scale IPC
        // round trip, but a value already in the box is theirs.
        setForm((prev) =>
          prev.genre === "" ? { ...prev, genre: rows.join("; ") } : prev,
        );
      })
      .catch((err) =>
        console.error("[TrackProperties] get_track_genres failed", err),
      );
    getTrackArtists(trackId)
      .then((rows) => {
        // No credit rows: keep the display form, which then stays the
        // baseline for the save's comparison too.
        if (cancelled || rows.length === 0) return;
        setArtists(rows);
        const joined = rows.join("; ");
        // Replace the display form the hydration put there, never what
        // the user typed.
        setForm((prev) =>
          prev.artist === "" ||
          prev.artist === (trackRef.current?.artist_name ?? "")
            ? { ...prev, artist: joined }
            : prev,
        );
      })
      .catch((err) =>
        console.error("[TrackProperties] get_track_artists failed", err),
      );
    getTrackCredits(trackId)
      .then((row) => {
        if (cancelled) return;
        setCredits(row);
        // Same rule as the genre: a value already typed is the user's.
        setForm((prev) => ({
          ...prev,
          album_artist:
            prev.album_artist === ""
              ? (row.album_artist ?? "")
              : prev.album_artist,
          composer: prev.composer === "" ? (row.composer ?? "") : prev.composer,
        }));
      })
      .catch((err) =>
        console.error("[TrackProperties] get_track_credits failed", err),
      );
    return () => {
      cancelled = true;
    };
  }, [trackId]);

  // Hydrate the edit form whenever the track changes. Wrapped in a
  // microtask via setTimeout(0) so the state writes happen outside
  // the effect body — keeps the cascading-render lint happy without
  // changing observable behaviour (the form has no need to be ready
  // on the very first paint, only on user interaction).
  useEffect(() => {
    if (!track) return;
    const handle = window.setTimeout(() => {
      setForm((prev) => ({
        title: track.title ?? "",
        // The credits joined with "; " once they land; the display form
        // until then (it is what the comparison on save falls back to).
        artist:
          artistsRef.current != null
            ? artistsRef.current.join("; ")
            : (track.artist_name ?? ""),
        album: track.album_title ?? "",
        year: track.year != null ? String(track.year) : "",
        track_number:
          track.track_number != null ? String(track.track_number) : "",
        disc_number: track.disc_number != null ? String(track.disc_number) : "",
        // Carried over rather than reset: the genre comes from its own
        // fetch (it isn't on the `Track` row), and the two resolve in
        // no particular order. Until that fetch lands the value stays
        // empty and the save omits the field entirely, rather than
        // sending an empty string the backend reads as "clear it".
        genre: prev.genre,
        // Likewise from their own fetch.
        album_artist: prev.album_artist,
        composer: prev.composer,
      }));
      setEditing(false);
    }, 0);
    return () => window.clearTimeout(handle);
  }, [track]);

  if (!track) return null;

  const handleAnalyze = async () => {
    if (analyzing) return;
    setAnalyzing(true);
    try {
      const row = await analyzeTrack(track.id);
      setAnalysis(row);
    } catch (err) {
      console.error("[TrackProperties] analyze_track failed", err);
    } finally {
      setAnalyzing(false);
    }
  };

  const handleSave = async () => {
    if (!track || saving || fileStamp == null) return;
    setSaving(true);
    setSaveError(null);
    setFileChanged(false);
    try {
      // Empty string in a number field clears the value (sent as 0
      // → backend treats as "remove this tag"). Non-numeric input
      // is rejected silently — the input is `type="number"` so the
      // browser typically guards against it anyway.
      const year = form.year.trim() === "" ? 0 : Number(form.year) || 0;
      const edit: TrackEdit = {
        title: form.title,
        track_number:
          form.track_number.trim() === "" ? 0 : Number(form.track_number) || 0,
        disc_number:
          form.disc_number.trim() === "" ? 0 : Number(form.disc_number) || 0,
      };
      // The genres only ride along when the user actually changed them:
      // edited the field, and to a different list. The backend reads a
      // present-but-empty genre as "clear it", so a fetch that hasn't
      // landed must not be sent as one; and the list is compared as the
      // backend will store it (#729), so "Rock; " against "Rock" is not
      // a change and doesn't cost a file rewrite.
      const genreList = splitGenres(form.genre);
      const sendingGenre =
        genreTouched &&
        genres != null &&
        genreList.join("; ") !== genres.join("; ");
      if (sendingGenre) edit.genre = genreList.join("; ");
      // The year too, only when changed. The enrichment engine can fill
      // it in the database alone; sent on every save, a save for the
      // title would write that value into the file, which the engine
      // itself never does.
      if (year !== (track.year ?? 0)) edit.year = year;
      // Artist and album likewise ride along only when changed. Sent on
      // every save, a multi-artist track saved for its title alone had
      // its credits rewritten — and with the display form "A, B", merged
      // into one artist, in the database and in the file. The baseline
      // is the credits joined with "; " when they loaded, the display
      // form otherwise, so a real edit is never dropped.
      const artist = form.artist.trim();
      const artistBaseline =
        artists != null ? artists.join("; ") : (track.artist_name ?? "");
      const sendingArtist = artist !== artistBaseline.trim();
      if (sendingArtist) edit.artist = artist;
      // The album also goes when the artist changes: without an album
      // artist an album is grouped by its artist, so the track belongs
      // in the new artist's album — where a rescan of the file it now
      // tags would put it anyway.
      const album = form.album.trim();
      if (sendingArtist || album !== (track.album_title ?? "").trim()) {
        edit.album = album;
      }
      // Album Artist and composer, only once their fetch landed and only
      // when changed. The Album Artist moves the track into another
      // album, so a save for the title alone must never send it.
      const albumArtist = form.album_artist.trim();
      const composer = form.composer.trim();
      const sendingAlbumArtist =
        credits != null && albumArtist !== (credits.album_artist ?? "").trim();
      const sendingComposer =
        credits != null && composer !== (credits.composer ?? "").trim();
      if (sendingAlbumArtist) edit.album_artist = albumArtist;
      if (sendingComposer) edit.composer = composer;
      // A new artist or album moves the track too, into an album that
      // may have an Album Artist of its own: re-read after those as well.
      const sendingCredits =
        sendingAlbumArtist || sendingComposer || edit.album !== undefined;
      const stamp = await updateTrackTags(track.id, edit, fileStamp);
      // Straight away rather than through the refresh `track:updated`
      // triggers: a second save made before that lands must match the
      // file this one left.
      setFileStamp(stamp);
      // Only when we sent one — otherwise this would record a genre we
      // never wrote, and the *next* save would act on it.
      setGenreTouched(false);
      if (sendingGenre) {
        // Re-read, like the credits below: the database lists them in its
        // own order, and the next comparison must start from it.
        try {
          const rows = await getTrackGenres(track.id);
          setGenres(rows);
          setForm((prev) => ({ ...prev, genre: rows.join("; ") }));
        } catch (err) {
          console.error("[TrackProperties] get_track_genres failed", err);
          setGenres(null);
        }
      }
      if (sendingCredits) {
        // Re-read: the album the track landed in may already have had an
        // Album Artist, which is the one it now shows.
        try {
          const row = await getTrackCredits(track.id);
          setCredits(row);
          setForm((prev) => ({
            ...prev,
            album_artist: row.album_artist ?? "",
            composer: row.composer ?? "",
          }));
        } catch (err) {
          console.error("[TrackProperties] get_track_credits failed", err);
          setCredits(null);
        }
      }
      if (sendingArtist) {
        // Re-read rather than rebuilt from the input: the save respelled
        // and deduplicated the names, and the next comparison must start
        // from what the database now holds.
        try {
          const rows = await getTrackArtists(track.id);
          setArtists(rows.length > 0 ? rows : null);
          setForm((prev) => ({
            ...prev,
            artist: rows.length > 0 ? rows.join("; ") : prev.artist,
          }));
        } catch (err) {
          console.error("[TrackProperties] get_track_artists failed", err);
          setArtists(null);
        }
      }
      setEditing(false);
      // The backend emits `track:updated` after the save, which the
      // surrounding views listen to and react to (re-fetch the row).
    } catch (err) {
      console.error("[TrackProperties] update_track_tags failed", err);
      const changed = isFileChangedOnDisk(err);
      setFileChanged(changed);
      if (changed) {
        staleRef.current = true;
        setFileStamp(null);
      }
      setSaveError(backendErrorText(err, t));
    } finally {
      setSaving(false);
    }
  };

  // After a save refused because the file changed: rescan its folder so
  // the library holds what the other program wrote, then refill the
  // dialog from it. Reloading from the database alone would show the
  // same stale values with a fresh stamp, and the next save would
  // overwrite the change after all. The user's unsaved input is dropped,
  // which is the point: it was typed over values that no longer exist.
  const handleReload = async () => {
    if (!track || saving) return;
    setSaving(true);
    try {
      // Stamped on both sides of the reread, and the second time before
      // anything is applied: a write landing while it runs would leave the
      // form with values older than the file, and once `track` changes,
      // its effect fetches a fresh stamp that would let Save overwrite
      // that write. When the two differ, nothing of this reload is kept.
      const before = await getTrackFileStamp(track.id).catch(() => null);
      await rereadTrackFolder(track.id);
      const [fresh, genreRows, artistRows, creditRow] = await Promise.all([
        getTrack(track.id),
        getTrackGenres(track.id),
        getTrackArtists(track.id),
        getTrackCredits(track.id),
      ]);
      const after = await getTrackFileStamp(track.id).catch(() => null);
      setStampUnavailable(after == null);
      if (before == null || after == null || before !== after) {
        // Moved during the reload, or unreadable: no stamp, so no save,
        // until a reload that finds the file still.
        staleRef.current = true;
        setFileStamp(null);
        if (after != null) {
          setFileChanged(true);
          setSaveError(t("trackProperties.fileChanged"));
        }
        return;
      }
      staleRef.current = false;
      setGenres(genreRows);
      setGenreTouched(false);
      setArtists(artistRows.length > 0 ? artistRows : null);
      setCredits(creditRow);
      // The hydration below carries the genre, the Album Artist and the
      // composer over and reads the credits from their ref, so all of
      // them are put in place here.
      setForm((prev) => ({
        ...prev,
        genre: genreRows.join("; "),
        album_artist: creditRow.album_artist ?? "",
        composer: creditRow.composer ?? "",
        artist:
          artistRows.length > 0
            ? artistRows.join("; ")
            : (fresh?.artist_name ?? ""),
      }));
      // A new `track` re-runs the hydration (which also leaves edit
      // mode) and the stamp fetch; the stamp is set here as well, for a
      // row that comes back unchanged and so does not move `track`.
      if (fresh) {
        reloadedStampRef.current = after;
        setTrack(fresh);
      }
      setFileStamp(after);
      setSaveError(null);
      setFileChanged(false);
    } catch (err) {
      console.error("[TrackProperties] reread_track_folder failed", err);
      // `fileChanged` stays set: the file is still the changed one, and
      // the reload button has to stay there to be tried again.
      setSaveError(backendErrorText(err, t));
    } finally {
      setSaving(false);
    }
  };

  const handlePickCover = async () => {
    if (!track || saving) return;
    try {
      const path = await pickFile(
        ["jpg", "jpeg", "png", "webp", "bmp", "gif"],
        t("trackProperties.changeCover"),
      );
      if (!path) return;
      setSaving(true);
      // While the form is known to be stale, its notice and Reload stay:
      // they are the only way back to a Save that works.
      if (!staleRef.current) {
        setSaveError(null);
        setFileChanged(false);
      }
      await updateTrackCover(track.id, path);
      // The backend's `track:updated` event triggers a refetch in the
      // surrounding views; the modal itself stays open on the same
      // row but its `track` prop will get a new `artwork_path` once
      // the parent passes it back down.
    } catch (err) {
      console.error("[TrackProperties] update_track_cover failed", err);
      setSaveError(backendErrorText(err, t));
    } finally {
      setSaving(false);
    }
  };

  const handleShowInExplorer = () => {
    revealItemInDir(track.file_path).catch((err) =>
      console.error("[TrackProperties] revealItemInDir failed", err),
    );
  };

  const sampleRateKHz = track.sample_rate
    ? `${(track.sample_rate / 1000).toFixed(1).replace(/\.0$/, "")} kHz`
    : "—";
  const bitDepth = track.bit_depth ? `${track.bit_depth}-bit` : "—";
  const bitrate = track.bitrate ? `${track.bitrate} kb/s` : "—";
  const channels = track.channels
    ? track.channels === 1
      ? t("trackProperties.mono")
      : track.channels === 2
        ? t("trackProperties.stereo")
        : `${track.channels} ch`
    : "—";
  const fileSizeMB =
    track.file_size > 0
      ? `${(track.file_size / (1024 * 1024)).toFixed(1)} Mo`
      : "—";
  const addedAt = track.added_at
    ? new Date(track.added_at).toLocaleString(i18n.language)
    : "—";
  // Two rows rather than one "disc / track": "1 / 37" read as track 1 of
  // 37 when it meant disc 1, track 37.
  const trackNumber =
    track.track_number != null && track.track_number > 0
      ? String(track.track_number)
      : "—";
  const discNumber =
    track.disc_number != null && track.disc_number > 0
      ? String(track.disc_number)
      : "—";

  // Portalled to <body>, not merely given z-100. `position: fixed` escapes
  // layout flow but not its containing block, and ANY ancestor carrying
  // `transform`, `filter` or `backdrop-filter` becomes that block — which
  // the Liquid skin hands to every rounded card inside `main`, and dnd-kit
  // to a dragged row. Rendered in place, the overlay then anchored to
  // whatever it happened to sit under instead of the viewport: the scrim
  // covered part of the page and the dialog sat off-centre. See
  // docs/architecture/invariants.md#overlays-must-be-portalled.
  return createPortal(
    <motion.div
      initial={{ opacity: 0 }}
      animate={{ opacity: 1 }}
      transition={{ duration: 0.18, ease: "easeOut" }}
      className="fixed inset-0 z-100 bg-black/80 backdrop-blur-md flex items-center justify-center p-4"
      onClick={onClose}
    >
      <motion.div
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-label={t("trackProperties.title")}
        initial={{ opacity: 0, scale: 0.95, y: 8 }}
        animate={{ opacity: 1, scale: 1, y: 0 }}
        transition={{ type: "spring", stiffness: 380, damping: 28, mass: 0.6 }}
        className="relative w-full max-w-2xl rounded-3xl border border-zinc-200 bg-white shadow-2xl dark:border-zinc-800 dark:bg-surface-dark-elevated max-h-[90vh] overflow-y-auto"
        onClick={(e) => e.stopPropagation()}
      >
        <button
          type="button"
          onClick={onClose}
          aria-label={t("common.close")}
          className="absolute top-4 end-4 p-2 rounded-full hover:bg-zinc-100 dark:hover:bg-zinc-800 text-zinc-400 hover:text-zinc-700 dark:hover:text-zinc-200 transition-colors"
        >
          <X size={18} />
        </button>
        {/* Up here rather than in the footer: the footer sits below every
            section, a scroll away, and editing is what the dialog is
            opened for as often as reading. */}
        {!editing && !isNetworkPath(track.file_path) && (
          <button
            type="button"
            onClick={() => setEditing(true)}
            aria-label={t("trackProperties.edit")}
            title={t("trackProperties.edit")}
            className="absolute top-4 end-14 p-2 rounded-full hover:bg-zinc-100 dark:hover:bg-zinc-800 text-zinc-400 hover:text-zinc-700 dark:hover:text-zinc-200 transition-colors"
          >
            <Pencil size={18} />
          </button>
        )}

        {/* Header — cover + title block */}
        <div className="flex items-start gap-4 p-6 border-b border-zinc-100 dark:border-zinc-800">
          <div className="relative shrink-0 group">
            <Artwork
              path={track.artwork_path}
              path1x={track.artwork_path_1x}
              path2x={track.artwork_path_2x}
              size="2x"
              alt={track.album_title ?? track.title}
              className="w-24 h-24 shadow-sm"
              iconSize={32}
              rounded="xl"
            />
            {editing && (
              <button
                type="button"
                onClick={handlePickCover}
                disabled={saving}
                aria-label={t("trackProperties.changeCover")}
                title={t("trackProperties.changeCover")}
                className="absolute inset-0 rounded-xl flex items-center justify-center bg-black/60 text-white opacity-0 hover:opacity-100 focus:opacity-100 transition-opacity disabled:cursor-not-allowed"
              >
                <ImageUp size={28} />
              </button>
            )}
          </div>
          <div className="flex-1 min-w-0 pe-20">
            <div className="text-[10px] font-bold tracking-widest text-zinc-400 uppercase mb-1">
              {t("trackProperties.title")}
            </div>
            {editing ? (
              <div className="space-y-2">
                <input
                  type="text"
                  value={form.title}
                  onChange={(e) =>
                    setForm((p) => ({ ...p, title: e.target.value }))
                  }
                  placeholder={t("trackProperties.fields.title")}
                  className="w-full text-lg font-semibold px-2 py-1 rounded-md border border-zinc-200 dark:border-zinc-700 bg-white dark:bg-zinc-800 text-zinc-900 dark:text-zinc-100"
                />
                <TagCombobox
                  value={form.artist}
                  onChange={(v) => setForm((p) => ({ ...p, artist: v }))}
                  groups={artistGroups}
                  placeholder={t("trackProperties.fields.artist")}
                  ariaLabel={t("trackProperties.fields.artist")}
                  inputClassName="w-full text-sm px-2 py-1 rounded-md border border-zinc-200 dark:border-zinc-700 bg-white dark:bg-zinc-800 text-zinc-700 dark:text-zinc-200"
                />
                <TagCombobox
                  value={form.album}
                  onChange={(v) => setForm((p) => ({ ...p, album: v }))}
                  groups={albumGroups}
                  placeholder={t("trackProperties.fields.album")}
                  ariaLabel={t("trackProperties.fields.album")}
                  inputClassName="w-full text-sm px-2 py-1 rounded-md border border-zinc-200 dark:border-zinc-700 bg-white dark:bg-zinc-800 text-zinc-700 dark:text-zinc-200"
                />
              </div>
            ) : (
              <>
                <h2 className="text-xl font-bold text-zinc-900 dark:text-white truncate">
                  {track.title}
                </h2>
                <div className="text-sm text-zinc-500 dark:text-zinc-400 truncate mt-0.5">
                  {track.artist_name ?? "—"}
                </div>
                {track.album_title && (
                  <div className="text-sm text-zinc-500 dark:text-zinc-400 truncate">
                    {track.album_title}
                  </div>
                )}
                <div className="mt-2">
                  <HiResBadge
                    bitDepth={track.bit_depth}
                    sampleRate={track.sample_rate}
                    codec={track.codec}
                    probableFakeLossless={analysis?.probable_fake_lossless}
                    variant="inline"
                  />
                </div>
              </>
            )}
          </div>
        </div>

        {/* Body — three sections, each rendered as label/value rows. */}
        <div className="p-6 space-y-6">
          <Section title={t("trackProperties.sections.metadata")}>
            {editing ? (
              <>
                <EditRow
                  label={t("trackProperties.year")}
                  type="number"
                  value={form.year}
                  onChange={(v) => setForm((p) => ({ ...p, year: v }))}
                  placeholder="2024"
                />
                <EditRow
                  label={t("trackProperties.fields.trackNumber")}
                  type="number"
                  value={form.track_number}
                  onChange={(v) => setForm((p) => ({ ...p, track_number: v }))}
                  placeholder="1"
                />
                <EditRow
                  label={t("trackProperties.fields.discNumber")}
                  type="number"
                  value={form.disc_number}
                  onChange={(v) => setForm((p) => ({ ...p, disc_number: v }))}
                  placeholder="1"
                />
                <div className="flex items-center gap-4 px-3 py-2 text-sm">
                  <span className="w-32 shrink-0 text-zinc-500 dark:text-zinc-400">
                    {t("trackProperties.fields.genre")}
                  </span>
                  <TagCombobox
                    value={form.genre}
                    onChange={(v) => {
                      setGenreTouched(true);
                      setForm((p) => ({ ...p, genre: v }));
                    }}
                    // A list: each `;`-separated entry is its own genre
                    // (#729), completed on its own.
                    separator=";"
                    groups={genreGroups}
                    placeholder={t("trackProperties.fields.genrePlaceholder")}
                    ariaLabel={t("trackProperties.fields.genre")}
                    // Locked until we know what the track already carries.
                    // An editable-but-empty box would take a value the save
                    // then drops on the floor, since a genre we can't
                    // compare against is a genre we won't send.
                    // Locked while a save runs, too: the save resets the
                    // edited flag, and a keystroke in between would lose it.
                    disabled={genres == null || saving}
                    inputClassName="w-full px-2 py-1 rounded-md border border-zinc-200 dark:border-zinc-700 bg-white dark:bg-zinc-800 text-zinc-800 dark:text-zinc-200 disabled:cursor-not-allowed disabled:opacity-60"
                  />
                </div>
                <div className="flex items-center gap-4 px-3 py-2 text-sm">
                  <span className="w-32 shrink-0 text-zinc-500 dark:text-zinc-400">
                    {t("trackProperties.fields.albumArtist")}
                  </span>
                  <TagCombobox
                    value={form.album_artist}
                    onChange={(v) =>
                      setForm((p) => ({ ...p, album_artist: v }))
                    }
                    groups={albumArtistGroups}
                    placeholder={t("trackProperties.fields.albumArtist")}
                    ariaLabel={t("trackProperties.fields.albumArtist")}
                    // Locked until the stored value is known, like the genre.
                    disabled={credits == null || saving}
                    inputClassName="w-full px-2 py-1 rounded-md border border-zinc-200 dark:border-zinc-700 bg-white dark:bg-zinc-800 text-zinc-800 dark:text-zinc-200 disabled:cursor-not-allowed disabled:opacity-60"
                  />
                </div>
                <EditRow
                  label={t("trackProperties.fields.composer")}
                  value={form.composer}
                  onChange={(v) => setForm((p) => ({ ...p, composer: v }))}
                  placeholder={t("trackProperties.fields.composer")}
                  disabled={credits == null || saving}
                />
                <Row
                  label={t("trackProperties.duration")}
                  value={formatDuration(track.duration_ms)}
                />
              </>
            ) : (
              <>
                <Row
                  label={t("trackProperties.year")}
                  value={track.year ?? "—"}
                />
                <Row
                  label={t("trackProperties.fields.trackNumber")}
                  value={trackNumber}
                />
                <Row
                  label={t("trackProperties.fields.discNumber")}
                  value={discNumber}
                />
                <Row
                  label={t("trackProperties.fields.genre")}
                  value={
                    genres == null || genres.length === 0
                      ? "—"
                      : genres.join("; ")
                  }
                />
                <Row
                  label={t("trackProperties.fields.albumArtist")}
                  value={credits?.album_artist || "—"}
                />
                <Row
                  label={t("trackProperties.fields.composer")}
                  value={credits?.composer || "—"}
                />
                <Row
                  label={t("trackProperties.duration")}
                  value={formatDuration(track.duration_ms)}
                />
                <Row
                  label={t("library.rating")}
                  value={
                    <StarRating
                      value={
                        ratingOverride === "none"
                          ? track.rating
                          : ratingOverride
                      }
                      onChange={handleSetRating}
                      size="md"
                    />
                  }
                />
              </>
            )}
          </Section>

          <Section title={t("trackProperties.sections.audio")}>
            <Row
              label={t("trackProperties.codec")}
              value={track.codec ?? "—"}
            />
            <Row label={t("trackProperties.bitDepth")} value={bitDepth} />
            <Row
              label={t("trackProperties.sampleRate")}
              value={sampleRateKHz}
            />
            <Row label={t("trackProperties.channels")} value={channels} />
            <Row label={t("trackProperties.bitrate")} value={bitrate} />
            <Row
              label={t("trackProperties.key")}
              value={
                track.musical_key ? formatMusicalKey(track.musical_key, t) : "—"
              }
            />
          </Section>

          <Section
            title={t("trackProperties.sections.analysis")}
            action={
              <button
                type="button"
                onClick={handleAnalyze}
                disabled={analyzing}
                className="inline-flex items-center gap-1.5 text-[11px] font-medium px-2 py-1 rounded-md text-emerald-600 hover:bg-emerald-50 dark:text-emerald-400 dark:hover:bg-emerald-500/10 disabled:opacity-50 transition-colors"
              >
                <Sparkles size={12} />
                <span>
                  {analyzing
                    ? t("trackProperties.analyzing")
                    : analysis
                      ? t("trackProperties.reanalyze")
                      : t("trackProperties.analyze")}
                </span>
              </button>
            }
          >
            <Row
              label={t("trackProperties.bpm")}
              value={
                analysis?.bpm == null
                  ? "—"
                  : // Below the threshold the radios no longer take the
                    // reading at face value (`TRUSTED_TEMPO` in mood.rs).
                    analysis.bpm_confidence != null &&
                      analysis.bpm_confidence < 0.4
                    ? t("trackProperties.bpmUncertain", {
                        bpm: Math.round(analysis.bpm),
                      })
                    : Math.round(analysis.bpm)
              }
            />
            <Row
              label={t("trackProperties.analysedKey")}
              value={
                analysis?.musical_key == null
                  ? "—"
                  : // Under 0.1 the reading is right about a third of
                    // the time (measured; see `analysis/key.rs`).
                    analysis.key_confidence != null &&
                      analysis.key_confidence < 0.1
                    ? t("trackProperties.keyUncertain", {
                        key: formatMusicalKey(analysis.musical_key, t),
                      })
                    : formatMusicalKey(analysis.musical_key, t)
              }
            />
            <Row
              label={t("trackProperties.energy")}
              value={
                analysis?.energy != null
                  ? `${Math.round(analysis.energy * 100)} / 100`
                  : "—"
              }
            />
            <Row
              label={t("trackProperties.bandwidth")}
              value={
                !analysis?.bandwidth_measured
                  ? "—"
                  : analysis.cutoff_hz == null
                    ? t("trackProperties.bandwidthFull")
                    : t(
                        analysis.probable_fake_lossless
                          ? "trackProperties.bandwidthFake"
                          : "trackProperties.bandwidthCutoff",
                        {
                          khz: new Intl.NumberFormat(i18n.resolvedLanguage, {
                            minimumFractionDigits: 1,
                            maximumFractionDigits: 1,
                          }).format(analysis.cutoff_hz / 1000),
                        },
                      )
              }
            />
            <Row
              label={t("trackProperties.loudness")}
              value={
                analysis?.loudness_lufs != null
                  ? `${analysis.loudness_lufs.toFixed(1)} LUFS`
                  : "—"
              }
            />
            <Row
              label={t("trackProperties.replayGain")}
              value={
                analysis?.replay_gain_db != null
                  ? `${analysis.replay_gain_db >= 0 ? "+" : ""}${analysis.replay_gain_db.toFixed(1)} dB`
                  : "—"
              }
            />
            <Row
              label={t("trackProperties.peak")}
              value={analysis?.peak != null ? analysis.peak.toFixed(3) : "—"}
            />
          </Section>

          {/* Only a file on this machine can be decoded for it. */}
          {track.id > 0 && track.file_path && (
            <Section title={t("trackProperties.sections.spectrum")}>
              <TrackSpectrogramPanel trackId={track.id} />
            </Section>
          )}

          {track.id > 0 && <MusicBrainzCredits trackId={track.id} />}

          <Section title={t("trackProperties.sections.file")}>
            <Row label={t("trackProperties.fileSize")} value={fileSizeMB} />
            <Row label={t("trackProperties.addedAt")} value={addedAt} />
            <Row
              label={t("trackProperties.filePath")}
              value={
                <span className="font-mono text-xs break-all">
                  {displayTrackPath(track.file_path, networkSources)}
                </span>
              }
            />
          </Section>
        </div>

        {editing && stampUnavailable && (
          <div
            role="status"
            className="mx-6 mb-4 flex items-start gap-2 rounded-xl border border-amber-200 bg-amber-50 px-3 py-2 text-sm text-amber-800 dark:border-amber-900/60 dark:bg-amber-950/40 dark:text-amber-200"
          >
            <TriangleAlert size={16} className="mt-0.5 shrink-0" />
            <div className="min-w-0 flex-1">
              <span className="break-words">
                {t("trackProperties.stampUnavailable")}
              </span>
              <button
                type="button"
                onClick={handleReload}
                disabled={saving}
                className="mt-2 inline-flex items-center gap-1.5 rounded-lg border border-amber-300 bg-white px-2.5 py-1 text-xs font-medium text-amber-800 hover:bg-amber-100 disabled:opacity-50 dark:border-amber-800 dark:bg-amber-950/60 dark:text-amber-200 dark:hover:bg-amber-900/50 transition-colors"
              >
                <RotateCcw size={12} />
                <span>{t("trackProperties.reloadFromFile")}</span>
              </button>
            </div>
          </div>
        )}

        {saveError && (
          <div
            role="alert"
            className="mx-6 mb-4 flex items-start gap-2 rounded-xl border border-red-200 bg-red-50 px-3 py-2 text-sm text-red-700 dark:border-red-900/60 dark:bg-red-950/40 dark:text-red-300"
          >
            <TriangleAlert size={16} className="mt-0.5 shrink-0" />
            <div className="min-w-0 flex-1">
              <span className="break-words">
                {fileChanged
                  ? t("trackProperties.fileChanged")
                  : t("trackProperties.saveFailed", { reason: saveError })}
              </span>
              {fileChanged && (
                <button
                  type="button"
                  onClick={handleReload}
                  disabled={saving}
                  className="mt-2 inline-flex items-center gap-1.5 rounded-lg border border-red-300 bg-white px-2.5 py-1 text-xs font-medium text-red-700 hover:bg-red-100 disabled:opacity-50 dark:border-red-800 dark:bg-red-950/60 dark:text-red-200 dark:hover:bg-red-900/50 transition-colors"
                >
                  <RotateCcw size={12} />
                  <span>{t("trackProperties.reloadFromFile")}</span>
                </button>
              )}
            </div>
          </div>
        )}

        <div className="px-6 py-4 border-t border-zinc-100 dark:border-zinc-800 flex justify-end gap-2">
          {editing ? (
            <>
              <button
                type="button"
                onClick={() => setEditing(false)}
                disabled={saving}
                className="px-4 py-2 rounded-xl text-sm font-medium border border-zinc-200 bg-white text-zinc-700 hover:bg-zinc-50 dark:border-zinc-700 dark:bg-zinc-800 dark:text-zinc-300 dark:hover:bg-zinc-700 transition-colors disabled:opacity-50"
              >
                {t("common.cancel")}
              </button>
              <button
                type="button"
                onClick={handleSave}
                disabled={saving || fileStamp == null}
                className="inline-flex items-center gap-2 px-4 py-2 rounded-xl text-sm font-medium bg-emerald-500 text-white hover:bg-emerald-600 transition-colors disabled:opacity-50"
              >
                <Save size={14} />
                <span>
                  {saving
                    ? t("trackProperties.saving")
                    : t("trackProperties.save")}
                </span>
              </button>
            </>
          ) : (
            <>
              {!isNetworkPath(track.file_path) && (
                <button
                  type="button"
                  onClick={handleShowInExplorer}
                  className="inline-flex items-center gap-2 px-4 py-2 rounded-xl text-sm font-medium border border-zinc-200 bg-white text-zinc-700 hover:bg-zinc-50 dark:border-zinc-700 dark:bg-zinc-800 dark:text-zinc-300 dark:hover:bg-zinc-700 transition-colors"
                >
                  <ExternalLink size={14} />
                  <span>{t("trackProperties.showInExplorer")}</span>
                </button>
              )}
              <button
                type="button"
                onClick={onClose}
                className="px-4 py-2 rounded-xl text-sm font-medium bg-emerald-500 text-white hover:bg-emerald-600 transition-colors"
              >
                {t("common.close")}
              </button>
            </>
          )}
        </div>
      </motion.div>
    </motion.div>,
    document.body,
  );
}

/** Suggestions asked of a backend search: its own cap is 50. */
const SUGGESTION_LIMIT = 50;
/** Wait for a pause in the typing before searching. */
const SEARCH_DEBOUNCE_MS = 150;

/**
 * Names matching `query`, searched on the backend after a pause in the
 * typing. Answers are cached per query for the life of the dialog, so
 * typing back over a prefix does not ask again; an empty query asks
 * nothing. A reply that arrives after the query moved on is dropped.
 *
 * Until the answer for the new query lands, the previous names stay up —
 * but only those that still contain what is typed, so the list narrows
 * instead of blinking empty on every keystroke, and never offers a name
 * the input no longer matches (Enter would take it).
 */
function useSearchHits<T>(
  query: string,
  search: (q: string) => Promise<T[]>,
  name: (row: T) => string,
): string[] {
  const [hits, setHits] = useState<{ query: string; names: string[] }>({
    query: "",
    names: [],
  });
  const cache = useRef(new Map<string, string[]>());
  // Latest callbacks, read by the effect without re-running it: callers
  // pass inline lambdas.
  const searchRef = useRef(search);
  const nameRef = useRef(name);
  useEffect(() => {
    searchRef.current = search;
    nameRef.current = name;
  });

  const q = query.trim();
  useEffect(() => {
    if (q === "") return;
    let cancelled = false;
    const cached = cache.current.get(q);
    const timer = window.setTimeout(
      () => {
        if (cached) {
          setHits({ query: q, names: cached });
          return;
        }
        searchRef
          .current(q)
          .then((rows) => {
            const names = [
              ...new Set(
                rows
                  .map((r) => nameRef.current(r))
                  .filter((n) => n.trim() !== ""),
              ),
            ];
            cache.current.set(q, names);
            if (!cancelled) setHits({ query: q, names });
          })
          .catch((err) => {
            console.error("[TrackProperties] suggestion search failed", err);
            // The names on screen answer an older query.
            if (!cancelled) setHits({ query: q, names: [] });
          });
      },
      cached ? 0 : SEARCH_DEBOUNCE_MS,
    );
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [q]);

  if (q === "") return [];
  if (hits.query === q) return hits.names;
  const typed = q.toLocaleLowerCase();
  return hits.names.filter((n) => n.toLocaleLowerCase().includes(typed));
}

/** The roles the credits section names in the reader's language; any
 *  other relationship type is shown as MusicBrainz spells it. */
const CREDIT_ROLES = new Set([
  "composer",
  "lyricist",
  "writer",
  "arranger",
  "orchestrator",
  "conductor",
  "producer",
  "mix",
  "engineer",
  "remixer",
  "vocal",
  "instrument",
  "performer",
]);

/**
 * The credits the enrichment engine stored for this track — who wrote
 * it, who played on it, who produced it — grouped by role. Nothing is
 * drawn when there are none: most tracks have no match, and an empty
 * section would only say so.
 */
function MusicBrainzCredits({ trackId }: { trackId: number }) {
  const { t } = useTranslation();
  const [credits, setCredits] = useState<TrackCredit[]>([]);
  useEffect(() => {
    let cancelled = false;
    getTrackMusicBrainzCredits(trackId)
      .then((rows) => {
        if (!cancelled) setCredits(rows);
      })
      .catch((err) =>
        console.error("[TrackProperties] get credits failed", err),
      );
    return () => {
      cancelled = true;
    };
  }, [trackId]);
  if (credits.length === 0) return null;
  const byRole = new Map<string, string[]>();
  for (const credit of credits) {
    const shown = credit.detail
      ? `${credit.name} (${credit.detail})`
      : credit.name;
    byRole.set(credit.role, [...(byRole.get(credit.role) ?? []), shown]);
  }
  return (
    <Section title={t("trackProperties.sections.credits")}>
      {[...byRole.entries()].map(([role, names]) => (
        <Row
          key={role}
          label={
            CREDIT_ROLES.has(role)
              ? t(`trackProperties.creditRoles.${role}`)
              : role
          }
          value={names.join(", ")}
        />
      ))}
    </Section>
  );
}

function Section({
  title,
  children,
  action,
}: {
  title: string;
  children: React.ReactNode;
  action?: React.ReactNode;
}) {
  return (
    <section>
      <div className="flex items-center justify-between mb-2">
        <h3 className="text-[10px] font-bold tracking-widest text-zinc-400 uppercase">
          {title}
        </h3>
        {action}
      </div>
      <div className="divide-y divide-zinc-100 dark:divide-zinc-800/60 rounded-xl border border-zinc-100 dark:border-zinc-800/60 overflow-hidden">
        {children}
      </div>
    </section>
  );
}

function Row({ label, value }: { label: string; value: React.ReactNode }) {
  return (
    <div className="flex items-start gap-4 px-3 py-2 text-sm">
      <span className="w-32 shrink-0 text-zinc-500 dark:text-zinc-400">
        {label}
      </span>
      <span className="flex-1 min-w-0 text-zinc-800 dark:text-zinc-200 tabular-nums">
        {value}
      </span>
    </div>
  );
}

function EditRow({
  label,
  value,
  onChange,
  type = "text",
  placeholder,
  disabled = false,
}: {
  label: string;
  value: string;
  onChange: (v: string) => void;
  type?: "text" | "number";
  placeholder?: string;
  disabled?: boolean;
}) {
  return (
    <div className="flex items-center gap-4 px-3 py-2 text-sm">
      <span className="w-32 shrink-0 text-zinc-500 dark:text-zinc-400">
        {label}
      </span>
      <input
        type={type}
        value={value}
        onChange={(e) => onChange(e.target.value)}
        placeholder={placeholder}
        disabled={disabled}
        className="flex-1 min-w-0 px-2 py-1 rounded-md border border-zinc-200 dark:border-zinc-700 bg-white dark:bg-zinc-800 text-zinc-800 dark:text-zinc-200 disabled:cursor-not-allowed disabled:opacity-60"
      />
    </div>
  );
}
