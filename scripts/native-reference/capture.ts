// Records the reference the GPUI port (`crates/native`) is held against:
// the Tauri build's Studio skin, state by state, as a PNG of the viewport
// and the layout tree under it with every element's box and computed style
// (`dom-dump.js`).
//
// The app runs through `launch.ts`: the bench's fixture library, a data
// tree of its own, English labels. Its window is pinned before every
// capture to what `tauri.conf.json` declares (1440 × 900, zoom 100 %),
// whatever was done to it since — by a later launch, or by a hand on the
// desktop.
//
//   bun scripts/native-reference/capture.ts [--bin <path>] [--sandbox <dir>]
//        [--library <dir>] [--out <dir>] [--port 9223] [--only home,albums] [--extras]
//
// `--out` holds `shots/<name>.png` and `layout/<name>.json`; without it the
// run goes to `~/.wf-native/reference/<stamp>`.
import { mkdirSync, writeFileSync } from "node:fs";
import { isAbsolute, join, resolve } from "node:path";
import { Inspector } from "../bench/webkitgtk/inspector";
import { arg, connect, equip, equipLayout, launch, stop } from "./launch";

const HOME = process.env.HOME!;

const LIBRARY = arg("library", join(HOME, ".wf-bench", "library"));
const OUT = resolve(
  arg(
    "out",
    join(
      HOME,
      ".wf-native",
      "reference",
      new Date()
        .toISOString()
        .replace(/[-:]/g, "")
        .replace(/\.\d+Z$/, ""),
    ),
  ),
);
if (!isAbsolute(OUT)) throw new Error(`--out: not a path: ${OUT}`);
const ONLY = arg("only", "").split(",").filter(Boolean);

// However the run ends, an error included, the app does not stay open on
// the desktop.
process.on("exit", stop);
mkdirSync(join(OUT, "shots"), { recursive: true });
mkdirSync(join(OUT, "layout"), { recursive: true });

/** Every image in the page decoded, so a capture holds no blank cover. A
 *  lazy image off screen never loads, so the wait is bounded. */
async function settled(page: Inspector) {
  await page.run(
    `(async () => { const wait = (ms) => new Promise((r) => setTimeout(r, ms));
      await wait(700);
      await Promise.race([
        Promise.all([...document.images].map((i) => i.complete ? 0 :
          new Promise((r) => { i.onload = i.onerror = r; }))),
        wait(4000),
      ]);
      await wait(700); return 1; })()`,
  );
}

/** First run in a sandbox: offline, no onboarding, English, the fixture
 *  library scanned and analysed. Returns whether it reloaded the page. */
async function setUp(page: Inspector): Promise<boolean> {
  const libs = await page.run("window.__wfb.invoke('list_libraries')");
  if (libs.length > 0) {
    if (
      (await page.value("localStorage.getItem('waveflow-language')")) === "en"
    )
      return false;
    await page.value(
      "localStorage.setItem('waveflow-language', 'en'); location.reload(); 0",
    );
    return true;
  }
  await page.run("window.__wfb.invoke('set_offline_mode', { enabled: true })");
  await page.run(
    "window.__wfb.invoke('set_profile_setting', { key: 'onboarding.dismissed', value: 'true', valueType: 'bool', expectedProfileId: null })",
  );
  const lib = await page.run(
    "window.__wfb.invoke('create_library', { input: { name: 'Bench' } })",
  );
  const folderId = await page.run(
    `window.__wfb.invoke('add_folder_to_library', { libraryId: ${lib.id}, path: ${JSON.stringify(LIBRARY)} })`,
  );
  const scan = await page.run(
    `window.__wfb.invoke('scan_folder', { folderId: ${folderId}, deep: false })`,
    900_000,
  );
  console.log("scanned", JSON.stringify(scan));
  await page.value(
    "localStorage.setItem('waveflow-language', 'en'); location.reload(); 0",
  );
  return true;
}

/** Tempo and loudness, Mood Radio's inputs: a new library is not
 *  analysed on its own, and nothing else here should run under a capture. */
