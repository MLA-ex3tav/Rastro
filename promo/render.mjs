// Renderiza video.html con Edge. Uso:
//   node promo/render.mjs frames <carpeta> 1.0 2.5 ...   fotogramas sueltos, en PNG
//   node promo/render.mjs video <salida.mp4> <audio.wav>  el video entero
import { spawn } from "node:child_process";
import { mkdtempSync, writeFileSync, mkdirSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { once } from "node:events";

const FPS = 60, SECONDS = 35, WORKERS = 4;
const here = dirname(fileURLToPath(import.meta.url));
const edge = process.env.EDGE ?? "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe";

async function open() {
  const profile = mkdtempSync(join(tmpdir(), "rastro-promo-"));
  const child = spawn(edge, ["--headless=new", "--remote-debugging-port=0", "--user-data-dir=" + profile, "--hide-scrollbars", "--no-first-run", "--force-color-profile=srgb", "--window-size=1920,1080", "about:blank"], { stdio: ["ignore", "ignore", "pipe"] });
  const url = await new Promise((ok, no) => {
    let text = "";
    child.stderr.on("data", (d) => { text += d; const m = text.match(/ws:\/\/\S+/); if (m) ok(m[0]); });
    child.on("exit", () => no(new Error("Edge se cerró: " + text)));
  });
  const ws = new WebSocket(url);
  await new Promise((ok) => (ws.onopen = ok));
  let n = 0; const wait = new Map();
  ws.onmessage = ({ data }) => { const m = JSON.parse(data); const w = wait.get(m.id); if (w) { wait.delete(m.id); m.error ? w[1](new Error(m.error.message)) : w[0](m.result); } };
  let sessionId;
  const send = (method, params = {}) => new Promise((ok, no) => { wait.set(++n, [ok, no]); ws.send(JSON.stringify({ id: n, method, params, sessionId })); });
  const { targetId } = await send("Target.createTarget", { url: "about:blank" });
  ({ sessionId } = await send("Target.attachToTarget", { targetId, flatten: true }));
  await send("Emulation.setDeviceMetricsOverride", { width: 1920, height: 1080, deviceScaleFactor: 1, mobile: false });
  const run = async (expression) => { const r = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true }); if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description ?? r.exceptionDetails.text); return r.result.value; };
  await send("Page.navigate", { url: pathToFileURL(join(here, "video.html")).href + "#render" });
  for (let i = 0; ; i++) { if (await run("window.ready ?? false").catch(() => false)) break; if (i > 100) throw new Error("La página no carga"); await new Promise((r) => setTimeout(r, 100)); }
  return {
    async shot(t, format) { await run(`seek(${t})`); const r = await send("Page.captureScreenshot", format === "png" ? { format } : { format, quality: 97 }); return Buffer.from(r.data, "base64"); },
    async close() { const gone = once(child, "exit"); sessionId = undefined; send("Browser.close").catch(() => {}); await gone; try { rmSync(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 }); } catch {} },
  };
}

const [mode, target, ...rest] = process.argv.slice(2);
if (mode === "frames") {
  mkdirSync(target, { recursive: true });
  const page = await open();
  for (const t of rest) writeFileSync(join(target, Number(t).toFixed(2).padStart(5, "0") + ".png"), await page.shot(+t, "png"));
  await page.close();
} else {
  const total = FPS * SECONDS;
  const ff = spawn("ffmpeg", ["-y", "-v", "error", "-f", "image2pipe", "-c:v", "mjpeg", "-framerate", FPS, "-i", "-", "-i", rest[0], "-vf", "scale=in_range=pc:out_range=tv:in_color_matrix=bt601:out_color_matrix=bt709,format=yuv420p", "-c:v", "libx264", "-preset", "slow", "-crf", "16", "-color_primaries", "bt709", "-color_trc", "bt709", "-colorspace", "bt709", "-c:a", "aac", "-b:a", "256k", "-t", SECONDS, "-movflags", "+faststart", target].map(String), { stdio: ["pipe", "inherit", "inherit"] });
  const pages = await Promise.all(Array.from({ length: WORKERS }, open));
  for (let i = 0; i < total; i += WORKERS) {
    const batch = await Promise.all(pages.map((p, k) => (i + k < total ? p.shot((i + k) / FPS, "jpeg") : null)));
    for (const b of batch) if (b && !ff.stdin.write(b)) await once(ff.stdin, "drain");
    if (i % 300 === 0) console.log(i + " / " + total);
  }
  ff.stdin.end();
  const [code] = await once(ff, "exit");
  await Promise.all(pages.map((p) => p.close()));
  if (code) process.exit(code);
}
