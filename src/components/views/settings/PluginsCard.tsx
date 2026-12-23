import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  Puzzle,
  Trash2,
  Globe,
  Database,
  FileText,
  Package,
  Settings2,
  Users,
  FolderOpen,
  AlertTriangle,
} from "lucide-react";

import {
  listInstalledPlugins,
  setPluginEnabled,
  uninstallPlugin,
  openPluginsFolder,
  type PluginInfo,
  type PluginFailure,
} from "../../../lib/tauri/plugins";
import { PLUGIN_AVAILABILITY_EVENT } from "../../../hooks/usePluginAvailability";
import { useKeptSetting } from "../../../hooks/useKeptSetting";
import { askKept, type KeptSource } from "../../../lib/keptSettings";
import { useLocalizedText } from "../../../hooks/useLocalizedText";
import { PluginOptions } from "./PluginOptions";
import { ToggleSwitch } from "../../common/ToggleSwitch";
import { PluginWorldBadge } from "./PluginWorldBadge";

const PLUGINS: KeptSource<PluginInfo[]> = {
  name: "installed plugins",
  scope: "app",
  read: listInstalledPlugins,
};
const NO_PLUGINS: PluginInfo[] = [];

const errorText = (err: unknown) =>
  err instanceof Error ? err.message : String(err);

/// Fire the cross-component "plugin availability changed" bus so
/// Sidebar + WebRadioView refresh their conditional rendering.
function notifyAvailabilityChanged() {
  window.dispatchEvent(new CustomEvent(PLUGIN_AVAILABILITY_EVENT));
}

/**
 * Settings → Plugins panel (Phase 3.2). Lists every plugin
 * installed under `<app-data>/waveflow/plugins/`, surfaces its
 * manifest metadata + permissions, and exposes the enable toggle +
 * uninstall flow.
 *
 * Empty state is the normal case for v1.5.0 because the only
 * supported install path is sideload (drop a directory under
 * `<app-data>/waveflow/plugins/<id>/`). Phase 4 ships Web Radio
 * pre-installed; an official store + the install flow land
 * post-1.5.0.
 *
 * Uninstall uses an inline confirm (a second click on the same
 * row's button) rather than a modal — Settings is already a
 * focused surface, a modal would feel heavy for a per-row action.
 */
