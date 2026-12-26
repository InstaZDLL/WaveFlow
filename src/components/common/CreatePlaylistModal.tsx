import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  Plus,
  Check,
  MoreHorizontal,
  Pencil,
  Image as ImageIcon,
  Trash2,
  Loader2,
} from "lucide-react";
import { PLAYLIST_COLORS, PLAYLIST_ICONS } from "../../lib/playlistVisuals";
import {
  clearPlaylistCover,
  previewPlaylistCoverFromFile,
  setPlaylistCoverFromFile,
  smartPlaylistKind,
  type Playlist,
} from "../../lib/tauri/playlist";
import { pickFile } from "../../lib/tauri/dialog";
import { resolveRemoteImage } from "../../lib/tauri/artwork";
import { PlaylistIcon } from "../../lib/PlaylistIcon";
import { useModalA11y } from "../../hooks/useModalA11y";
import { useRemoteSource } from "../../hooks/useRemoteSource";
import { AnimatedModalContent, AnimatedModalShell } from "./AnimatedModalShell";
import {
  playlistPreviewGradient,
  usePlaylistAccent,
  type HeaderScheme,
} from "../../hooks/usePlaylistAccent";
import { usePlaylist } from "../../hooks/usePlaylist";
import { useProfile } from "../../hooks/useProfile";
import { useTheme } from "../../hooks/useTheme";
import { backendErrorText } from "../../lib/backendError";

interface CreatePlaylistModalProps {
  isOpen: boolean;
  onClose: () => void;
  /**
   * Submit handler. Called with the form data when the user clicks the
   * primary button. Edit mode is triggered by passing `existing` — the
   * handler then receives the original playlist's id via `existing.id`
   * and should invoke `updatePlaylist` instead of `createPlaylist`.
   */
  onCreate?: (data: {
    name: string;
    description: string;
    colorId: string;
    colorMode: "auto" | "manual";
    iconId: string;
    /** Also create a matching playlist on the bound remote server. Only
     *  ever true in a `sync_v2` build with a server connected. */
    alsoOnServer: boolean;
  }) => Promise<Playlist | void> | void;
  /**
   * When provided, the modal switches to edit mode: title + button label
   * change, fields pre-fill from this playlist, and the submit action is
   * interpreted by the parent as an update.
   */
  existing?: Playlist | null;
  /**
   * The name a new playlist starts with — a mix's own name when it is
   * kept, a dated one for a saved queue. Ignored in edit mode.
   */
  initialName?: string;
  /**
   * How many tracks the parent adds to the new playlist once it exists —
   * a folder's, an album's, a saved queue's — so the preview counts what
   * the playlist will hold rather than the empty row the create makes.
   * Omitted or `0`: the playlist stays empty and the preview says so.
   * `null`: tracks are added but the parent cannot count them without
   * asking the backend, and the preview names no number rather than a
   * wrong one. Ignored in edit mode.
   */
  incomingTrackCount?: number | null;
  /**
   * Called whenever the cover changes from inside the modal (upload or
   * remove). The parent should refresh its playlist state so the new
   * `cover_path` flows down on the next render. Only meaningful in edit
   * mode — create mode has no cover yet.
   */
  onCoverChanged?: () => void;
}

