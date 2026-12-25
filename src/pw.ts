// Low-level browser backend.
//
// DESIGN CHOICE: we WRAP Microsoft's official `@playwright/cli` (binary
// `playwright-cli`) rather than embedding Playwright directly. It is built for
// coding agents and exposes exactly the primitives we need — a persistent NAMED
// session (`-s=<name>`), coord mouse / type / press / screenshot / eval — over a
// background browser it keeps alive across separate CLI invocations. Shelling out
// to it reuses that live, authenticated RustDesk-web tab with no embedded state of
// our own. The whole backend is isolated here so a future native driver can offer
// the same surface.
//
// SESSION: every command carries `-s=<name>` (see src/session.ts) so repeated `rds`
// invocations share one browser instance instead of spawning a fresh one each time.
//
// The @playwright/cli subcommands we use:
//   eval "<js>"                      -> run JS in the page, prints the result
//   screenshot --hires --filename=<abs> -> save PNG (device px via --hires)
//   mousemove <x> <y> / mousedown / mouseup / mousewheel <dx> <dy>
//   type "<text>" / press <Key> / keydown <Key> / keyup <Key>
//   run-code "<async page => …>"     -> several of the mouse/key steps in one process
//   goto <url> / open <url>          -> NAVIGATES (only connect may call these)
//
// COORDINATE INVARIANT: playwright mouse.* uses CSS px; `screenshot --hires` outputs
// device px (= CSS px * devicePixelRatio). On retina Macs DPR=2, so they differ. We
// make SCREENSHOT PX the one canonical space (what OCR sees and what click-xy
// accepts) and convert to CSS px in exactly ONE place: pointer(). Never mix
// them. (Passing --hires keeps this identical to the previous device-px behavior.)

import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";

import { resolveSessionName } from "./session";

// Read at call time (not module load) so tests can stub via RDS_PW_BIN. The value
// is whitespace-split so it may carry leading args, e.g. RDS_PW_BIN="bunx @playwright/cli".
function pwCmd(): { cmd: string; prefix: string[] } {
  const raw = process.env.RDS_PW_BIN?.trim();
  if (raw) {
    if (Bun.which(raw)) return { cmd: raw, prefix: [] };
    const parts = raw.split(/\s+/);
    return { cmd: parts[0], prefix: parts.slice(1) };
  }

  const installed = Bun.which("playwright-cli");
  // Windows npm can expose only a batch shim, which spawnSync cannot run directly.
  if (installed && !(process.platform === "win32" && /\.(cmd|bat|ps1)$/i.test(installed))) {
    return { cmd: installed, prefix: [] };
  }
  const bunx = Bun.which("bunx");
  if (bunx) return { cmd: bunx, prefix: ["@playwright/cli"] };
  const bun = Bun.which("bun");
  if (bun) return { cmd: bun, prefix: ["x", "@playwright/cli"] };
  return { cmd: "playwright-cli", prefix: [] };
}

// We run the backend from a stable cwd and hand screenshots an absolute --filename,
// so downloads land in <sessionDir>/rds-shot.png regardless of the caller's cwd.
function sessionDir(): string {
  const d = process.env.RDS_SESSION_DIR || join(tmpdir(), "rustdesk-skill");
  if (!existsSync(d)) mkdirSync(d, { recursive: true });
  return d;
}

export interface PwResult {
  status: number;
  stdout: string;
  stderr: string;
}

/** Thrown when the `playwright-cli` (@playwright/cli) binary is not available. */
export class PwNotFoundError extends Error {}

/**
 * Run a raw @playwright/cli command, scoped to the resolved session. Throws on
 * non-zero unless opts.allowFail.
 */
export function pw(args: string[], opts: { allowFail?: boolean; sensitive?: boolean } = {}): PwResult {
  const { cmd, prefix } = pwCmd();
  const session = resolveSessionName();
  const full = [...prefix, `-s=${session}`, ...args];
  const res = spawnSync(cmd, full, {
    cwd: sessionDir(),
    encoding: "utf8",
    env: process.env,
  });
  // ENOENT = the binary itself is missing. Fail with an actionable message
  // (the browser backend is @playwright/cli-only) instead of a raw stack trace.
  if ((res.error as NodeJS.ErrnoException | undefined)?.code === "ENOENT") {
    throw new PwNotFoundError(
      `'${cmd}' not found on PATH — install @playwright/cli (\`bun add -g @playwright/cli\`), ` +
        `run it via \`RDS_PW_BIN="bunx @playwright/cli"\`, or set RDS_PW_BIN to its path. ` +
        `First launch may download a browser; set RDS_PW_BROWSER=chrome to use system Chrome instead.`,
    );
  }
  const out: PwResult = {
    status: res.status ?? (res.error ? 1 : 0),
    stdout: res.stdout ?? "",
    stderr: res.stderr ?? "",
  };
  if (!opts.allowFail && out.status !== 0) {
    if (opts.sensitive) {
      throw new Error(`playwright-cli ${args[0]} failed while entering the password (exit ${out.status})`);
    }
    throw new Error(
      `playwright-cli ${args[0]} failed (exit ${out.status}): ${out.stderr || out.stdout || res.error?.message || "unknown error"}`,
    );
  }
  return out;
}