export function PluginsCard({
  variant = "card",
}: {
  /** The settings card it was born as, or a grid of tiles for the
   *  Extensions page; a tile whose options are open takes the row. */
  variant?: "card" | "grid";
} = {}) {
  const grid = variant === "grid";
  const { t } = useTranslation();
  // Plugin descriptions are authored in each plugin's manifest, not in
  // our i18next files — they carry their own language map.
  const localized = useLocalizedText();
  const {
    value: installed,
    error: loadError,
    change,
    put,
    reread,
  } = useKeptSetting(PLUGINS);
  const plugins = installed ?? NO_PLUGINS;
  const loading = installed === null && loadError === null;
  const [actionError, setError] = useState<string | null>(null);
  const error =
    actionError ?? (loadError === null ? null : errorText(loadError));
  const [confirmingUninstall, setConfirmingUninstall] = useState<string | null>(
    null,
  );
  const [busyId, setBusyId] = useState<string | null>(null);
  // Which plugin's inline options panel is open (only one at a time keeps the
  // list short no matter how many plugins are installed).
  const [optionsFor, setOptionsFor] = useState<string | null>(null);

  // The store beside this list dispatches the same event after an install
  // (and this list after a toggle or an uninstall): read again on it, so
  // the two never show different sets of plugins.
  useEffect(() => {
    const onChanged = () => {
      setError(null);
      void reread();
    };
    window.addEventListener(PLUGIN_AVAILABILITY_EVENT, onChanged);
    return () =>
      window.removeEventListener(PLUGIN_AVAILABILITY_EVENT, onChanged);
  }, [reread]);

  const onToggle = async (plugin: PluginInfo) => {
    const enabled = !plugin.enabled;
    setBusyId(plugin.id);
    const outcome = await change({
      lane: plugin.id,
      apply: (held) =>
        held.map((p) => (p.id === plugin.id ? { ...p, enabled } : p)),
      write: () => setPluginEnabled(plugin.id, enabled),
    });
    setBusyId(null);
    if (outcome.saved) notifyAvailabilityChanged();
    else setError(errorText(outcome.error));
  };

  // The list is read again before the question is asked: the one on screen
  // can be from an earlier opening of the page, and a version the user has
  // not seen is not theirs to remove. A read that fails says so, and the
  // same button asks again. An answer that comes after a newer one is
  // dropped, and the question asked over that one.
  const onAskUninstall = async (pluginId: string) => {
    setBusyId(pluginId);
    setError(null);
    try {
      const answered = askKept(PLUGINS, null);
      answered(await listInstalledPlugins());
      setConfirmingUninstall(pluginId);
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusyId(null);
    }
  };

  const onUninstall = async (pluginId: string) => {
    setBusyId(pluginId);
    // Sent at once rather than behind the switches: held up, it could
    // remove another version installed from the catalogue meanwhile.
    try {
      await uninstallPlugin(pluginId);
      // Off the list, whatever the read that follows says.
      put((confirmed) => confirmed.filter((p) => p.id !== pluginId));
      setConfirmingUninstall(null);
      notifyAvailabilityChanged();
    } catch (err) {
      setError(errorText(err));
      // It can fail once the plugin is gone, on the data it left.
      void reread();
    } finally {
      setBusyId(null);
    }
  };

  return (
    <section
      aria-labelledby="settings-plugins-heading"
      className={
        grid
          ? "space-y-3"
          : "bg-white dark:bg-zinc-900 rounded-2xl border border-zinc-200 dark:border-zinc-800 overflow-hidden"
      }
    >
      <header
        className={
          grid
            ? "flex items-start gap-3 px-1"
            : "px-4 py-3 border-b border-zinc-200 dark:border-zinc-800 flex items-start gap-3"
        }
      >
        <Puzzle
          size={20}
          className="text-zinc-400 mt-0.5 shrink-0"
          aria-hidden="true"
        />
        <div className="min-w-0">
          <h3
            id="settings-plugins-heading"
            className="text-sm font-medium text-zinc-900 dark:text-white"
          >
            {t("settings.plugins.title")}
          </h3>
          <p className="text-xs mt-0.5 settings-description">
            {t("settings.plugins.subtitle")}
          </p>
        </div>
      </header>

      {error && (
        <div
          role="alert"
          className="px-4 py-2 bg-red-50 dark:bg-red-950/30 text-xs text-red-700 dark:text-red-300 border-b border-red-200 dark:border-red-900"
        >
          {error}
        </div>
      )}

      {loading ? (
        <div className="px-4 py-6 text-xs text-zinc-500 dark:text-zinc-400 text-center">
          {t("settings.plugins.loading")}
        </div>
      ) : plugins.length === 0 ? (
        <div className="px-4 py-8 text-center">
          <Puzzle
            size={32}
            className="mx-auto text-zinc-300 dark:text-zinc-700 mb-2"
            aria-hidden="true"
          />
          <p className="text-sm text-zinc-600 dark:text-zinc-300">
            {t("settings.plugins.emptyTitle")}
          </p>
          <p className="text-xs text-zinc-500 dark:text-zinc-400 mt-1">
            {t("settings.plugins.emptyHint")}
          </p>
          <button
            type="button"
            onClick={() => {
              openPluginsFolder().catch((e: unknown) => {
                setError(e instanceof Error ? e.message : String(e));
              });
            }}
            className="mt-3 inline-flex items-center space-x-2 px-4 py-2 rounded-xl border border-zinc-200 bg-white text-sm font-medium text-zinc-700 hover:bg-zinc-50 dark:border-zinc-700 dark:bg-zinc-800 dark:text-zinc-300 dark:hover:bg-zinc-700 transition-colors focus:outline-none focus-visible:ring-2 focus-visible:ring-emerald-500"
          >
            <FolderOpen size={14} aria-hidden="true" />
            <span>{t("settings.plugins.openFolder")}</span>
          </button>
        </div>
      ) : (
        <ul
          className={
            grid
              ? "grid grid-cols-1 gap-3 md:grid-cols-2 xl:grid-cols-3"
              : "divide-y divide-zinc-200 dark:divide-zinc-800"
          }
        >
          {plugins.map((plugin) => {
            const isBusy = busyId === plugin.id;
            const isConfirming = confirmingUninstall === plugin.id;
            const description = localized(plugin.description);
            return (
              <li
                key={plugin.id}
                className={
                  grid
                    ? `flex flex-col rounded-2xl border border-zinc-200 bg-white p-4 dark:border-zinc-800 dark:bg-zinc-900 ${optionsFor === plugin.id ? "md:col-span-2 xl:col-span-3" : ""}`
                    : "px-4 py-3"
                }
              >
                <div className="flex items-start justify-between gap-3">
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-2 flex-wrap">
                      <span className="text-sm font-medium text-zinc-900 dark:text-white truncate">
                        {plugin.name}
                      </span>
                      <span className="text-xs text-zinc-500 dark:text-zinc-400">
                        v{plugin.version}
                      </span>
                      <PluginWorldBadge world={plugin.world} />
                      {plugin.failure && <BrokenBadge />}
                    </div>
                    <div className="text-xs text-zinc-500 dark:text-zinc-400 mt-0.5 truncate">
                      {t("settings.plugins.byAuthor", {
                        author: plugin.author,
                      })}
                    </div>
                    {description && (
                      <p
                        className={`text-xs text-zinc-600 dark:text-zinc-300 mt-1 leading-relaxed ${grid ? "line-clamp-2" : ""}`}
                      >
                        {description}
                      </p>
                    )}
                    {plugin.failure && (
                      <BrokenReason failure={plugin.failure} />
                    )}
                    <PermissionsRow
                      permissions={plugin.permissions}
                      assetsCount={plugin.assets.length}
                    />
                  </div>
                  <div className="flex flex-col items-end gap-2 shrink-0">
                    <div className="flex items-center gap-2">
                      {plugin.hasOptions && (
                        <button
                          type="button"
                          onClick={() =>
                            setOptionsFor((cur) =>
                              cur === plugin.id ? null : plugin.id,
                            )
                          }
                          aria-expanded={optionsFor === plugin.id}
                          aria-label={t("settings.plugins.optionsAria", {
                            name: plugin.name,
                          })}
                          className={`p-1 rounded transition-colors focus:outline-none focus-visible:ring-2 focus-visible:ring-emerald-500 ${
                            optionsFor === plugin.id
                              ? "bg-zinc-100 dark:bg-zinc-800 text-zinc-700 dark:text-zinc-200"
                              : "text-zinc-400 hover:bg-zinc-100 dark:hover:bg-zinc-800 hover:text-zinc-600 dark:hover:text-zinc-300"
                          }`}
                        >
                          <Settings2 size={16} aria-hidden="true" />
                        </button>
                      )}
                      {/* The word stays: the switch says on or off, but
                          only the text names which of the two this is
                          without relying on colour. */}
                      <div className="flex items-center gap-2">
                        <span className="text-xs text-zinc-500 dark:text-zinc-400">
                          {plugin.enabled
                            ? t("settings.plugins.enabled")
                            : t("settings.plugins.disabled")}
                        </span>
                        <ToggleSwitch
                          enabled={plugin.enabled}
                          onToggle={() => {
                            void onToggle(plugin);
                          }}
                          disabled={isBusy}
                          label={t("settings.plugins.toggleAria", {
                            name: plugin.name,
                          })}
                        />
                      </div>
                    </div>
                    {plugin.bundled ? (
                      // Bundled plugins re-seed at every boot, so an
                      // uninstall is just a one-launch ghost state.
                      // Surface a passive label so the user knows
                      // "Disable" is the right knob, not Uninstall.
                      <span
                        className="flex items-center gap-1 text-[11px] text-zinc-500 dark:text-zinc-400 italic"
                        title={t("settings.plugins.bundledHint")}
                      >
                        <Package size={12} aria-hidden="true" />
                        <span>{t("settings.plugins.bundled")}</span>
                      </span>
                    ) : isConfirming ? (
                      <div
                        role="group"
                        aria-label={t("settings.plugins.confirmUninstall", {
                          name: plugin.name,
                        })}
                        className="flex items-center gap-1"
                      >
                        <button
                          type="button"
                          onClick={() => {
                            void onUninstall(plugin.id);
                          }}
                          disabled={isBusy}
                          className="px-2 py-1 text-xs font-medium text-white bg-red-600 hover:bg-red-700 rounded disabled:opacity-50 focus:outline-none focus-visible:ring-2 focus-visible:ring-red-500"
                        >
                          {t("settings.plugins.confirmYes")}
                        </button>
                        <button
                          type="button"
                          onClick={() => setConfirmingUninstall(null)}
                          disabled={isBusy}
                          className="px-2 py-1 text-xs font-medium text-zinc-700 dark:text-zinc-200 bg-zinc-100 hover:bg-zinc-200 dark:bg-zinc-800 dark:hover:bg-zinc-700 rounded disabled:opacity-50 focus:outline-none focus-visible:ring-2 focus-visible:ring-emerald-500"
                        >
                          {t("settings.plugins.confirmNo")}
                        </button>
                      </div>
                    ) : (
                      <button
                        type="button"
                        onClick={() => {
                          void onAskUninstall(plugin.id);
                        }}
                        disabled={isBusy}
                        className="flex items-center gap-1 px-2 py-1 text-xs font-medium text-red-600 dark:text-red-400 hover:bg-red-50 dark:hover:bg-red-950/30 rounded disabled:opacity-50 focus:outline-none focus-visible:ring-2 focus-visible:ring-red-500"
                        aria-label={t("settings.plugins.uninstallAria", {
                          name: plugin.name,
                        })}
                      >
                        <Trash2 size={14} aria-hidden="true" />
                        <span>{t("settings.plugins.uninstall")}</span>
                      </button>
                    )}
                  </div>
                </div>
                {optionsFor === plugin.id && <PluginOptions plugin={plugin} />}
              </li>
            );
          })}
        </ul>
      )}
    </section>
  );
}