export function CreatePlaylistModal({
  isOpen,
  onClose,
  onCreate,
  existing,
  initialName,
  incomingTrackCount,
  onCoverChanged,
}: CreatePlaylistModalProps) {
  const { t } = useTranslation();
  const isEdit = existing != null;
  // A generated smart playlist (Daily Mix, On Repeat, Release Radar, a
  // themed mix) keeps the cover its generator writes, and the backend
  // refuses to change it; a smart playlist of the user's own rules takes
  // one like any playlist (#1173).
  const coverEditable =
    existing == null ||
    existing.is_smart !== 1 ||
    smartPlaylistKind(existing)?.kind === "custom";
  const [name, setName] = useState(existing?.name ?? initialName ?? "");
  const [description, setDescription] = useState(existing?.description ?? "");
  const [selectedColorId, setSelectedColorId] = useState(
    existing?.color_id ?? PLAYLIST_COLORS[0].id,
  );
  const [colorMode, setColorMode] = useState<"auto" | "manual">(
    existing?.color_mode === "manual" ? "manual" : "auto",
  );
  const [pendingCoverPath, setPendingCoverPath] = useState<string | null>(null);
  const [pendingCoverPreviewUrl, setPendingCoverPreviewUrl] = useState<
    string | null
  >(null);
  const profileId = useProfile().activeProfile?.id ?? null;
  /** The playlist made here whose cover is still to be saved, and the
   *  profile it was made in: its number is another one's in the next. */
  const [created, setCreated] = useState<{
    id: number;
    profileId: number | null;
  } | null>(null);
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [isSubmitting, setIsSubmitting] = useState(false);
  const { refresh: refreshPlaylists } = usePlaylist();
  const [selectedIconId, setSelectedIconId] = useState(
    existing?.icon_id ?? PLAYLIST_ICONS[0].id,
  );
  // Cover-section local state. `coverMenuOpen` toggles the "..." menu
  // (Change photo / Remove photo). `coverBusy` blocks repeat clicks
  // while the upload / clear request is in flight.
  const [coverMenuOpen, setCoverMenuOpen] = useState(false);
  const [coverBusy, setCoverBusy] = useState(false);
  const coverMenuRef = useRef<HTMLDivElement>(null);
  // Remote source (RFC-005). When signed in to a native server, offer to
  // mirror the new playlist there. Self-hides otherwise, so stock builds
  // never render the (unlocalized) option.
  const remote = useRemoteSource();
  const [alsoOnServer, setAlsoOnServer] = useState(false);
  // `incomingTrackCount` as it stood when "Create" was pressed, which is
  // what the parent's add after the create inserts. The preview shows it
  // from then on: a queue that moves while a cover uploads must not
  // make the preview count tracks the playlist did not receive. `null`
  // until a submit, and again after one that failed.
  const [submittedCount, setSubmittedCount] = useState<{
    value: number | null | undefined;
  } | null>(null);
  const previewTrackCount = submittedCount
    ? submittedCount.value
    : incomingTrackCount;

  // Reset on close OR re-sync when `existing` changes (reopening the modal
  // on a different playlist). See CreateLibraryModal for why the new
  // react-hooks/set-state-in-effect rule is suppressed here.
  useEffect(() => {
    if (!isOpen) {
      // eslint-disable-next-line react-hooks/set-state-in-effect
      setName(existing?.name ?? initialName ?? "");
      setDescription(existing?.description ?? "");
      setSelectedColorId(existing?.color_id ?? PLAYLIST_COLORS[0].id);
      setColorMode(existing?.color_mode === "manual" ? "manual" : "auto");
      setSelectedIconId(existing?.icon_id ?? PLAYLIST_ICONS[0].id);
      setPendingCoverPath(null);
      setPendingCoverPreviewUrl(null);
      setCreated(null);
      setSubmittedCount(null);
      setSubmitError(null);
      setAlsoOnServer(false);
      // Also collapse the cover "..." menu — call sites mount this
      // component unconditionally (parent owns the `isOpen` prop, not
      // a mount/unmount), so without this reset the menu would still
      // be open on the next launch. The dedicated `coverMenuOpen`
      // listener at line 101 detaches itself when the value flips to
      // false, so no extra cleanup is needed here.
      setCoverMenuOpen(false);
    }
  }, [isOpen, existing, initialName]);

  // Modal a11y: Escape close, focus trap, focus restore on close.
  // Replaces the previous bespoke Escape listener.
  const dialogRef = useModalA11y<HTMLDivElement>(isOpen, onClose);

  // Click-outside for the cover "..." menu. Listening on `mousedown` so
  // the menu closes before the click on the trigger button can re-toggle
  // it via the bubble.
  useEffect(() => {
    if (!coverMenuOpen) return;
    const handler = (e: MouseEvent) => {
      if (
        coverMenuRef.current &&
        !coverMenuRef.current.contains(e.target as Node)
      ) {
        setCoverMenuOpen(false);
      }
    };
    document.addEventListener("mousedown", handler);
    return () => document.removeEventListener("mousedown", handler);
  }, [coverMenuOpen]);

  const handlePickCover = useCallback(async () => {
    if (coverBusy) return;
    setCoverMenuOpen(false);
    const path = await pickFile(["jpg", "jpeg", "png", "webp"]);
    if (!path) return;
    if (!existing) {
      setCoverBusy(true);
      try {
        const previewUrl = await previewPlaylistCoverFromFile(path);
        setPendingCoverPath(path);
        setPendingCoverPreviewUrl(previewUrl);
        setSubmitError(null);
      } catch (err) {
        console.error("[CreatePlaylistModal] preview cover failed", err);
        setPendingCoverPath(null);
        setPendingCoverPreviewUrl(null);
        setSubmitError(
          backendErrorText(err, t, t("playlistModal.coverSaveError")),
        );
      } finally {
        setCoverBusy(false);
      }
      return;
    }
    setCoverBusy(true);
    try {
      await setPlaylistCoverFromFile(existing.id, path, profileId);
      setSubmitError(null);
      onCoverChanged?.();
    } catch (err) {
      console.error("[CreatePlaylistModal] set cover failed", err);
      setSubmitError(
        backendErrorText(err, t, t("playlistModal.coverSaveError")),
      );
    } finally {
      setCoverBusy(false);
    }
  }, [existing, coverBusy, onCoverChanged, profileId, t]);

  const handleRemoveCover = useCallback(async () => {
    if (!existing || coverBusy) return;
    setCoverMenuOpen(false);
    setCoverBusy(true);
    try {
      // Backend: clears `cover_hash` + flips `cover_is_auto` back to 1
      // + immediately re-runs the auto-cover so the user gets instant
      // visual feedback instead of an empty tile.
      await clearPlaylistCover(existing.id, profileId);
      setSubmitError(null);
      onCoverChanged?.();
    } catch (err) {
      console.error("[CreatePlaylistModal] clear cover failed", err);
      setSubmitError(
        backendErrorText(err, t, t("playlistModal.coverSaveError")),
      );
    } finally {
      setCoverBusy(false);
    }
  }, [existing, coverBusy, onCoverChanged, profileId, t]);

  const currentColor =
    PLAYLIST_COLORS.find((c) => c.id === selectedColorId) ?? PLAYLIST_COLORS[0];
  const currentIcon =
    PLAYLIST_ICONS.find((i) => i.id === selectedIconId) ?? PLAYLIST_ICONS[0];
  const CurrentIconComponent = currentIcon.Icon;

  const canSubmit = name.trim().length > 0;
  const displayName = name.trim() || t("playlistModal.previewDefault");
  const previewCoverUrl =
    pendingCoverPreviewUrl ?? resolveRemoteImage(existing?.cover_path, null);
  const previewAccent = usePlaylistAccent(
    previewCoverUrl,
    selectedColorId,
    colorMode,
  );
  // The preview paints its ground inline, so unlike the view it cannot
  // leave the choice of palette to a `dark:` class — it has to read the
  // active theme itself.
  const { isDark } = useTheme();
  const previewScheme: HeaderScheme = isDark ? "dark" : "light";
  const previewBackground = playlistPreviewGradient(
    previewAccent,
    previewScheme,
  );
  const previewInk = isDark ? "text-white" : "text-neutral-900";
  const previewInkSoft = isDark ? "text-white/85" : "text-neutral-900/85";

  const finishCover = async (made: NonNullable<typeof created>) => {
    if (!pendingCoverPath) {
      onClose();
      return;
    }
    setIsSubmitting(true);
    try {
      await setPlaylistCoverFromFile(made.id, pendingCoverPath, made.profileId);
      await refreshPlaylists();
      onClose();
    } catch (err) {
      console.error("[CreatePlaylistModal] initial cover failed", err);
      setSubmitError(t("playlistModal.coverUploadError"));
    } finally {
      setIsSubmitting(false);
    }
  };

  const handleCreate = async () => {
    // `created` set means the playlist exists and only its cover
    // failed. The button already says so; Enter in the name field reaches
    // here directly, and would create a second playlist.
    if (!canSubmit || isSubmitting || coverBusy || !onCreate || created != null)
      return;
    setIsSubmitting(true);
    setSubmitError(null);
    setSubmittedCount({ value: incomingTrackCount });
    try {
      const playlist = await onCreate({
        name: name.trim(),
        description: description.trim(),
        colorId: selectedColorId,
        colorMode,
        iconId: selectedIconId,
        alsoOnServer: !isEdit && remote.available && alsoOnServer,
      });
      if (isEdit || !pendingCoverPath) {
        onClose();
      } else if (playlist?.id != null) {
        const made = { id: playlist.id, profileId };
        setCreated(made);
        await finishCover(made);
      } else {
        setSubmittedCount(null);
        setSubmitError(t("playlistModal.createError"));
      }
    } catch (err) {
      console.error("[CreatePlaylistModal] submit failed", err);
      setSubmittedCount(null);
      setSubmitError(
        t(isEdit ? "playlistModal.editError" : "playlistModal.createError"),
      );
    } finally {
      setIsSubmitting(false);
    }
  };

  return (
    <AnimatedModalShell isOpen={isOpen} onBackdropClick={onClose}>
      <AnimatedModalContent
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby="playlist-modal-title"
        className="relative w-full max-w-xl rounded-3xl border border-zinc-200 bg-white p-6 shadow-2xl dark:border-zinc-800 dark:bg-surface-dark-elevated max-h-[90vh] overflow-y-auto"
      >
        <h2
          id="playlist-modal-title"
          className="text-lg font-bold text-zinc-900 dark:text-white mb-4"
        >
          {isEdit ? t("playlistModal.editTitle") : t("playlistModal.title")}
        </h2>

        {/* Cover editor — shown only in edit mode (a brand-new playlist
            has no id to attach an upload to). Spotify-style: large
            preview with a hover overlay (Pencil + "Choose photo") and a
            "..." menu in the top-right corner offering Change / Remove.
            The "Remove photo" path immediately re-runs the auto-cover
            backend-side so the tile stays populated rather than going
            blank between mutations. A generated smart playlist shows its
            cover with neither. */}
        {isEdit &&
          existing &&
          (() => {
            const coverUrl = resolveRemoteImage(existing.cover_path, null);
            return (
              <div
                className="flex items-stretch gap-4 p-3 rounded-xl mb-6 transition-colors duration-300"
                style={{ background: previewBackground }}
              >
                {/* Outer container is `group` (drives the hover state) but
                  has NO `overflow-hidden` so the dropdown menu can extend
                  past the tile's right edge without being clipped. The
                  rounded corners + image clip live one level deeper. */}
                <div className="relative group w-32 h-32 shrink-0">
                  <div className="absolute inset-0 rounded-xl overflow-hidden shadow-md">
                    {coverUrl ? (
                      <img
                        src={coverUrl}
                        alt=""
                        className="w-full h-full object-cover"
                      />
                    ) : (
                      <div
                        className={`w-full h-full flex items-center justify-center ${currentColor.tileBg} ${currentColor.tileText}`}
                      >
                        <PlaylistIcon iconId={selectedIconId} size={48} />
                      </div>
                    )}
                    {/* Hover overlay — clicking anywhere on the cover opens
                      the file picker, matching Spotify's UX. */}
                    {coverEditable && (
                      <button
                        type="button"
                        onClick={handlePickCover}
                        disabled={coverBusy}
                        aria-label={t(
                          "playlistModal.coverChoose",
                          "Choose photo",
                        )}
                        className="absolute inset-0 bg-black/60 text-white opacity-0 group-hover:opacity-100 focus:opacity-100 transition-opacity flex flex-col items-center justify-center gap-1 disabled:cursor-not-allowed"
                      >
                        {coverBusy ? (
                          <Loader2 size={28} className="animate-spin" />
                        ) : (
                          <>
                            <Pencil size={24} />
                            <span className="text-xs font-medium">
                              {t("playlistModal.coverChoose", "Choose photo")}
                            </span>
                          </>
                        )}
                      </button>
                    )}
                  </div>
                  {/* "..." menu sits at the OUTER level (sibling of the
                    clipping container) so its dropdown can spill out to
                    the right of the cover tile without being cropped.
                    Stops propagation so the click doesn't also fire the
                    cover-area picker underneath. */}
                  {coverEditable && (
                    <div
                      ref={coverMenuRef}
                      className="absolute top-1.5 end-1.5 z-30"
                    >
                      <button
                        type="button"
                        onClick={(e) => {
                          e.stopPropagation();
                          setCoverMenuOpen((v) => !v);
                        }}
                        aria-label={t(
                          "playlistModal.coverMenu",
                          "Cover options",
                        )}
                        className="w-7 h-7 rounded-full bg-black/60 text-white opacity-0 group-hover:opacity-100 focus:opacity-100 transition-opacity flex items-center justify-center hover:bg-black/80"
                      >
                        <MoreHorizontal size={16} />
                      </button>
                      {coverMenuOpen && (
                        <div
                          // Anchor to the trigger's inline end (`start-full`)
                          // with a small gap (`ms-1`) so the dropdown opens
                          // INTO the modal toward the form fields, not back
                          // out past the cover (which would clip on the
                          // modal's edge), in either reading direction.
                          className="absolute start-full top-0 ms-1 w-44 rounded-lg shadow-2xl border bg-white text-zinc-800 border-zinc-200 dark:bg-zinc-800 dark:text-zinc-100 dark:border-zinc-700 py-1 text-sm"
                          onClick={(e) => e.stopPropagation()}
                        >
                          <button
                            type="button"
                            onClick={handlePickCover}
                            disabled={coverBusy}
                            className="w-full px-3 py-2 flex items-center gap-2 hover:bg-zinc-100 dark:hover:bg-zinc-700 transition-colors disabled:opacity-50"
                          >
                            <ImageIcon size={14} />
                            <span>
                              {t("playlistModal.coverChange", "Change photo")}
                            </span>
                          </button>
                          {existing.cover_hash && (
                            <button
                              type="button"
                              onClick={handleRemoveCover}
                              disabled={coverBusy}
                              className="w-full px-3 py-2 flex items-center gap-2 hover:bg-zinc-100 dark:hover:bg-zinc-700 transition-colors disabled:opacity-50"
                            >
                              <Trash2 size={14} />
                              <span>
                                {t("playlistModal.coverRemove", "Remove photo")}
                              </span>
                            </button>
                          )}
                        </div>
                      )}
                    </div>
                  )}
                </div>
                <div className="flex-1 min-w-0 flex flex-col justify-center">
                  <div className={`text-sm font-medium truncate ${previewInk}`}>
                    {displayName}
                  </div>
                  <div className={`text-xs mt-1 ${previewInkSoft}`}>
                    {existing.cover_is_auto === 1
                      ? t(
                          "playlistModal.coverAutoHint",
                          "Cover automatique — se met à jour avec le contenu",
                        )
                      : t(
                          "playlistModal.coverManualHint",
                          "Image personnalisée",
                        )}
                  </div>
                </div>
              </div>
            );
          })()}

        {/* Live preview card (shown in create mode only — edit mode uses
            the cover editor block above). */}
        {!isEdit && (
          <div
            className="flex items-end gap-4 p-4 rounded-xl mb-3 min-h-40 transition-colors duration-300"
            style={{ background: previewBackground }}
          >
            <div
              className={`w-28 h-28 rounded-lg overflow-hidden shadow-lg flex items-center justify-center shrink-0 transition-colors duration-300 ${currentColor.tileBg} ${currentColor.tileText}`}
            >
              {previewCoverUrl ? (
                <img
                  src={previewCoverUrl}
                  alt=""
                  className="w-full h-full object-cover"
                />
              ) : (
                <CurrentIconComponent size={42} />
              )}
            </div>
            <div className="flex-1 min-w-0">
              <div className={`text-2xl font-bold break-words ${previewInk}`}>
                {displayName}
              </div>
              <div className={`text-xs ${previewInkSoft}`}>
                {previewTrackCount === null
                  ? t("playlistModal.previewSubtitleUncounted")
                  : previewTrackCount
                    ? t("playlistModal.previewSubtitleCount", {
                        count: previewTrackCount,
                      })
                    : t("playlistModal.previewSubtitle")}
              </div>
            </div>
          </div>
        )}
        {!isEdit && (
          <button
            type="button"
            onClick={() => void handlePickCover()}
            disabled={isSubmitting || coverBusy}
            className="mb-5 inline-flex items-center gap-2 rounded-lg px-3 py-2 text-sm font-medium text-zinc-700 hover:bg-zinc-100 dark:text-zinc-200 dark:hover:bg-zinc-800"
          >
            {coverBusy ? (
              <Loader2 size={17} className="animate-spin" />
            ) : (
              <ImageIcon size={17} />
            )}
            {pendingCoverPath
              ? t("playlistModal.coverChange")
              : t("playlistModal.addCover")}
          </button>
        )}

        <div className="border-t border-zinc-100 dark:border-zinc-800 mb-4" />

        {/* Name field */}
        <div className="mb-4">
          <label
            htmlFor="playlist-name"
            className="block text-[10px] font-bold tracking-widest text-zinc-500 uppercase mb-2"
          >
            {t("playlistModal.nameLabel")}{" "}
            <span className="text-red-500">*</span>
          </label>
          <input
            id="playlist-name"
            type="text"
            value={name}
            onChange={(e) => setName(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && canSubmit) handleCreate();
            }}
            placeholder={t("playlistModal.namePlaceholder")}
            autoFocus
            className="w-full px-4 py-3 rounded-xl bg-zinc-50 dark:bg-zinc-800/50 border border-zinc-200 dark:border-zinc-700 text-zinc-900 dark:text-white placeholder:text-zinc-400 dark:placeholder:text-zinc-500 focus:outline-none focus:ring-2 focus:ring-emerald-500 focus:border-transparent transition-colors"
          />
        </div>

        {/* Description field */}
        <div className="mb-4">
          <label
            htmlFor="playlist-description"
            className="block text-[10px] font-bold tracking-widest text-zinc-500 uppercase mb-2"
          >
            {t("playlistModal.descriptionLabel")}{" "}
            <span className="text-zinc-400 normal-case tracking-normal font-normal">
              {t("common.optional")}
            </span>
          </label>
          <textarea
            id="playlist-description"
            value={description}
            onChange={(e) => setDescription(e.target.value)}
            placeholder={t("playlistModal.descriptionPlaceholder")}
            rows={2}
            className="w-full px-4 py-3 rounded-xl bg-zinc-50 dark:bg-zinc-800/50 border border-zinc-200 dark:border-zinc-700 text-zinc-900 dark:text-white placeholder:text-zinc-400 dark:placeholder:text-zinc-500 focus:outline-none focus:ring-2 focus:ring-emerald-500 focus:border-transparent transition-colors resize-none"
          />
        </div>

        {/* Color picker */}
        <div className="mb-4">
          <div className="block text-[10px] font-bold tracking-widest text-zinc-500 uppercase mb-3">
            {t("playlistModal.colorModeLabel")}
          </div>
          <div className="flex flex-wrap gap-2">
            {(["auto", "manual"] as const).map((mode) => (
              <button
                key={mode}
                type="button"
                onClick={() => setColorMode(mode)}
                aria-pressed={colorMode === mode}
                className={`px-3 py-2 rounded-lg text-sm border transition-colors ${colorMode === mode ? "border-emerald-500 bg-emerald-50 text-emerald-800 dark:bg-emerald-900/30 dark:text-emerald-200" : "border-zinc-200 text-zinc-600 dark:border-zinc-700 dark:text-zinc-300"}`}
              >
                {t(
                  mode === "auto"
                    ? "playlistModal.colorAuto"
                    : "playlistModal.colorManual",
                )}
              </button>
            ))}
          </div>
          {colorMode === "manual" && (
            <div className="mt-4">
              <div className="block text-[10px] font-bold tracking-widest text-zinc-500 uppercase mb-3">
                {t("playlistModal.colorLabel")}
              </div>
              <div className="flex flex-wrap gap-2">
                {PLAYLIST_COLORS.map((color) => {
                  const isSelected = color.id === selectedColorId;
                  return (
                    <button
                      key={color.id}
                      type="button"
                      onClick={() => setSelectedColorId(color.id)}
                      aria-label={t("playlistModal.colorAria", {
                        color: color.id,
                      })}
                      aria-pressed={isSelected}
                      className={`w-8 h-8 rounded-full ${color.swatch} transition-transform hover:scale-110 ${
                        isSelected
                          ? `ring-2 ring-offset-2 ring-offset-white dark:ring-offset-surface-dark-elevated ${color.ring}`
                          : ""
                      }`}
                    />
                  );
                })}
              </div>
            </div>
          )}
        </div>

        {/* Icon picker */}
        <div className="mb-6">
          <div className="block text-[10px] font-bold tracking-widest text-zinc-500 uppercase mb-3">
            {t("playlistModal.iconLabel")}
          </div>
          <div className="flex flex-wrap gap-2">
            {PLAYLIST_ICONS.map((icon) => {
              const isSelected = icon.id === selectedIconId;
              const IconComponent = icon.Icon;
              return (
                <button
                  key={icon.id}
                  type="button"
                  onClick={() => setSelectedIconId(icon.id)}
                  aria-label={t("playlistModal.iconAria", { icon: icon.id })}
                  aria-pressed={isSelected}
                  className={`w-10 h-10 rounded-lg flex items-center justify-center transition-colors duration-200 ${
                    isSelected
                      ? `${currentColor.tileBg} ${currentColor.tileText}`
                      : "bg-zinc-50 dark:bg-zinc-800/50 text-zinc-400 hover:bg-zinc-100 dark:hover:bg-zinc-800 hover:text-zinc-600 dark:hover:text-zinc-300"
                  }`}
                >
                  <IconComponent size={18} />
                </button>
              );
            })}
          </div>
        </div>

        {/* Mirror to the remote server. Create mode only, and only when a
            native server is connected. The server keeps its own playlist
            metadata, so only the name travels; colour / icon / cover stay
            local.

            Localized like everything else: this used to be an English
            literal, justified by sync_v2 being "unreachable in stock
            builds" — true when the feature was opt-in, false since it
            joined the default set, which left one English line in the
            middle of a translated dialog. */}
        {!isEdit && remote.available && (
          <label className="flex items-center gap-2 mb-4 text-sm text-zinc-600 dark:text-zinc-300 cursor-pointer select-none">
            <input
              type="checkbox"
              checked={alsoOnServer}
              onChange={(e) => setAlsoOnServer(e.target.checked)}
              className="w-4 h-4 rounded border-zinc-300 dark:border-zinc-600 text-emerald-500 focus:ring-emerald-500"
            />
            <span>
              {t("playlistModal.alsoOnServer", {
                server:
                  remote.serverName ?? t("playlistModal.alsoOnServerFallback"),
              })}
            </span>
          </label>
        )}

        {/* Footer actions */}
        {submitError && (
          <div
            role="alert"
            className="mb-4 rounded-xl bg-red-50 p-3 text-sm text-red-700 dark:bg-red-950/30 dark:text-red-300"
          >
            <p>{submitError}</p>
            {created != null && (
              <div className="mt-2 flex flex-wrap gap-2">
                <button
                  type="button"
                  onClick={() => void finishCover(created)}
                  disabled={isSubmitting}
                  className="font-semibold underline disabled:opacity-50"
                >
                  {t("playlistModal.retryCover")}
                </button>
                <button
                  type="button"
                  onClick={onClose}
                  className="font-semibold underline"
                >
                  {t("playlistModal.finishWithoutCover")}
                </button>
              </div>
            )}
          </div>
        )}
        <div className="flex items-center justify-end space-x-3">
          <button
            type="button"
            onClick={onClose}
            className="px-4 py-2 rounded-xl text-sm font-medium text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200 transition-colors"
          >
            {t("common.cancel")}
          </button>
          <button
            type="button"
            onClick={() => void handleCreate()}
            disabled={
              !canSubmit || isSubmitting || coverBusy || created != null
            }
            className={`px-5 py-2 rounded-xl text-sm font-semibold text-white flex items-center space-x-2 shadow-lg transition-all duration-300 active:scale-[0.98] disabled:opacity-50 disabled:cursor-not-allowed disabled:pointer-events-none ${currentColor.button}`}
          >
            {isEdit ? <Check size={16} /> : <Plus size={16} />}
            <span>
              {isEdit
                ? t("playlistModal.editSubmit")
                : t("playlistModal.submit")}
            </span>
          </button>
        </div>
      </AnimatedModalContent>
    </AnimatedModalShell>
  );
}