/** Read big-endian uint32 PNG width/height from the IHDR chunk (dependency-free). */
export function pngSize(buf: Buffer): { width: number; height: number } {
  // PNG signature (8) + length (4) + "IHDR" (4) → width at offset 16, height at 20.
  if (buf.length < 24) throw new Error("not a valid PNG (too short)");
  return { width: buf.readUInt32BE(16), height: buf.readUInt32BE(20) };
}

/**
 * Take a screenshot of the current tab (NO navigation) and return the PNG bytes
 * plus its pixel dimensions (screenshot-px space). --hires => device px.
 */
export function screenshotPng(): { buf: Buffer; width: number; height: number } {
  const abs = join(sessionDir(), "rds-shot.png");
  pw(["screenshot", "--hires", `--filename=${abs}`]);
  // Be tolerant about where the file landed: honor the absolute path first, then a
  // couple of likely fallbacks in case the CLI writes basename-relative.
  const candidates = [abs, join(process.cwd(), "rds-shot.png"), join(sessionDir(), "rds-shot.png")];
  const p = candidates.find((c) => existsSync(c));
  if (!p) throw new Error(`screenshot not found (looked in: ${candidates.join(", ")})`);
  const buf = readFileSync(p);
  const { width, height } = pngSize(buf);
  return { buf, width, height };
}

/**
 * @playwright/cli's `eval` does not print the bare value — it wraps it in a report:
 *   ### Result
 *   <value: a JSON string, number, or pretty-printed JSON object>
 *   ### Ran Playwright code
 *   ```js ... ```
 * Extract just the value block (between "### Result" and the next "###"/code fence).
 * Falls back to the trimmed whole output if the header is absent. Pure & testable.
 */
export function parseEvalResult(stdout: string): string {
  const lines = stdout.split(/\r?\n/);
  const start = lines.findIndex((l) => l.trim() === "### Result");
  if (start < 0) return stdout.trim();
  const out: string[] = [];
  for (let j = start + 1; j < lines.length; j++) {
    const l = lines[j];
    if (l.startsWith("### ") || l.startsWith("```")) break;
    out.push(l);
  }
  return out.join("\n").trim();
}

/** Evaluate JS in the page and return the result value (unwrapped from the report). */
export function evalJs(js: string): string {
  return parseEvalResult(pw(["eval", js]).stdout);
}

/** Current CSS viewport width/height (cached per process). */
let _viewport: { w: number; h: number } | undefined;
export function viewport(): { w: number; h: number } {
  if (_viewport) return _viewport;
  const raw = evalJs("() => ({ w: window.innerWidth, h: window.innerHeight })");
  try {
    const o = JSON.parse(raw);
    if (o && o.w && o.h) return (_viewport = { w: o.w, h: o.h });
  } catch {
    /* fall through */
  }
  // Fallback: assume DPR=1 by deferring scale to screenshot px (handled by caller).
  return (_viewport = { w: 0, h: 0 });
}

/**
 * Convert a point in SCREENSHOT px to CSS px. Pure & unit-tested.
 *   cssX = sx * viewportW / pngW   (scale = viewportW / pngW = 1/DPR)
 * If viewport is unknown (0) we assume px==css (DPR=1).
 */
export function screenshotToCss(
  sx: number,
  sy: number,
  pngW: number,
  pngH: number,
  vpW: number,
  vpH: number,
): { x: number; y: number } {
  const scaleX = vpW > 0 && pngW > 0 ? vpW / pngW : 1;
  const scaleY = vpH > 0 && pngH > 0 ? vpH / pngH : 1;
  return { x: Math.round(sx * scaleX), y: Math.round(sy * scaleY) };
}

/**
 * Pause between the parts of a batched gesture: pointer there / button down /
 * button up, modifiers down / key / modifiers up. Sent back to back, a remote app
 * may miss them; one process per step used to leave far longer gaps by itself.
 */
const HOLD_MS = 50;

/**
 * The run-code source of a move (and click) at a SCREENSHOT-px coordinate. A --hires
 * screenshot is CSS px * devicePixelRatio, so no screenshot is needed to convert.
 * The button is released even if the hold fails. Pure & unit-tested.
 */
export function pointerCode(sx: number, sy: number, click: boolean): string {
  // String(), not JSON.stringify: NaN must not become 0. And it must not reach
  // mouse.move, which takes the next position from the last: every later move would fail.
  const move =
    `const d = await page.evaluate(() => window.devicePixelRatio) || 1; ` +
    `const x = Math.round(${String(sx)} / d), y = Math.round(${String(sy)} / d); ` +
    `if (!Number.isFinite(x) || !Number.isFinite(y)) throw new Error('not a coordinate: ' + x + ', ' + y); ` +
    `await page.mouse.move(x, y);`;
  if (!click) return `async page => { ${move} }`;
  return (
    `async page => { ${move} await page.waitForTimeout(${HOLD_MS}); ` +
    `try { await page.mouse.down(); await page.waitForTimeout(${HOLD_MS}); } finally { await page.mouse.up(); } }`
  );
}

