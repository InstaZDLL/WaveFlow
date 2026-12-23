import { useTranslation } from "react-i18next";
import { useKeptSetting, useKeptToggle } from "../../../hooks/useKeptSetting";
import {
  AUDIO_SETTINGS,
  audioChange,
  AUTO_ANALYZE,
  AUTOMIX,
} from "../../../lib/settingSources";
import { FeatureCard } from "../../discovery/FeatureCard";
import { StepHeading } from "./StepHeading";

/**
 * The fade a "crossfade" card turns on. Settings → Playback keeps the
 * slider (0-12 s); the card is a yes or no, and a yes needs a length.
 */
const CROSSFADE_ON_SECONDS = 6;

/**
 * Listening: the transitions, the loudness and the analysis that feeds
 * the radios and AutoMix. Each card is the switch Settings has for it, the
 * same kept setting (`settingSources`): both show one value.
 */
export function ListeningStep({ onTouch }: { onTouch: () => void }) {
  const { t } = useTranslation();
  const { value: audio, change } = useKeptSetting(AUDIO_SETTINGS);
  const crossfadeOn = audio && audio.crossfade_ms > 0;
  const toggleCrossfade = () =>
    void change(
      audioChange.crossfade(crossfadeOn ? 0 : CROSSFADE_ON_SECONDS, true),
    );
  const autoMix = useKeptToggle(AUTOMIX);
  const analysis = useKeptToggle(AUTO_ANALYZE);

  return (
    <div>
      <StepHeading
        title={t("onboarding.listening.title")}
        lede={t("onboarding.listening.lede")}
      />
      <div className="mt-7 grid grid-cols-1 gap-3 sm:grid-cols-2">
        <FeatureCard
          art="crossfade"
          title={t("onboarding.listening.crossfade.title")}
          benefit={t("onboarding.listening.crossfade.benefit", {
            seconds: CROSSFADE_ON_SECONDS,
          })}
          checked={crossfadeOn}
          onToggle={() => {
            onTouch();
            toggleCrossfade();
          }}
        />
        <FeatureCard
          art="automix"
          title={t("onboarding.listening.automix.title")}
          benefit={t("onboarding.listening.automix.benefit")}
          checked={autoMix.on}
          disabled={crossfadeOn === null}
          onToggle={() => {
            onTouch();
            // AutoMix places the crossfade; with no crossfade length set
            // it has nothing to place, so turning it on turns that on.
            if (!autoMix.on && !crossfadeOn) toggleCrossfade();
            void autoMix.toggle();
          }}
        />
        <FeatureCard
          art="replaygain"
          title={t("onboarding.listening.replaygain.title")}
          benefit={t("onboarding.listening.replaygain.benefit")}
          checked={audio?.replaygain ?? null}
          onToggle={() => {
            onTouch();
            void change(audioChange.toggle("replaygain", !audio?.replaygain));
          }}
        />
        <FeatureCard
          art="analysis"
          title={t("onboarding.listening.analysis.title")}
          benefit={t("onboarding.listening.analysis.benefit")}
          checked={analysis.on}
          onToggle={() => {
            onTouch();
            void analysis.toggle();
          }}
        />
      </div>
    </div>
  );
}
