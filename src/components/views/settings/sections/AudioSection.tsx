import { useTranslation } from "react-i18next";
import {
  DSD_PRECISION_TAPS,
  REPLAYGAIN_ADJUST_LIMIT_DB,
  REPLAYGAIN_MODES,
  type AudioSettingsSnapshot,
} from "../../../../lib/tauri/player";
import type { KeptSetting } from "../../../../hooks/useKeptSetting";
import { audioChange, type AudioSwitch } from "../../../../lib/settingSources";
import { EqualizerCard } from "../EqualizerCard";
import { ExclusiveModeCard } from "../ExclusiveModeCard";
import { ExtraOutputsCard } from "../ExtraOutputsCard";
import { SettingsCategoryHeader } from "../SettingsCategoryHeader";
import { SettingsChoiceCards } from "../SettingsChoiceCards";
import { SettingsGroup } from "../SettingsGroup";
import {
  CrossfadePreview,
  PrecisionBars,
  ReplayGainPreview,
} from "../settingsPreviews";
import { StereoImageCard } from "../StereoImageCard";
import { TestToneCard } from "../TestToneCard";
import { UnderstandingAudioCard } from "../UnderstandingAudioCard";
import { ToggleSwitch } from "../ToggleSwitch";
import {
  AudioWaveform,
  ChevronsRight,
  Disc3,
  Gauge,
  Headphones,
  Shuffle,
  Sparkles,
  Unplug,
  Volume2,
} from "lucide-react";

/** The settings are `null` until they are known. */
interface AudioSectionProps {
  audio: AudioSettingsSnapshot | null;
  autoMix: boolean | null;
  changeAudio: KeptSetting<AudioSettingsSnapshot>["change"];
  dopPlatformSupported: boolean;
  dynamicCrossfade: boolean | null;
  handleToggleAutoMix: () => void;
  handleToggleDynamicCrossfade: () => void;
  handleToggleSmartCrossfade: () => void;
  smartCrossfade: boolean | null;
  targetGroup: string | null;
}