/**
 * The run-code source of a key pressed with modifiers. Every modifier that went down
 * goes up again, whatever fails in between. Pure & unit-tested.
 */
export function chordCode(key: string, mods: string[]): string {
  return (
    `async page => { const held = []; let failed; ` +
    `try { for (const m of ${JSON.stringify(mods)}) { held.unshift(m); await page.keyboard.down(m); } ` +
    `await page.waitForTimeout(${HOLD_MS}); await page.keyboard.press(${JSON.stringify(key)}); await page.waitForTimeout(${HOLD_MS}); } ` +
    `finally { for (const m of held) await page.keyboard.up(m).catch(e => { failed = failed || e; }); } ` +
    `if (failed) throw failed; }`
  );
}

/** Set once playwright-cli has said it has no run-code (one older than that command). */
let noRunCode = false;

/**
 * Run a batched gesture in one playwright-cli process. False only if playwright-cli
 * does not know the command, so nothing was done and the caller takes the single
 * steps. Any other failure throws: the gesture may have acted, never repeat it.
 */
function runCode(code: string): boolean {
  if (noRunCode) return false;
  try {
    pw(["run-code", code]);
    return true;
  } catch (e) {
    if (!(e instanceof Error) || !/(\): |\n)Unknown command: run-code/.test(e.message)) throw e;
    noRunCode = true;
    return false;
  }
}

/** Move to (and click at) a SCREENSHOT-px coordinate (converts to CSS px internally). */
function pointer(sx: number, sy: number, click: boolean): void {
  if (runCode(pointerCode(sx, sy, click))) return;
  const { width, height } = screenshotPng();
  const vp = viewport();
  const { x, y } = screenshotToCss(sx, sy, width, height, vp.w || width, vp.h || height);
  pw(["mousemove", String(x), String(y)]);
  if (!click) return;
  pw(["mousedown"]);
  pw(["mouseup"]);
}

/** Move the pointer to a SCREENSHOT-px coordinate. */
export function moveScreenshotPx(sx: number, sy: number): void {
  pointer(sx, sy, false);
}

/** Click at a SCREENSHOT-px coordinate. */
export function clickScreenshotPx(sx: number, sy: number): void {
  pointer(sx, sy, true);
}

/** Scroll by dy CSS px at the current pointer position. */
export function scroll(dy: number): void {
  pw(["mousewheel", "0", String(dy)]);
}

/** Type text into the focused field (no shift-mangling protection here — caller decides). */
export function typeText(text: string, opts: { sensitive?: boolean } = {}): void {
  pw(["type", text], opts);
}

/** Press a single key chord, e.g. "Enter" or "ctrl+c". */
export function pressKey(chord: string): void {
  const { key, mods } = parseKeyChord(chord);
  // With one modifier the three short steps take less time than run-code, which
  // waits half a second for the page to settle.
  if (mods.length > 1 && runCode(chordCode(key, mods))) return;
  for (const m of mods) pw(["keydown", m]);
  pw(["press", key]);
  for (const m of mods.slice().reverse()) pw(["keyup", m]);
}

/** Send Ctrl+V (paste on the Windows remote — NOT Cmd+V). */
export function pasteCtrlV(): void {
  pw(["keydown", "Control"]);
  pw(["press", "v"]);
  pw(["keyup", "Control"]);
}

const MOD_MAP: Record<string, string> = {
  ctrl: "Control",
  control: "Control",
  alt: "Alt",
  option: "Alt",
  shift: "Shift",
  meta: "Meta",
  cmd: "Meta",
  win: "Meta",
};

/**
 * Parse "ctrl+c" / "alt+Tab" / "Enter" into {key, mods}. Modifiers are the
 * leading tokens; the final token is the key. Pure & unit-tested.
 */
export function parseKeyChord(chord: string): { key: string; mods: string[] } {
  const parts = chord.split("+").map((s) => s.trim()).filter(Boolean);
  if (parts.length === 0) throw new Error(`empty key chord: ${chord}`);
  const key = parts[parts.length - 1];
  const mods = parts.slice(0, -1).map((m) => {
    const mapped = MOD_MAP[m.toLowerCase()];
    if (!mapped) throw new Error(`unknown modifier: ${m}`);
    return mapped;
  });
  return { key: normalizeKeyName(key), mods };
}

/** Map a few friendly key names to playwright key names. */
export function normalizeKeyName(key: string): string {
  const map: Record<string, string> = {
    enter: "Enter",
    esc: "Escape",
    escape: "Escape",
    tab: "Tab",
    backspace: "Backspace",
    delete: "Delete",
    space: "Space",
    up: "ArrowUp",
    down: "ArrowDown",
    left: "ArrowLeft",
    right: "ArrowRight",
    backquote: "Backquote",
  };
  return map[key.toLowerCase()] || key;
}

export { sessionDir };