function BrokenBadge() {
  const { t } = useTranslation();
  return (
    <span className="inline-flex items-center gap-1 text-[10px] uppercase tracking-wide font-medium px-1.5 py-0.5 rounded bg-amber-50 text-amber-700 dark:bg-amber-950/30 dark:text-amber-400">
      <AlertTriangle size={10} aria-hidden="true" />
      {t("settings.plugins.broken.badge")}
    </span>
  );
}

/** Backend failure code → the `settings.plugins.broken.*` key that
 *  explains it. A code missing here falls back to the generic string
 *  rather than rendering a raw token: a backend that learns a new
 *  failure kind before the translations catch up must still produce a
 *  row that reads as a sentence. */
const REASON_KEYS: Record<string, string> = {
  "not-a-component": "notAComponent",
  unreadable: "unreadable",
  "too-large": "tooLarge",
  manifest: "manifest",
};

/**
 * The reason a plugin will not run, in two registers: a sentence the
 * reader can act on, then the backend's own line underneath.
 *
 * The technical line is shown rather than hidden behind a tooltip
 * because it is the part that travels — into an issue, into a message
 * to the plugin's author — and a tooltip cannot be copied.
 */
function BrokenReason({ failure }: { failure: PluginFailure }) {
  const { t } = useTranslation();
  const key = REASON_KEYS[failure.code] ?? "loadFailed";
  const reason = t(`settings.plugins.broken.${key}`);
  return (
    <p className="mt-1 text-xs leading-relaxed text-amber-700 dark:text-amber-400">
      {reason}{" "}
      <span className="text-zinc-500 dark:text-zinc-400 break-words">
        {failure.detail}
      </span>
    </p>
  );
}

