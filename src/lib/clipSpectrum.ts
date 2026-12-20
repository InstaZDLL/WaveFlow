import { clipElement, clipState } from "./clipPlayer";

/**
 * The spectrum of the music video on screen (#1259).
 *
 * A clip's sound is the webview's: the track is paused under it, the
 * decoder analyses nothing, and the visualizer stood still on the last
 * frame of the track. So while a clip is open the visualizer reads here,
 * from a **copy** of the element's sound (`captureStream`) handed to a Web
 * Audio analyser. The element goes on playing to the output by itself:
 * nothing it plays passes through this graph, whose context has no output
 * device at all, and the copy is taken before the element's volume, so the
 * shape does not shrink with the slider (the backend's does not either).
 *
 * The maths is `audio/spectrum.rs`'s, kept in step with it: the same 48
 * bands, the same averaging, the same level reference and the same curve,
 * so the shape does not change character between the track and its clip.
 *
 * **Not every clip can be read**, and one that cannot gives `null`, on
 * which the visualizer settles onto its flat line rather than freezing:
 *
 * - WebKit (macOS, Linux) has no `captureStream` on a media element. The
 *   other way in, `createMediaElementSource`, takes the sound away from the
 *   element and makes it depend on the graph, which a decoration is not
 *   worth;
 * - a bound server's clip comes from another origin, which does not allow
 *   the page to read it, so the webview refuses the capture;
 * - a clip may have no sound.
 */

/** `spectrum.rs`'s constants, under their names there. */
const FFT_SIZE = 4096;
const BAND_COUNT = 48;
const MIN_HZ = 30;
const MAX_HZ = 16_000;
const LEVEL_ATTACK_MS = 250;
const LEVEL_RELEASE_MS = 15_000;
const BAND_SMOOTHING_MS = 30;
const MIN_LEVEL = 40;
const HEADROOM = 1.15;
const FLOOR = 0.02;
const KNEE = 0.8;

/**
 * From the analyser's magnitudes to `spectrum.rs`'s. The analyser divides
 * by the FFT's length, which the Rust side does not, and windows with a
 * Blackman (which keeps 0.42 of a tone's height) where the Rust side uses a
 * Hann (0.5).
 */
const MAGNITUDE_SCALE = FFT_SIZE * (0.5 / 0.42);

type CapturableElement = HTMLMediaElement & {
  captureStream?: () => MediaStream;
};

/** Whether this webview can copy a media element's sound. */
export function canCaptureClip(): boolean {
  return "captureStream" in HTMLMediaElement.prototype;
}

interface Tap {
  element: HTMLMediaElement;
  context: AudioContext;
  stream: MediaStream;
  source: MediaStreamAudioSourceNode;
  analyser: AnalyserNode;
  /** The analyser's output, in dB, one per bin. */
  bins: Float32Array<ArrayBuffer>;
  /** Each band's power, averaged over the last frames. */
  power: Float32Array;
  /** What the visualizer is handed: the same array at every frame. */
  bands: number[];
  level: number;
  /** When the last frame was read, `null` before the first. */
  readAt: number | null;
}

let tap: Tap | null = null;
/** Elements that have no sound to read, or refuse to let it be read. */
const unreadable = new WeakSet<HTMLMediaElement>();

function stopAll(tracks: MediaStreamTrack[]): void {
  for (const track of tracks) track.stop();
}

function open(element: CapturableElement): Tap | null {
  let stream: MediaStream | undefined;
  let context: AudioContext | null = null;
  try {
    stream = element.captureStream?.();
    // The picture is copied too, frame by frame, for as long as its track
    // lives.
    stopAll(stream?.getVideoTracks() ?? []);
    if (!stream || stream.getAudioTracks().length === 0) {
      unreadable.add(element);
      return null;
    }
    // No output device: this context only measures. `sinkId` is missing
    // from TypeScript's options; a webview that does not know it ignores it
    // and opens a silent output instead.
    const options: AudioContextOptions & { sinkId: { type: "none" } } = {
      sinkId: { type: "none" },
    };
    context = new AudioContext(options);
    void context.resume().catch(() => undefined);
    const analyser = context.createAnalyser();
    analyser.fftSize = FFT_SIZE;
    analyser.smoothingTimeConstant = 0;
    const source = context.createMediaStreamSource(stream);
    source.connect(analyser);
    return {
      element,
      context,
      stream,
      source,
      analyser,
      bins: new Float32Array(analyser.frequencyBinCount),
      power: new Float32Array(BAND_COUNT),
      bands: new Array<number>(BAND_COUNT).fill(0),
      level: MIN_LEVEL,
      readAt: null,
    };
  } catch (err) {
    console.warn("[clipSpectrum] this clip's sound cannot be read", err);
    stopAll(stream?.getTracks() ?? []);
    void context?.close().catch(() => undefined);
    unreadable.add(element);
    return null;
  }
}

