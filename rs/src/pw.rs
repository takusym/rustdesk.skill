//! src/pw.ts and src/browser.ts: every step is one `playwright-cli
//! -s=<session> <args>`, started in the session directory.
//!
//! The steps that only look (`screenshot`, `eval`) leave the invocation
//! free to go back to the JavaScript, which then takes them again; any other
//! step acts on the page, and `Run::commit` comes as soon as it has started.
//! From then on every step's outcome is reported as the TypeScript reports
//! it: a program past bun's buffer, one that cannot be started, a viewport
//! of any shape.

use std::fs;
use std::io::ErrorKind;

use crate::js;
use crate::json::{self, Json};
use crate::jsv::{self, Coerce};
use crate::proc::{self, Found, NotStarted};
use crate::run::{Run, Stop, R};
use crate::session;

pub const RUSTDESK_WEB_URL: &str = "https://rustdesk.com/web/";

/// `HOLD_MS`: the pause between the parts of a batched gesture.
const HOLD_MS: u32 = 50;

pub struct PwResult {
    pub status: i32,
    pub stdout: String,
}

/// `pwCmd()`: explicit override, PATH install, then Bun's package runner.
fn pw_cmd(run: &Run) -> R<(String, Vec<String>)> {
    if let Some(raw) = run.machine.var("RDS_PW_BIN") {
        let raw = js::trim(&raw);
        if !raw.is_empty() {
            if matches!(proc::find(run.machine, raw), Ok(Found::Program(_))) {
                return Ok((raw.into(), Vec::new()));
            }
            let mut parts = raw.split(js::is_space).filter(|part| !part.is_empty()).map(String::from);
            let cmd = parts.next().unwrap_or_default();
            return Ok((cmd, parts.collect()));
        }
    }
    if matches!(proc::find(run.machine, "playwright-cli")?, Found::Program(_)) {
        return Ok(("playwright-cli".into(), Vec::new()));
    }
    if matches!(proc::find(run.machine, "bunx")?, Found::Program(_)) {
        return Ok(("bunx".into(), vec!["@playwright/cli".into()]));
    }
    if matches!(proc::find(run.machine, "bun")?, Found::Program(_)) {
        return Ok(("bun".into(), vec!["x".into(), "@playwright/cli".into()]));
    }
    Ok(("playwright-cli".into(), Vec::new()))
}

/// `sessionDir()`: RDS_SESSION_DIR, else <tmpdir>/rustdesk-skill, made when
/// it is not there.
pub fn session_dir(run: &mut Run) -> R<String> {
    let dir = match run.machine.var("RDS_SESSION_DIR").filter(|dir| !dir.is_empty()) {
        // Used as it is written: only a plain absolute path is taken.
        Some(dir) if dir.starts_with('/') && !dir.split('/').any(|part| part == "..") => dir,
        Some(_) => return Err(Stop::HandBack),
        None => js::join(&[&run.machine.tmpdir(), "rustdesk-skill"]),
    };
    if !dir.starts_with('/') {
        return Err(Stop::HandBack);
    }
    match fs::metadata(&dir) {
        Ok(meta) if meta.is_dir() => {}
        // A file there: the step cannot start in it, as bun says in its words.
        Ok(_) => return Err(Stop::HandBack),
        Err(err) if err.kind() == ErrorKind::NotFound && fs::symlink_metadata(&dir).is_err() => {
            if fs::create_dir_all(&dir).is_err() {
                return Err(Stop::HandBack);
            }
        }
        Err(_) => return Err(Stop::HandBack),
    }
    Ok(dir)
}

/// Whether a step acts on the page.
fn acts(sub: &str) -> bool {
    !matches!(sub, "screenshot" | "eval")
}

