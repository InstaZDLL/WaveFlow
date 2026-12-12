// The reference app under test: started, reached through WebKit's remote
// inspector, given its helpers, stopped. Shared by `capture.ts` (the
// recordings) and `eval.ts` (a question asked of the running page).
//
// What the launcher (`run-app.sh`) is given comes from the command line,
// so each piece is checked before any process is started from it: an
// existing file, an absolute directory, one of the two renderers it knows,
// a port number. Nothing else reaches it.
import { existsSync, mkdirSync, statSync } from "node:fs";
import { dirname, isAbsolute, join, resolve } from "node:path";
import { Inspector } from "../bench/webkitgtk/inspector";

const HERE = dirname(new URL(import.meta.url).pathname);
const REPO = join(HERE, "..", "..");
const HOME = process.env.HOME!;
const RUN_APP = join(HERE, "..", "bench", "webkitgtk", "run-app.sh");

export function arg(name: string, fallback: string): string {
  const i = process.argv.indexOf(`--${name}`);
  return i >= 0 && process.argv[i + 1] ? process.argv[i + 1] : fallback;
}

function existingFile(value: string, flag: string): string {
  const path = resolve(value);
  if (!isAbsolute(path) || !statSync(path).isFile())
    throw new Error(`--${flag}: not a file: ${value}`);
  return path;
}
function absoluteDir(value: string, flag: string): string {
  const path = resolve(value);
  if (!isAbsolute(path)) throw new Error(`--${flag}: not a path: ${value}`);
  return path;
}
function renderer(value: string): "gpu" | "software" {
  if (value !== "gpu" && value !== "software")
    throw new Error(`--renderer: gpu or software, not ${value}`);
  return value;
}
function port(value: string): number {
  const port = Number(value);
  if (!/^\d{1,5}$/.test(value) || port < 1024 || port > 65535)
    throw new Error(`--port: not a TCP port: ${value}`);
  return port;
}

const BIN = existingFile(
  arg("bin", join(REPO, "src-tauri", "target", "release", "waveflow")),
  "bin",
);
const SANDBOX = absoluteDir(
  arg("sandbox", join(HOME, ".wf-native", "sandbox")),
  "sandbox",
);
const RENDERER = renderer(arg("renderer", "gpu"));
const PORT = port(arg("port", "9223"));

/** Start the app through the bench's launcher, in its own data tree. */
export function launch(): void {
  mkdirSync(SANDBOX, { recursive: true });
  const run = Bun.spawnSync(
    ["bash", RUN_APP, BIN, SANDBOX, RENDERER, String(PORT)],
    { stdout: "pipe", stderr: "pipe" },
  );
  if (run.exitCode !== 0)
    throw new Error(`run-app.sh: ${run.stderr.toString()}`);
}

/** Stop it, however the run ends. */
export function stop(): void {
  Bun.spawnSync(["bash", RUN_APP, "stop"]);
}

/** The main window's page, once its document has its footer. */
export async function connect(
  target: "main" | "mini" = "main",
): Promise<Inspector> {
  for (let i = 0; i < 60; i++) {
    try {
      const page = new Inspector();
      await page.connect(
        await Inspector.socketFor(`127.0.0.1:${PORT}`, undefined, target),
      );
      return page;
    } catch {
      await Bun.sleep(500);
    }
  }
  throw new Error("no inspector");
}

/** The helpers both files install (`page.js`, `dom-dump.js`). */
export async function equip(page: Inspector): Promise<void> {
  for (let i = 0; i < 100; i++) {
    if (await page.value("!!document.querySelector('footer')")) break;
    await Bun.sleep(300);
  }
  await page.value(
    await Bun.file(join(HERE, "..", "bench", "webkitgtk", "page.js")).text(),
  );
  await equipLayout(page);
}

export async function equipLayout(page: Inspector): Promise<void> {
  await page.value(await Bun.file(join(HERE, "dom-dump.js")).text());
}

/** The fixture library the sandbox was scanned from, if there is one. */
export const libraryPath = (): string | null => {
  const path = join(HOME, ".wf-bench", "library");
  return existsSync(path) ? path : null;
};