function PermissionsRow({
  permissions,
  assetsCount,
}: {
  permissions: PluginInfo["permissions"];
  assetsCount: number;
}) {
  const { t } = useTranslation();
  const chips: { key: string; icon: typeof Globe; label: string }[] = [];
  if (permissions.http.length > 0) {
    chips.push({
      key: "http",
      icon: Globe,
      label: t("settings.plugins.permissions.http", {
        count: permissions.http.length,
      }),
    });
  }
  if (permissions.storageState) {
    chips.push({
      key: "state",
      icon: Database,
      label: t("settings.plugins.permissions.storageState"),
    });
  }
  if (permissions.libraryReadArtists) {
    chips.push({
      key: "libraryReadArtists",
      icon: Users,
      label: t("settings.plugins.permissions.libraryReadArtists"),
    });
  }
  // `storage.read` (permission to read bundled assets) and the
  // declared asset count are independent surfaces — a plugin can
  // request the permission without shipping assets (forward-compat)
  // and a plugin can ship assets without asking for the
  // permission (manifest oversight). Surface them as separate
  // chips so the user sees the truth on each axis instead of an
  // "Assets (0)" chip when only the permission is set.
  if (permissions.storageRead) {
    chips.push({
      key: "storageRead",
      icon: FileText,
      label: t("settings.plugins.permissions.storageRead"),
    });
  }
  if (assetsCount > 0) {
    chips.push({
      key: "assets",
      icon: FileText,
      label: t("settings.plugins.permissions.assets", { count: assetsCount }),
    });
  }
  if (chips.length === 0) {
    return (
      <p className="text-[11px] text-zinc-400 dark:text-zinc-500 mt-1.5 italic">
        {t("settings.plugins.permissions.none")}
      </p>
    );
  }
  return (
    <ul className="flex flex-wrap gap-1.5 mt-1.5">
      {chips.map(({ key, icon: Icon, label }) => (
        <li
          key={key}
          className="flex items-center gap-1 text-[11px] px-1.5 py-0.5 rounded bg-zinc-100 text-zinc-700 dark:bg-zinc-800 dark:text-zinc-300"
        >
          <Icon size={11} aria-hidden="true" />
          <span>{label}</span>
        </li>
      ))}
    </ul>
  );
}