export function AudioSection({
  audio,
  autoMix,
  changeAudio,
  dopPlatformSupported,
  dynamicCrossfade,
  handleToggleAutoMix,
  handleToggleDynamicCrossfade,
  handleToggleSmartCrossfade,
  smartCrossfade,
  targetGroup,
}: AudioSectionProps) {
  const { t } = useTranslation();
  const crossfadeSec = audio && Math.round(audio.crossfade_ms / 1000);
  const switchProps = (field: AudioSwitch) => ({
    enabled: audio?.[field] ?? null,
    onToggle: () =>
      void changeAudio(audioChange.toggle(field, !audio?.[field])),
  });
  return (
    <section
      aria-labelledby="settings-heading-playback"
      className="settings-category"
    >
      <SettingsCategoryHeader category="playback" />
      <SettingsGroup
        id="understanding"
        reveal={targetGroup === "understanding"}
      >
        <UnderstandingAudioCard />
      </SettingsGroup>
      <SettingsGroup id="output" reveal={targetGroup === "output"}>
        <ExclusiveModeCard />
        {dopPlatformSupported && (
          <div className="settings-row flex items-center justify-between">
            <div className="flex items-center space-x-4 min-w-0">
              <AudioWaveform
                size={16}
                className="settings-row-icon"
                aria-hidden="true"
              />
              <div className="min-w-0">
                <div className="text-sm font-medium text-zinc-900 dark:text-white">
                  {t("settings.dsdDop.title")}
                </div>
                <div className="text-xs settings-description">
                  {t("settings.dsdDop.subtitle")}
                </div>
              </div>
            </div>
            <ToggleSwitch
              {...switchProps("dsd_dop")}
              label={t("settings.dsdDop.title")}
            />
          </div>
        )}
        <div className="settings-block">
          <div className="flex items-center space-x-4 min-w-0">
            <AudioWaveform
              size={16}
              className="settings-row-icon"
              aria-hidden="true"
            />
            <div className="min-w-0">
              <div
                id="settings-dsd-precision-label"
                className="text-sm font-medium text-zinc-900 dark:text-white"
              >
                {t("settings.dsdPrecision.title")}
              </div>
              <div className="text-xs settings-description">
                {t("settings.dsdPrecision.subtitle")}
              </div>
            </div>
          </div>
          <div className="mt-4">
            <SettingsChoiceCards
              compact
              minWidth={8}
              labelledBy="settings-dsd-precision-label"
              value={
                DSD_PRECISION_TAPS.find((taps) => taps === audio?.dsd_taps) ??
                null
              }
              disabled={audio === null}
              onChange={(taps) =>
                void changeAudio(audioChange.dsdPrecision(taps))
              }
              choices={DSD_PRECISION_TAPS.map((taps, index) => ({
                value: taps,
                label:
                  taps === 256
                    ? t("settings.dsdPrecision.standard")
                    : taps === 1024
                      ? t("settings.dsdPrecision.high")
                      : t("settings.dsdPrecision.max"),
                // "Taps: 1024" rather than "1024 taps": no plural to agree.
                hint: t("settings.dsdPrecision.tapsValue", {
                  value: taps,
                }),
                preview: (
                  <PrecisionBars
                    level={index + 2}
                    of={DSD_PRECISION_TAPS.length + 1}
                  />
                ),
              }))}
            />
          </div>
        </div>
        <div className="settings-row flex items-center justify-between">
          <div className="flex items-center space-x-4">
            <Unplug
              size={16}
              className="settings-row-icon"
              aria-hidden="true"
            />
            <div>
              <div className="text-sm font-medium text-zinc-900 dark:text-white">
                {t("settings.pauseOnDeviceLoss.title")}
              </div>
              <div className="text-xs settings-description">
                {t("settings.pauseOnDeviceLoss.subtitle")}
              </div>
            </div>
          </div>
          <ToggleSwitch
            {...switchProps("pause_on_device_loss")}
            label={t("settings.pauseOnDeviceLoss.title")}
          />
        </div>
        <TestToneCard />
        <ExtraOutputsCard />
      </SettingsGroup>
      <SettingsGroup id="transitions" reveal={targetGroup === "transitions"}>
        <div className="settings-row flex items-center justify-between">
          <div className="flex items-center space-x-4">
            <ChevronsRight
              size={16}
              className="settings-row-icon"
              aria-hidden="true"
            />
            <div>
              <div className="text-sm font-medium text-zinc-900 dark:text-white">
                {t("settings.gapless.title")}
              </div>
              <div className="text-xs settings-description">
                {t("settings.gapless.subtitle")}
              </div>
            </div>
          </div>
          <ToggleSwitch
            {...switchProps("gapless")}
            label={t("settings.gapless.title")}
          />
        </div>
        <div className="settings-row flex items-center justify-between">
          <div className="flex items-center space-x-4">
            <Shuffle
              size={16}
              className="settings-row-icon"
              aria-hidden="true"
            />
            <div>
              <div className="text-sm font-medium text-zinc-900 dark:text-white">
                {t("settings.crossfade.title")}
              </div>
              <div className="text-xs settings-description">
                {t("settings.crossfade.subtitle")}
              </div>
            </div>
          </div>
          <div className="flex items-center space-x-3">
            <span className={crossfadeSec === null ? "invisible" : "contents"}>
              <CrossfadePreview seconds={crossfadeSec ?? 0} max={12} />
            </span>
            <input
              type="range"
              // An audio slider, like the volume: left to right in every
              // language; its label and value still follow the page.
              dir="ltr"
              min={0}
              max={12}
              step={1}
              value={crossfadeSec ?? 0}
              disabled={crossfadeSec === null}
              onChange={(e) =>
                void changeAudio(audioChange.crossfade(Number(e.target.value)))
              }
              className="w-32 h-1.5 rounded-full appearance-none bg-zinc-200 dark:bg-zinc-700 accent-emerald-500 cursor-pointer disabled:opacity-40 disabled:cursor-default"
              aria-label={t("settings.crossfade.title")}
            />
            <span className="text-sm font-medium text-zinc-500 w-10 text-end tabular-nums">
              {crossfadeSec === null ? "" : `${crossfadeSec} s`}
            </span>
          </div>
        </div>
        <div className="settings-dependent">
          <div className="settings-row flex items-center justify-between">
            <div className="flex items-center space-x-4">
              <Sparkles
                size={16}
                className="settings-row-icon"
                aria-hidden="true"
              />
              <div>
                <div className="text-sm font-medium text-zinc-900 dark:text-white">
                  {t("settings.smartCrossfade.title")}
                </div>
                <div className="text-xs settings-description">
                  {t("settings.smartCrossfade.subtitle")}
                </div>
              </div>
            </div>
            <ToggleSwitch
              enabled={smartCrossfade}
              onToggle={handleToggleSmartCrossfade}
              label={t("settings.smartCrossfade.title")}
            />
          </div>
          <div className="settings-row flex items-center justify-between">
            <div className="flex items-center space-x-4">
              <Gauge
                size={16}
                className="settings-row-icon"
                aria-hidden="true"
              />
              <div>
                <div className="text-sm font-medium text-zinc-900 dark:text-white">
                  {t("settings.dynamicCrossfade.title")}
                </div>
                <div className="text-xs settings-description">
                  {t("settings.dynamicCrossfade.subtitle")}
                </div>
              </div>
            </div>
            <ToggleSwitch
              enabled={dynamicCrossfade}
              onToggle={handleToggleDynamicCrossfade}
              label={t("settings.dynamicCrossfade.title")}
            />
          </div>
          <div className="settings-row flex items-center justify-between">
            <div className="flex items-center space-x-4">
              <Disc3
                size={16}
                className="settings-row-icon"
                aria-hidden="true"
              />
              <div>
                <div className="text-sm font-medium text-zinc-900 dark:text-white">
                  {t("settings.autoMix.title")}
                </div>
                <div className="text-xs settings-description">
                  {t("settings.autoMix.subtitle")}
                </div>
              </div>
            </div>
            <ToggleSwitch
              enabled={autoMix}
              onToggle={handleToggleAutoMix}
              label={t("settings.autoMix.title")}
            />
          </div>
        </div>
      </SettingsGroup>
      <SettingsGroup id="volume" reveal={targetGroup === "volume"}>
        <div className="settings-row flex items-center justify-between">
          <div className="flex items-center space-x-4">
            <Volume2
              size={16}
              className="settings-row-icon"
              aria-hidden="true"
            />
            <div>
              <div className="text-sm font-medium text-zinc-900 dark:text-white">
                {t("settings.normalize.title")}
              </div>
              <div className="text-xs settings-description">
                {t("settings.normalize.subtitle")}
              </div>
            </div>
          </div>
          <ToggleSwitch
            {...switchProps("normalize")}
            label={t("settings.normalize.title")}
          />
        </div>
        <div className="settings-row flex items-center justify-between">
          <div className="flex items-center space-x-4">
            <Volume2
              size={16}
              className="settings-row-icon"
              aria-hidden="true"
            />
            <div>
              <div className="text-sm font-medium text-zinc-900 dark:text-white">
                {t("settings.replayGain.title")}
              </div>
              <div className="text-xs settings-description">
                {t("settings.replayGain.subtitle")}
              </div>
            </div>
          </div>
          <ToggleSwitch
            {...switchProps("replaygain")}
            label={t("settings.replayGain.title")}
          />
        </div>
        {audio?.replaygain && (
          <div className="settings-dependent">
            {/* Pre-amp */}
            <div className="settings-row flex items-center justify-between">
              <div>
                <div className="text-sm font-medium text-zinc-900 dark:text-white">
                  {t("settings.replayGain.preamp.title")}
                </div>
                <div className="text-xs settings-description">
                  {t("settings.replayGain.preamp.subtitle")}
                </div>
              </div>
              <div className="flex items-center space-x-3">
                <input
                  type="range"
                  // An audio slider, like the volume: left to right in every
                  // language; its label and value still follow the page.
                  dir="ltr"
                  min={-REPLAYGAIN_ADJUST_LIMIT_DB}
                  max={REPLAYGAIN_ADJUST_LIMIT_DB}
                  step={0.5}
                  value={audio.replaygain_preamp_db}
                  onChange={(e) =>
                    void changeAudio(
                      audioChange.replayGainOptions({
                        replaygain_preamp_db: Number(e.target.value),
                      }),
                    )
                  }
                  className="w-32 h-1.5 rounded-full appearance-none bg-zinc-200 dark:bg-zinc-700 accent-emerald-500 cursor-pointer"
                  aria-label={t("settings.replayGain.preamp.title")}
                />
                <span className="text-sm font-medium text-zinc-500 w-16 text-end tabular-nums">
                  {t("settings.replayGain.decibels", {
                    value: audio.replaygain_preamp_db.toFixed(1),
                  })}
                </span>
              </div>
            </div>

            {/* Fallback gain for untagged, unanalysed tracks */}
            <div className="settings-row flex items-center justify-between">
              <div>
                <div className="text-sm font-medium text-zinc-900 dark:text-white">
                  {t("settings.replayGain.fallback.title")}
                </div>
                <div className="text-xs settings-description">
                  {t("settings.replayGain.fallback.subtitle")}
                </div>
              </div>
              <div className="flex items-center space-x-3">
                <input
                  type="range"
                  // An audio slider, like the volume: left to right in every
                  // language; its label and value still follow the page.
                  dir="ltr"
                  min={-REPLAYGAIN_ADJUST_LIMIT_DB}
                  max={REPLAYGAIN_ADJUST_LIMIT_DB}
                  step={0.5}
                  value={audio.replaygain_fallback_db}
                  onChange={(e) =>
                    void changeAudio(
                      audioChange.replayGainOptions({
                        replaygain_fallback_db: Number(e.target.value),
                      }),
                    )
                  }
                  className="w-32 h-1.5 rounded-full appearance-none bg-zinc-200 dark:bg-zinc-700 accent-emerald-500 cursor-pointer"
                  aria-label={t("settings.replayGain.fallback.title")}
                />
                <span className="text-sm font-medium text-zinc-500 w-16 text-end tabular-nums">
                  {t("settings.replayGain.decibels", {
                    value: audio.replaygain_fallback_db.toFixed(1),
                  })}
                </span>
              </div>
            </div>

            {/* Track gain vs album gain (#587) */}
            <div className="settings-block">
              <div
                id="settings-replaygain-mode-label"
                className="text-sm font-medium text-zinc-900 dark:text-white"
              >
                {t("settings.replayGain.mode.title")}
              </div>
              <div className="mt-3">
                <SettingsChoiceCards
                  compact
                  minWidth={9}
                  labelledBy="settings-replaygain-mode-label"
                  value={audio.replaygain_mode}
                  onChange={(mode) =>
                    void changeAudio(audioChange.replayGainMode(mode))
                  }
                  choices={REPLAYGAIN_MODES.map((mode) => ({
                    value: mode,
                    label: t(`settings.replayGain.mode.${mode}`),
                    hint: t(`settings.replayGain.mode.${mode}Hint`),
                    preview: <ReplayGainPreview mode={mode} />,
                  }))}
                />
              </div>
            </div>

            {/* Clipping prevention */}
            <div className="settings-row flex items-center justify-between">
              <div>
                <div className="text-sm font-medium text-zinc-900 dark:text-white">
                  {t("settings.replayGain.preventClipping.title")}
                </div>
                <div className="text-xs settings-description">
                  {t("settings.replayGain.preventClipping.subtitle")}
                </div>
              </div>
              <ToggleSwitch
                enabled={audio.replaygain_prevent_clipping}
                onToggle={() =>
                  void changeAudio(
                    audioChange.replayGainOptions({
                      replaygain_prevent_clipping:
                        !audio.replaygain_prevent_clipping,
                    }),
                  )
                }
                label={t("settings.replayGain.preventClipping.title")}
              />
            </div>
          </div>
        )}
      </SettingsGroup>
      <SettingsGroup id="equalizer" bare reveal={targetGroup === "equalizer"}>
        <EqualizerCard />
      </SettingsGroup>
      <SettingsGroup id="stereo" reveal={targetGroup === "stereo"}>
        <StereoImageCard />
      </SettingsGroup>
      <SettingsGroup
        id="outputAdvanced"
        advanced
        reveal={targetGroup === "outputAdvanced"}
      >
        <div className="settings-row flex items-center justify-between">
          <div className="flex items-center space-x-4">
            <Gauge size={16} className="settings-row-icon" aria-hidden="true" />
            <div>
              <div className="text-sm font-medium text-zinc-900 dark:text-white">
                {t("settings.matchSourceRate.title")}
              </div>
              <div className="text-xs settings-description">
                {t("settings.matchSourceRate.subtitle")}
              </div>
            </div>
          </div>
          <ToggleSwitch
            {...switchProps("match_source_rate")}
            label={t("settings.matchSourceRate.title")}
          />
        </div>
        <div className="settings-row flex items-center justify-between">
          <div className="flex items-center space-x-4">
            <Headphones
              size={16}
              className="settings-row-icon"
              aria-hidden="true"
            />
            <div>
              <div className="text-sm font-medium text-zinc-900 dark:text-white">
                {t("settings.mono.title")}
              </div>
              <div className="text-xs settings-description">
                {t("settings.mono.subtitle")}
              </div>
            </div>
          </div>
          <ToggleSwitch
            {...switchProps("mono")}
            label={t("settings.mono.title")}
          />
        </div>
      </SettingsGroup>
    </section>
  );
}
