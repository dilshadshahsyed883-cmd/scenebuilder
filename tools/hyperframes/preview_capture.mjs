import { createRequire } from "node:module";
import { createInterface } from "node:readline";

const entrypoint = process.env.HYPERFRAMES_ENTRYPOINT;
if (!entrypoint) throw new Error("HYPERFRAMES_ENTRYPOINT is required to resolve puppeteer-core");
const require = createRequire(entrypoint);
const puppeteer = require("puppeteer-core");
const browserPath = process.env.HYPERFRAMES_BROWSER_PATH;
const previewUrl = process.env.HYPERFRAMES_PREVIEW_URL;
if (!browserPath || !previewUrl) throw new Error("Browser path and preview URL are required");

let browser;
try {
  browser = await puppeteer.launch({
    executablePath: browserPath,
    headless: true,
    defaultViewport: { width: 1280, height: 720, deviceScaleFactor: 1 },
    args: [
      "--disable-dev-shm-usage",
      "--disable-background-timer-throttling",
      "--disable-renderer-backgrounding",
      "--enable-gpu",
      "--use-gl=angle",
      "--use-angle=gl",
      ...(process.platform === "linux" ? ["--no-sandbox"] : [])
    ]
  });
  const page = await browser.newPage();
  await page.setViewport({ width: 1280, height: 720, deviceScaleFactor: 1 });
  await page.goto(previewUrl, { waitUntil: "domcontentloaded", timeout: 45000 });
  await page.waitForFunction(() => {
    const frame = document.getElementById("scene-builder-hyperframes-frame");
    return !!(frame && frame.contentWindow && frame.contentDocument && frame.contentDocument.readyState === "complete");
  }, { timeout: 45000 });
  process.stdout.write(JSON.stringify({ ready: true }) + "\n");

  const input = createInterface({ input: process.stdin, crlfDelay: Infinity });
  for await (const line of input) {
    let request;
    try { request = JSON.parse(line); }
    catch { continue; }
    if (request.cmd === "stop") {
      await browser.close();
      process.stdout.write(JSON.stringify({ stopped: true }) + "\n");
      process.exit(0);
    }
    if (request.cmd !== "frame") continue;
    try {
      const width = Math.max(2, Math.min(4096, Number(request.width) || 1280));
      const height = Math.max(2, Math.min(4096, Number(request.height) || 720));
      await page.setViewport({ width, height, deviceScaleFactor: 1 });
      await page.evaluate(async (time) => {
        if (typeof window.__sceneBuilderSeek !== "function") throw new Error("Preview seek bridge is unavailable");
        await window.__sceneBuilderSeek(time);
      }, Number(request.time) || 0);
      const png = await page.screenshot({ type: "png", omitBackground: true });
      process.stdout.write(JSON.stringify({ id: request.id, ok: true, png: png.toString("base64") }) + "\n");
    } catch (error) {
      process.stdout.write(JSON.stringify({ id: request.id, ok: false, error: String(error?.message || error) }) + "\n");
    }
  }
} catch (error) {
  process.stdout.write(JSON.stringify({ ready: false, error: String(error?.stack || error) }) + "\n");
  if (browser) await browser.close().catch(() => {});
  process.exit(1);
}