async function analyse(page: Inspector) {
  const c = await page.run("window.__wfb.invoke('mood_radio_counts')");
  if (c.analysed_tracks >= c.total_tracks) return;
  const t = Date.now();
  await page.run("window.__wfb.invoke('analyze_library')", 30 * 60_000);
  console.log(`analysed in ${((Date.now() - t) / 1000).toFixed(0)} s`);
}

interface Shot {
  name: string;
  /** JavaScript run in the page before the capture. */
  steps: string[];
}

const NAV = (label: string) => `window.__wfb.nav(${JSON.stringify(label)})`;
const PANEL = (label: string) =>
  `window.__wfd.click('footer button[aria-label=${JSON.stringify(label)}]')`;
const DARK = `window.__wfd.findContext('setThemeId').setThemeId('default-dark')`;
const LIGHT = `window.__wfd.findContext('setThemeId').setThemeId('default')`;
const PLAY = (ids: number[]) =>
  `window.__wfb.play(${JSON.stringify(ids.slice(0, 40))})`;
const STOP = `window.__wfb.invoke('player_stop')`;
const TO = (view: string) => NAV(view[0].toUpperCase() + view.slice(1));

/** The window as `tauri.conf.json` declares it, centred on a 1920 × 1080
 *  screen: not maximized, 1440 × 900 logical, the page at zoom 100 %. */
const PIN = `(async () => {
  const inv = (c, a) => window.__TAURI_INTERNALS__.invoke(c, a);
  const label = 'main';
  await inv('plugin:window|unmaximize', { label });
  await inv('plugin:window|set_size', { label, value: { Logical: { width: 1440, height: 900 } } });
  await inv('plugin:window|set_position', { label, value: { Logical: { x: 240, y: 60 } } });
  await inv('plugin:webview|set_webview_zoom', { label, value: 1.0 });
  await new Promise((r) => setTimeout(r, 600));
  return [innerWidth, innerHeight, devicePixelRatio];
})()`;

const IDLE: Shot[] = [
  { name: "idle-home", steps: [NAV("Home")] },
  { name: "idle-albums", steps: [NAV("Albums")] },
];

const PLAYING: Shot[] = [
  { name: "home", steps: [NAV("Home")] },
  {
    name: "home-scroll",
    steps: ["document.querySelector('main').scrollTo(0, 700)"],
  },
  { name: "albums", steps: [NAV("Albums")] },
  { name: "tracks", steps: [NAV("Tracks")] },
  { name: "artists", steps: [NAV("Artists")] },
  { name: "genres", steps: [NAV("Genres")] },
  { name: "years", steps: [NAV("Years")] },
  { name: "folders", steps: [NAV("Folders")] },
  {
    name: "liked",
    steps: [`document.querySelector('[data-sidebar-row="pinned"]').click()`],
  },
  {
    name: "album",
    steps: [NAV("Albums"), "window.__wfd.click('[data-artwork-hit-target]')"],
  },
];

const PANELS: Shot[] = [
  { name: "albums-queue", steps: [NAV("Albums"), PANEL("Queue")] },
  {
    name: "home-lyrics",
    steps: [PANEL("Queue"), NAV("Home"), PANEL("Lyrics")],
  },
];

const EXTRAS = process.argv.includes("--extras");
const EXTRA_STATES: Shot[] = [
  { name: "web-radio", steps: [NAV("Web Radio")] },
  { name: "release-radar", steps: [NAV("Release Radar")] },
  { name: "extensions", steps: [NAV("Extensions")] },
  {
    name: "settings",
    steps: [
      NAV("Home"),
      `window.__wfd.click('[data-topbar-profile]')`,
      `[...document.querySelectorAll('button')].find(b => b.textContent.trim() === 'Settings').click()`,
    ],
  },
  {
    name: "immersive",
    steps: [NAV("Home"), `window.__wfd.click('[data-tour="immersive"]')`],
  },
  {
    name: "immersive-queue",
    steps: [
      `[...document.querySelectorAll('[data-immersive] button[role=tab]')].find(b => /queue/i.test(b.textContent || b.ariaLabel)).click()`,
    ],
  },
];