/// `pw(args, { allowFail })`
pub fn pw(run: &mut Run, args: &[&str], allow_fail: bool) -> R<PwResult> {
    let (cmd, prefix) = pw_cmd(run)?;
    let session = session::resolve(run)?;
    let mut full = prefix;
    full.push(format!("-s={session}"));
    full.extend(args.iter().map(|arg| arg.to_string()));
    let dir = session_dir(run)?;
    let not_found = || {
        Stop::known(
            5,
            format!(
                "'{cmd}' not found on PATH — install @playwright/cli (`bun add -g @playwright/cli`), run it via `RDS_PW_BIN=\"bunx @playwright/cli\"`, or set RDS_PW_BIN to its path. First launch may download a browser; set RDS_PW_BROWSER=chrome to use system Chrome instead."
            ),
        )
    };
    let program = match proc::find(run.machine, &cmd)? {
        Found::Program(program) => program,
        Found::Missing => return Err(not_found()),
    };
    let started = match proc::start(run.machine, &program, &full, Some(&dir), None) {
        Ok(started) => started,
        // Nothing has happened yet: the JavaScript says it in bun's words.
        Err(_) if !run.is_live() => return Err(Stop::HandBack),
        Err(NotStarted::Missing) => return Err(not_found()),
        // No status, no output, and an error: `status` 1, its message.
        Err(NotStarted::Said(message)) if allow_fail => {
            let _ = message;
            return Ok(PwResult { status: 1, stdout: String::new() });
        }
        Err(NotStarted::Said(message)) => return Err(Stop::error(format!("playwright-cli {} failed (exit 1): {message}", args[0]))),
        Err(NotStarted::Other) => return Err(Stop::HandBack),
    };
    if acts(args[0]) {
        run.commit();
    }
    let output = started.finish().map_err(|_| Stop::HandBack)?;
    // A step that only looks is taken again by the JavaScript.
    if output.overflow && !run.is_live() {
        return Err(Stop::HandBack);
    }
    // `res.status ?? (res.error ? 1 : 0)`: a signal leaves no status, and
    // only bun's buffer running over is an error then.
    let status = output.status.unwrap_or(if output.overflow { 1 } else { 0 });
    if !allow_fail && status != 0 {
        let error = output.error_message(&cmd);
        let what = if !output.stderr.is_empty() {
            output.stderr.as_str()
        } else if !output.stdout.is_empty() {
            output.stdout.as_str()
        } else if let Some(error) = &error {
            error.as_str()
        } else {
            "unknown error"
        };
        return Err(Stop::error(format!("playwright-cli {} failed (exit {status}): {what}", args[0])));
    }
    Ok(PwResult { status, stdout: output.stdout })
}
/// `parseEvalResult(stdout)`
pub fn parse_eval_result(stdout: &str) -> String {
    let lines: Vec<&str> = stdout.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line)).collect();
    let Some(start) = lines.iter().position(|line| js::trim(line) == "### Result") else {
        return js::trim(stdout).to_string();
    };
    let mut out: Vec<&str> = Vec::new();
    for line in &lines[start + 1..] {
        if line.starts_with("### ") || line.starts_with("```") {
            break;
        }
        out.push(line);
    }
    js::trim(&out.join("\n")).to_string()
}

/// `evalJs(js)`
pub fn eval_js(run: &mut Run, script: &str) -> R<String> {
    Ok(parse_eval_result(&pw(run, &["eval", script], false)?.stdout))
}