/** Let go of the clip's sound: no visualizer shows it, or no clip is open. */
export function releaseClipSpectrum(): void {
  if (!tap) return;
  const { source, stream, context } = tap;
  tap = null;
  source.disconnect();
  stopAll(stream.getTracks());
  void context.close().catch(() => undefined);
}

/** One bin's magnitude, on `spectrum.rs`'s scale. */
function magnitude(bins: Float32Array, bin: number): number {
  const db = bins[bin];
  return Number.isFinite(db) ? 10 ** (db / 20) * MAGNITUDE_SCALE : 0;
}

/** `band_magnitudes` for one band: the peak bin inside it, or the spectrum
 *  read at its centre when it is narrower than a bin. */
function bandMagnitude(bins: Float32Array, binHz: number, b: number): number {
  const span = MAX_HZ / MIN_HZ;
  const lo = (MIN_HZ * span ** (b / BAND_COUNT)) / binHz;
  const hi = (MIN_HZ * span ** ((b + 1) / BAND_COUNT)) / binHz;
  const last = bins.length - 1;
  if (hi - lo < 1) {
    const centre = Math.sqrt(lo * hi);
    const i = Math.min(Math.floor(centre), last);
    const t = centre - i;
    return (
      magnitude(bins, i) * (1 - t) + magnitude(bins, Math.min(i + 1, last)) * t
    );
  }
  let peak = 0;
  const end = Math.min(Math.floor(hi), last);
  for (let i = Math.ceil(lo); i <= end; i++) {
    const value = magnitude(bins, i);
    if (value > peak) peak = value;
  }
  return peak;
}

/** `soft_limit`: linear up to the knee, then approaching 1. */
function softLimit(x: number): number {
  if (x <= KNEE) return x;
  const over = (x - KNEE) / (1 - KNEE);
  return KNEE + ((1 - KNEE) * over) / (1 + over);
}

function read(from: Tap, now: number): number[] {
  const { analyser, context, bins, power, bands } = from;
  const first = from.readAt === null;
  const elapsed = first ? 0 : Math.min(1000, now - (from.readAt ?? now));
  from.readAt = now;
  analyser.getFloatFrequencyData(bins);

  const binHz = context.sampleRate / FFT_SIZE;
  const smoothing = 1 - Math.exp(-elapsed / BAND_SMOOTHING_MS);
  let peak = 0;
  for (let b = 0; b < BAND_COUNT; b++) {
    const next = bandMagnitude(bins, binHz, b) ** 2;
    power[b] = first ? next : power[b] + (next - power[b]) * smoothing;
    bands[b] = Math.sqrt(power[b]);
    if (bands[b] > peak) peak = bands[b];
  }

  const tau = peak > from.level ? LEVEL_ATTACK_MS : LEVEL_RELEASE_MS;
  const follow = 1 - Math.exp(-elapsed / tau);
  from.level = Math.max(MIN_LEVEL, from.level + (peak - from.level) * follow);

  const reference = from.level * HEADROOM;
  for (let b = 0; b < BAND_COUNT; b++) {
    const cut = Math.max(0, softLimit(bands[b] / reference) - FLOOR);
    bands[b] = Math.sqrt(cut / (1 - FLOOR));
  }
  return bands;
}

/**
 * The spectrum of what the open clip is playing at `now`: its bands, in an
 * array reused from one call to the next; `undefined` while the clip is
 * paused, loading or seeking, when the shape holds as it does for a track;
 * `null` when this clip's sound cannot be read.
 */
export function takeClipFrame(now: number): number[] | null | undefined {
  if (clipState().failed || !canCaptureClip()) {
    releaseClipSpectrum();
    return null;
  }
  const element = clipElement();
  // Between two surfaces, or before the first has shown it.
  if (!element) return undefined;
  // Another clip took over: the previous one's sound is let go now, not once
  // this one can be read.
  if (tap && tap.element !== element) releaseClipSpectrum();
  if (unreadable.has(element)) return null;
  if (
    element.paused ||
    element.seeking ||
    element.readyState < HTMLMediaElement.HAVE_FUTURE_DATA
  ) {
    // The frame after a seek owes nothing to the one before it, as in
    // `spectrum.rs`; the level is kept there too.
    if (tap && element.seeking) tap.readAt = null;
    return undefined;
  }
  tap ??= open(element);
  return tap && read(tap, now);
}