async function capture(page: Inspector, shot: Shot, mini = false) {
  const expected = mini ? [280, 380] : [1440, 900];
  const pin = mini
    ? PIN.replace("'main'", "'mini'")
        .replace("1440", "280")
        .replace("900", "380")
    : PIN;
  for (const step of shot.steps) await page.run(String(step));
  const size = await page.run(pin);
  if (size[0] !== expected[0] || size[1] !== expected[1] || size[2] !== 1)
    throw new Error(`window is ${size.join("×")}, not ${expected.join("×")}@1`);
  await settled(page);
  await page.value("window.__wfd.noHover()");
  const png = await page.screenshot();
  writeFileSync(join(OUT, "shots", `${shot.name}.png`), png);
  const tree = await page.value("window.__wfd.tree()");
  writeFileSync(join(OUT, "layout", `${shot.name}.json`), tree);
  const meta = JSON.parse(tree).meta;
  console.log(
    shot.name,
    JSON.stringify({ ...meta, nodes: (tree.match(/"tag"/g) || []).length }),
  );
}

function take(shots: Shot[]): Shot[] {
  return ONLY.length ? shots.filter((s) => ONLY.includes(s.name)) : shots;
}

// ── Run ──────────────────────────────────────────────────────────────
const t0 = Date.now();
launch();
let page = await connect();
await equip(page);
if (await setUp(page)) {
  await Bun.sleep(2500);
  page.close();
  page = await connect();
  await equip(page);
}
await analyse(page);
await page.run(`window.__wfb.setSkin('studio')`);
await page.run(DARK);
await page.run(STOP);
// The reference is the full sidebar, whatever the sandbox was left in.
await page.value("localStorage.setItem('waveflow.sidebar.mode', 'full'); 0");

if (ONLY.length === 1 && ONLY[0] === "playlist") {
  const title = "Studio Sessions";
  const ids: number[] = await page.run("window.__wfb.trackIds(40)");
  await page.run(`(async () => {
    const invoke = window.__wfb.invoke;
    const name = ${JSON.stringify(title)};
    const fixture = (await invoke('list_playlists')).find((playlist) => playlist.name === name);
    if (!fixture) {
      const playlist = await invoke('create_playlist', { input: {
        name, description: 'A selection from the Studio fixture.',
        color_id: 'violet', color_mode: 'auto', icon_id: 'music'
      } });
      await invoke('add_tracks_to_playlist', { playlistId: playlist.id, trackIds: ${JSON.stringify(ids.slice(0, 8))} });
    }
    return true;
  })()`);
  await page.value("location.reload(); 0");
  await Bun.sleep(2500);
  page.close();
  page = await connect();
  await equip(page);
  await page.run(DARK);
  await page.run(PLAY(ids));
  await capture(page, { name: "playlist", steps: [NAV(title)] });
} else if (EXTRAS) {
  const ids: number[] = await page.run("window.__wfb.trackIds(40)");
  await page.run(PLAY(ids));
  // Always walk the short sequence. Some of the captures share state.
  for (const shot of EXTRA_STATES) {
    if (take([shot]).length) {
      await capture(page, shot);
    } else {
      for (const step of shot.steps) await page.run(step);
      await settled(page);
    }
  }
  if (take([{ name: "mini-player", steps: [] }]).length) {
    await page.run(
      `window.__wfd.click('[data-immersive] button[aria-label="Close"]')`,
    );
    await page.run(`window.__wfd.click('[data-tour="miniPlayer"]')`);
    const mini = await connect("mini");
    await equipLayout(mini);
    await capture(mini, { name: "mini-player", steps: [] }, true);
    mini.close();
  }
} else {
  for (const shot of take(IDLE)) await capture(page, shot);

  const ids: number[] = await page.run("window.__wfb.trackIds(40)");
  await page.run(PLAY(ids));
  for (const shot of take(PLAYING)) await capture(page, shot);
  await page.run(PLAY(ids));
  for (const shot of take(PANELS)) await capture(page, shot);

  await page.run(LIGHT);
  await page.run(PLAY(ids));
  for (const view of ["home", "albums", "tracks"]) {
    if (!take([{ name: `light-${view}`, steps: [] }]).length) continue;
    await capture(page, { name: `light-${view}`, steps: [TO(view)] });
  }
}

await page.run(STOP).catch(() => {});
console.log(`done in ${((Date.now() - t0) / 1000).toFixed(0)} s → ${OUT}`);
page.close();