pub struct Shot {
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// `screenshotPng()`
pub fn screenshot_png(run: &mut Run) -> R<Shot> {
    let abs = js::join(&[&session_dir(run)?, "rds-shot.png"]);
    pw(run, &["screenshot", "--hires", &format!("--filename={abs}")], false)?;
    let candidates = [abs, js::join(&[&run.machine.cwd, "rds-shot.png"]), js::join(&[&session_dir(run)?, "rds-shot.png"])];
    let Some(found) = candidates.iter().find(|path| fs::metadata(path).is_ok()) else {
        return Err(Stop::error(format!("screenshot not found (looked in: {})", candidates.join(", "))));
    };
    // A directory there, or one that cannot be read: bun says why in its
    // words, which are known for a directory.
    if !fs::metadata(found).is_ok_and(|meta| meta.is_file()) {
        if run.is_live() && fs::metadata(found).is_ok_and(|meta| meta.is_dir()) {
            return Err(Stop::error("EISDIR: illegal operation on a directory, read"));
        }
        return Err(Stop::HandBack);
    }
    let bytes = fs::read(found).map_err(|_| Stop::HandBack)?;
    if bytes.len() < 24 {
        return Err(Stop::error("not a valid PNG (too short)"));
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    Ok(Shot { bytes, width, height })
}

/// `viewport()`'s `{ w, h }`: what `o.w` and `o.h` were, or 0.
#[derive(Clone, Debug, PartialEq)]
pub struct Viewport {
    pub w: Json,
    pub h: Json,
}

/// `viewport()`, cached for the process. Before the first act a viewport
/// that is not plain numbers goes back; after it, it is taken as it is.
pub fn viewport(run: &mut Run) -> R<Viewport> {
    if let Some(cached) = &run.viewport {
        return Ok(cached.clone());
    }
    let raw = eval_js(run, "() => ({ w: window.innerWidth, h: window.innerHeight })")?;
    let unknown = Viewport { w: Json::Num(0.0), h: Json::Num(0.0) };
    let live = run.is_live();
    let parsed = if live { json::parse_js(&raw) } else { json::parse(&raw) };
    let size = match parsed {
        // `if (o && o.w && o.h)`: only an object has a `w`.
        Ok(object) => match (object.get("w"), object.get("h")) {
            (Some(w), Some(h)) if jsv::truthy(w) && jsv::truthy(h) => {
                if !live && !(matches!(w, Json::Num(_)) && matches!(h, Json::Num(_))) {
                    // A string, a list, …: taken again by the JavaScript.
                    return Err(Stop::HandBack);
                }
                Viewport { w: w.clone(), h: h.clone() }
            }
            _ => unknown,
        },
        // `JSON.parse` threw.
        Err(json::Parse::Invalid) => unknown,
        Err(json::Parse::Unsure) => return Err(Stop::HandBack),
    };
    run.viewport = Some(size.clone());
    Ok(size)
}

/// `Number(v)` where the TypeScript does arithmetic on it.
pub fn coerced(value: &Json) -> R<f64> {
    jsv::to_number(value).map_err(|why| match why {
        Coerce::NoDefault => Stop::error("No default value"),
        // Nested deeper than the binary keeps: not imitated.
        Coerce::Deep => Stop::HandBack,
    })
}

/// `screenshotToCss(sx, sy, pngW, pngH, vpW, vpH)` for numbers
/// (`pointer` does it for any viewport).
#[cfg(test)]
pub fn screenshot_to_css(sx: f64, sy: f64, png_w: f64, png_h: f64, vp_w: f64, vp_h: f64) -> (f64, f64) {
    let scale_x = if vp_w > 0.0 && png_w > 0.0 { vp_w / png_w } else { 1.0 };
    let scale_y = if vp_h > 0.0 && png_h > 0.0 { vp_h / png_h } else { 1.0 };
    (js::math_round(sx * scale_x), js::math_round(sy * scale_y))
}

/// `String(x)` of a coordinate. Before the first act, a number that is not
/// finite or that has 16 digits or more goes back, as it always did; after
/// it, every number is written as JavaScript writes it.
pub fn coordinate(run: &Run, x: f64) -> R<String> {
    if run.is_live() {
        return Ok(js::number_exact(x));
    }
    if !x.is_finite() || x.abs() >= 1e15 {
        return Err(Stop::HandBack);
    }
    js::number(x).ok_or(Stop::HandBack)
}

/// `pointerCode(sx, sy, click)`, of the coordinates as text
fn pointer_code(sx: &str, sy: &str, click: bool) -> String {
    let mv = format!(
        "const d = await page.evaluate(() => window.devicePixelRatio) || 1; \
         const x = Math.round({sx} / d), y = Math.round({sy} / d); \
         if (!Number.isFinite(x) || !Number.isFinite(y)) throw new Error('not a coordinate: ' + x + ', ' + y); \
         await page.mouse.move(x, y);"
    );
    if !click {
        return format!("async page => {{ {mv} }}");
    }
    format!("async page => {{ {mv} await page.waitForTimeout({HOLD_MS}); try {{ await page.mouse.down(); await page.waitForTimeout({HOLD_MS}); }} finally {{ await page.mouse.up(); }} }}")
}

/// `chordCode(key, mods)`
fn chord_code(key: &str, mods: &[&str]) -> String {
    let mods: Vec<String> = mods.iter().map(|m| js::json_string(m)).collect();
    format!(
        "async page => {{ const held = []; let failed; \
         try {{ for (const m of [{}]) {{ held.unshift(m); await page.keyboard.down(m); }} \
         await page.waitForTimeout({HOLD_MS}); await page.keyboard.press({}); await page.waitForTimeout({HOLD_MS}); }} \
         finally {{ for (const m of held) await page.keyboard.up(m).catch(e => {{ failed = failed || e; }}); }} \
         if (failed) throw failed; }}",
        mods.join(","),
        js::json_string(key)
    )
}

/// `runCode(code)`: false only if playwright-cli does not know the command.
/// The step acts, so `pw` has committed by the time it answers: the single
/// steps are then taken here, never by a hand-back.
fn run_code(run: &mut Run, code: &str) -> R<bool> {
    if run.no_run_code {
        return Ok(false);
    }
    match pw(run, &["run-code", code], false) {
        Ok(_) => Ok(true),
        Err(Stop::Exit(_, Some(message))) if ["): ", "\n"].iter().any(|before| message.contains(&format!("{before}Unknown command: run-code"))) => {
            run.no_run_code = true;
            Ok(false)
        }
        Err(stop) => Err(stop),
    }
}

/// `pointer(sx, sy, click)`
fn pointer(run: &mut Run, sx: f64, sy: f64, click: bool) -> R<()> {
    let code = pointer_code(&coordinate(run, sx)?, &coordinate(run, sy)?, click);
    if run_code(run, &code)? {
        return Ok(());
    }
    let shot = screenshot_png(run)?;
    let viewport = viewport(run)?;
    let (width, height) = (f64::from(shot.width), f64::from(shot.height));
    // `screenshotToCss(sx, sy, width, height, vp.w || width, vp.h || height)`:
    // `vpW > 0 && pngW > 0 ? vpW / pngW : 1`, the width's first.
    let scale = |value: &Json, png: f64| -> R<f64> {
        let size = if jsv::truthy(value) { coerced(value)? } else { png };
        Ok(if size > 0.0 && png > 0.0 { size / png } else { 1.0 })
    };
    let scale_x = scale(&viewport.w, width)?;
    let scale_y = scale(&viewport.h, height)?;
    let (x, y) = (js::math_round(sx * scale_x), js::math_round(sy * scale_y));
    let (x, y) = (coordinate(run, x)?, coordinate(run, y)?);
    pw(run, &["mousemove", &x, &y], false)?;
    if click {
        pw(run, &["mousedown"], false)?;
        pw(run, &["mouseup"], false)?;
    }
    Ok(())
}

/// `moveScreenshotPx(sx, sy)`
pub fn move_screenshot_px(run: &mut Run, sx: f64, sy: f64) -> R<()> {
    pointer(run, sx, sy, false)
}

/// `clickScreenshotPx(sx, sy)`
pub fn click_screenshot_px(run: &mut Run, sx: f64, sy: f64) -> R<()> {
    pointer(run, sx, sy, true)
}

/// `currentUrl()`: every error is "".
pub fn current_url(run: &mut Run) -> R<String> {
    match eval_js(run, "() => location.href") {
        Ok(value) => {
            let quote = |c: Option<char>| matches!(c, Some('"' | '\''));
            let start = usize::from(quote(value.chars().next()));
            let end = if value.len() > start && quote(value.chars().last()) { value.len() - 1 } else { value.len() };
            Ok(value[start..end].to_string())
        }
        Err(Stop::HandBack) => Err(Stop::HandBack),
        Err(Stop::Exit(..)) => Ok(String::new()),
    }
}

/// `onRustdesk()`
pub fn on_rustdesk(run: &mut Run) -> R<bool> {
    Ok(current_url(run)?.contains("rustdesk.com/web"))
}

/// `parseKeyChord(chord)`: the key and the modifiers.
pub fn parse_key_chord(chord: &str) -> R<(String, Vec<&'static str>)> {
    let parts: Vec<&str> = chord.split('+').map(js::trim).filter(|part| !part.is_empty()).collect();
    let Some((key, mods)) = parts.split_last() else {
        return Err(Stop::error(format!("empty key chord: {chord}")));
    };
    // toLowerCase is the full Unicode one; the Kelvin sign and the dotted
    // capital I are the only characters it turns into ASCII letters.
    if chord.contains(['\u{212a}', '\u{130}']) {
        return Err(Stop::HandBack);
    }
    let mut mapped = Vec::new();
    for m in mods {
        let lower = m.to_ascii_lowercase();
        // MOD_MAP is a plain object: these two find Object.prototype's.
        if matches!(lower.as_str(), "constructor" | "__proto__") {
            return Err(Stop::HandBack);
        }
        mapped.push(match lower.as_str() {
            "ctrl" | "control" => "Control",
            "alt" | "option" => "Alt",
            "shift" => "Shift",
            "meta" | "cmd" | "win" => "Meta",
            _ => return Err(Stop::error(format!("unknown modifier: {m}"))),
        });
    }
    Ok((normalize_key_name(key)?, mapped))
}

/// `normalizeKeyName(key)`
fn normalize_key_name(key: &str) -> R<String> {
    let lower = key.to_ascii_lowercase();
    if matches!(lower.as_str(), "constructor" | "__proto__") {
        return Err(Stop::HandBack);
    }
    Ok(match lower.as_str() {
        "enter" => "Enter",
        "esc" | "escape" => "Escape",
        "tab" => "Tab",
        "backspace" => "Backspace",
        "delete" => "Delete",
        "space" => "Space",
        "up" => "ArrowUp",
        "down" => "ArrowDown",
        "left" => "ArrowLeft",
        "right" => "ArrowRight",
        "backquote" => "Backquote",
        _ => key,
    }
    .to_string())
}

/// `pressKey(chord)`
pub fn press_key(run: &mut Run, chord: &str) -> R<()> {
    let (key, mods) = parse_key_chord(chord)?;
    if mods.len() > 1 && run_code(run, &chord_code(&key, &mods))? {
        return Ok(());
    }
    for m in &mods {
        pw(run, &["keydown", m], false)?;
    }
    pw(run, &["press", &key], false)?;
    for m in mods.iter().rev() {
        pw(run, &["keyup", m], false)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eval_results_are_unwrapped() {
        let out = "### Result\n\"https://rustdesk.com/web/\"\n### Ran Playwright code\n```js\nawait page.evaluate('...');\n```";
        assert_eq!(parse_eval_result(out), "\"https://rustdesk.com/web/\"");
        assert_eq!(parse_eval_result("### Result\r\n{\r\n  \"w\": 1280,\r\n  \"h\": 720\r\n}\r\n### Ran"), "{\n  \"w\": 1280,\n  \"h\": 720\n}");
        assert_eq!(parse_eval_result("  raw value  "), "raw value");
        assert_eq!(parse_eval_result("x\n  ### Result  \nv\n```"), "v");
    }

    #[test]
    fn coordinates_are_converted() {
        assert_eq!(screenshot_to_css(1000.0, 600.0, 2000.0, 1200.0, 1000.0, 600.0), (500.0, 300.0));
        assert_eq!(screenshot_to_css(640.0, 480.0, 1280.0, 1024.0, 1280.0, 1024.0), (640.0, 480.0));
        assert_eq!(screenshot_to_css(100.0, 100.0, 0.0, 0.0, 0.0, 0.0), (100.0, 100.0));
    }

    #[test]
    fn key_chords() {
        let chord = |c: &str| parse_key_chord(c).ok();
        assert_eq!(chord("Enter"), Some(("Enter".into(), vec![])));
        assert_eq!(chord("ctrl+c"), Some(("c".into(), vec!["Control"])));
        assert_eq!(chord(" Alt + TAB "), Some(("Tab".into(), vec!["Alt"])));
        assert_eq!(chord("ctrl+shift+Esc"), Some(("Escape".into(), vec!["Control", "Shift"])));
        assert!(matches!(parse_key_chord("hyper+x"), Err(Stop::Exit(1, Some(m))) if m == "[rustdesk-skill] error: unknown modifier: hyper"));
        assert!(matches!(parse_key_chord("+ +"), Err(Stop::Exit(1, Some(m))) if m == "[rustdesk-skill] error: empty key chord: + +"));
        assert!(matches!(parse_key_chord("constructor+a"), Err(Stop::HandBack)));
    }
}
