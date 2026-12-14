import { createRequire } from "node:module";
import { createInterface } from "node:readline";
import { createHash } from "node:crypto";

const entrypoint = process.env.HYPERFRAMES_ENTRYPOINT;
if (!entrypoint) throw new Error("HYPERFRAMES_ENTRYPOINT is required");
const require = createRequire(entrypoint);
const puppeteer = require("puppeteer-core");
const browserPath = process.env.HYPERFRAMES_BROWSER_PATH;
const previewUrl = process.env.HYPERFRAMES_PREVIEW_URL;
const userDataDir = process.env.HYPERFRAMES_USER_DATA_DIR;
if (!browserPath || !previewUrl || !userDataDir) throw new Error("Browser path, preview URL and isolated profile are required");
const maxPages = Math.max(1, Math.min(4, Number(process.env.HYPERFRAMES_MAX_PAGES) || 4));
// This helper serves the desktop monitor, not the remote CUDA worker. Local
// PNG capture needs hardware compositing/WebGL, but no NVIDIA PCI/CUDA match.
// The worker keeps its separate, strict helper under cloud_render/.
const softwareRenderer = /swiftshader|llvmpipe|softpipe|lavapipe|software|swrast|microsoft basic render|\bwarp\b|gdi generic/i;
const hardwareVendor = /intel|nvidia|\bamd\b|\bati\b|radeon|apple|qualcomm|adreno|\barm\b|mali/i;
const enabled = value => typeof value === "string" && value.startsWith("enabled");
const requireHardwareRenderer = (renderer, vendor, context) => {
  const identity = `${renderer || ""} ${vendor || ""}`;
  if (!renderer || softwareRenderer.test(identity) || !hardwareVendor.test(identity)) {
    throw new Error(`${context} requires verified hardware WebGL (software rendering is unsupported): ${renderer || "unknown"}`);
  }
};
const frameProtocolVersion = 2;
let browser;
const pages = new Map();
const origin = new URL(previewUrl).origin;

const writeChunk = chunk => new Promise((resolve, reject) => {
  process.stdout.write(chunk, error => error ? reject(error) : resolve());
});
const writeFrame = async (metadata, png) => {
  const header = Buffer.from(JSON.stringify({
    ...metadata,
    pngBytes: png.length,
    pngSha256: createHash("sha256").update(png).digest("hex")
  }) + "\n");
  await writeChunk(header);
  await writeChunk(png);
  await writeChunk(Buffer.from("\n"));
};

const closePages = async () => {
  await Promise.all([...pages.values()].map(page => page.close().catch(() => {})));
  pages.clear();
};
const reloadPages = async () => {
  // Drop only cached tabs. The browser/profile stays alive; the next request
  // recreates pages from the latest project revision without slow reload races.
  await closePages();
};
const discardPage = async (compositionId, page) => {
  if (pages.get(compositionId) === page) pages.delete(compositionId);
  await page.close().catch(() => {});
};
const waitForComposition = async page => {
  // Studio sandboxes both documents without allow-same-origin. Even on the
  // same HTTP server, parent-side contentDocument/contentWindow reads are
  // forbidden. Puppeteer must enter the direct child frame's own context.
  const wrapperUrl = new URL(page.url());
  const compositionUrl = new URL(wrapperUrl);
  if (wrapperUrl.origin !== origin || !wrapperUrl.pathname.endsWith("/scene-builder-preview.html")) {
    throw new Error("Preview wrapper left its project-scoped route");
  }
  compositionUrl.pathname = compositionUrl.pathname.slice(0, -"/scene-builder-preview.html".length);
  const compositionFrame = await page.waitForFrame(frame =>
    frame.parentFrame() === page.mainFrame() && frame.url() === compositionUrl.toString(),
  { timeout: 20000 });
  const state = await compositionFrame.waitForFunction(() => {
    if (document.readyState !== "complete") return false;
    if ((document.body?.innerText || "").trim() === "Not found.") return "not-found";
    return "ready";
  }, { timeout: 20000 }).then(async handle => {
    try { return await handle.jsonValue(); }
    finally { await handle.dispose(); }
  });
  if (state !== "ready") throw new Error("Project composition route returned Not found (HTTP 404)");
  return compositionFrame;
};
const withStageTimeout = (promise, timeoutMs, stage) => {
  let timer;
  return Promise.race([
    promise,
    new Promise((_, reject) => {
      timer = setTimeout(() => reject(new Error(stage + " timed out after " + timeoutMs + "ms")), timeoutMs);
    })
  ]).finally(() => clearTimeout(timer));
};
const pageRenderer = async compositionFrame => compositionFrame.evaluate(() => {
  const canvas = document.createElement("canvas");
  const gl = canvas.getContext("webgl2") || canvas.getContext("webgl");
  if (!gl) return { renderer: "", vendor: "" };
  const extension = gl.getExtension("WEBGL_debug_renderer_info");
  return {
    renderer: extension ? gl.getParameter(extension.UNMASKED_RENDERER_WEBGL) : gl.getParameter(gl.RENDERER),
    vendor: extension ? gl.getParameter(extension.UNMASKED_VENDOR_WEBGL) : gl.getParameter(gl.VENDOR)
  };
});

const getPage = async compositionId => {
  if (pages.has(compositionId)) {
    const page = pages.get(compositionId);
    pages.delete(compositionId);
    pages.set(compositionId, page);
    return page;
  }
  if (pages.size >= maxPages) {
    const oldest = pages.keys().next().value;
    const evicted = pages.get(oldest);
    pages.delete(oldest);
    await evicted.close().catch(() => {});
  }
  const page = await browser.newPage();
  try {
    await page.setViewport({ width: 1920, height: 1080, deviceScaleFactor: 1 });
    await page.setRequestInterception(true);
    page.on("request", request => {
      let url;
      try { url = new URL(request.url()); }
      catch { request.abort().catch(() => {}); return; }
      if (url.origin === origin || ["data:", "blob:", "about:"].includes(url.protocol)) request.continue().catch(() => {});
      else request.abort().catch(() => {});
    });
    const response = await page.goto(previewUrl + "?compositionId=" + encodeURIComponent(compositionId), {
      waitUntil: "domcontentloaded", timeout: 20000
    });
    if (!response || response.status() < 200 || response.status() >= 300) {
      throw new Error("Preview wrapper returned HTTP " + (response ? response.status() : "no response") + " at " + page.url());
    }
    const compositionFrame = await waitForComposition(page);
    const renderer = await pageRenderer(compositionFrame);
    page.__sceneBuilderCompositionFrame = compositionFrame;
    requireHardwareRenderer(renderer.renderer, renderer.vendor, "Desktop composition");
    page.__sceneBuilderGpu = renderer;
    pages.set(compositionId, page);
    return page;
  } catch (error) {
    await page.close().catch(() => {});
    throw error;
  }
};

try {
  browser = await puppeteer.launch({
    executablePath: browserPath, headless: true, userDataDir,
    defaultViewport: { width: 1920, height: 1080, deviceScaleFactor: 1 },
    args: [
      "--disable-dev-shm-usage", "--disable-background-timer-throttling",
      "--disable-renderer-backgrounding", "--disable-software-rasterizer",
      "--disable-background-networking", "--disable-default-apps", "--disable-sync",
      "--disable-extensions", "--no-first-run", "--no-default-browser-check",
      "--enable-gpu", "--enable-gpu-rasterization", "--ignore-gpu-blocklist",
      "--force-color-profile=srgb", "--use-gl=angle", "--use-angle=gl"
    ]
  });
  const session = await browser.target().createCDPSession();
  const systemInfo = await session.send("SystemInfo.getInfo");
  const gpu = systemInfo.gpu || {};
  const gpuRenderer = gpu.auxAttributes?.glRenderer
    || (gpu.devices || []).map(device => device.deviceString || "").filter(Boolean).join("; ");
  const gpuVendor = gpu.auxAttributes?.glVendor
    || (gpu.devices || []).map(device => device.vendorString || "").filter(Boolean).join("; ");
  const features = gpu.featureStatus || {};
  const gpuCompositing = enabled(features.gpu_compositing);
  const webglEnabled = enabled(features.webgl) || enabled(features.webgl2);
  requireHardwareRenderer(gpuRenderer, gpuVendor, "Desktop HyperFrames preview");
  if (!gpuCompositing || !webglEnabled) {
    throw new Error(`Desktop HyperFrames preview requires hardware GPU compositing and WebGL: ${gpuRenderer} (compositing=${features.gpu_compositing || "unavailable"}, webgl=${features.webgl || "unavailable"}, webgl2=${features.webgl2 || "unavailable"})`);
  }
  // Chrome's active/PCI fields are diagnostic only on the desktop. Hybrid
  // laptops may expose multiple adapters or omit the active-device marker.
  // No CUDA transfer or device-identity certification is claimed here.
  const activeDevices = (gpu.devices || []).filter(device => device && device.active === true);
  const activeDevice = activeDevices.length === 1 ? activeDevices[0] : null;
  const gpuDevice = activeDevice ? {
    vendorId: Number(activeDevice.vendorId),
    deviceId: Number(activeDevice.deviceId),
    deviceString: String(activeDevice.deviceString || ""),
    vendorString: String(activeDevice.vendorString || ""),
    driverVendor: String(activeDevice.driverVendor || ""),
    driverVersion: String(activeDevice.driverVersion || "")
  } : null;
  process.stdout.write(JSON.stringify({
    ready: true, protocolVersion: frameProtocolVersion, gpuRenderer, gpuVendor,
    gpuPolicy: "desktop-hardware-preview",
    gpuFeatures: { gpuCompositing, webglEnabled },
    gpuDevice, activeGpuDeviceCount: activeDevices.length
  }) + "\n");

  const input = createInterface({ input: process.stdin, crlfDelay: Infinity });
  for await (const line of input) {
    let request;
    try { request = JSON.parse(line); } catch { continue; }
    if (request.cmd === "stop") break;
    if (request.cmd === "reload") {
      try {
        await reloadPages();
        process.stdout.write(JSON.stringify({ id: request.id, ok: true, reloaded: true }) + "\n");
      } catch (error) {
        process.stdout.write(JSON.stringify({
          id: request.id, ok: false, error: String(error?.message || error).slice(0, 1500)
        }) + "\n");
      }
      continue;
    }
    if (request.cmd !== "frame") continue;
    try {
      const compositionId = String(request.compositionId || "");
      const timeSeconds = Number(request.timeSeconds);
      const frameIndex = Number(request.frameIndex);
      const frameRate = Number(request.frameRate);
      if (!/^[a-z0-9][a-z0-9-]{0,63}$/.test(compositionId)
          || !Number.isFinite(timeSeconds) || timeSeconds < 0
          || !Number.isSafeInteger(frameIndex) || frameIndex < 0
          || !Number.isFinite(frameRate) || frameRate < 1 || frameRate > 240
          || Math.abs(timeSeconds * frameRate - frameIndex) > 1e-6
          || request.width !== 1920 || request.height !== 1080) throw new Error("Invalid frame request");
      const page = await getPage(compositionId);
      let seek;
      try {
        seek = await withStageTimeout((async () => {
          // CSS transforms belong to the outer iframe; runtime state belongs
          // to the sandboxed composition. Do not weaken the server's CSP.
          await page.evaluate(transform => {
            if (typeof window.__sceneBuilderTransform !== "function") {
              throw new Error("Scene Builder preview transform bridge is unavailable");
            }
            window.__sceneBuilderTransform(transform || {});
          }, request.transform || {});
          return await page.__sceneBuilderCompositionFrame.evaluate(async ({ time, compositionId }) => {
            if (window.__playerReady && typeof window.__playerReady.then === "function") await window.__playerReady;
            if (window.__renderReady && typeof window.__renderReady.then === "function") await window.__renderReady;
            const timeline = window.__timelines && window.__timelines[compositionId];
            if (!timeline || typeof timeline.pause !== "function" || typeof timeline.seek !== "function") {
              throw new Error("HyperFrames composition timeline is unavailable: " + compositionId);
            }
            timeline.pause();
            timeline.seek(time, false);
            await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
            const actualTime = typeof timeline.time === "function" ? timeline.time() : NaN;
            if (!Number.isFinite(actualTime) || Math.abs(actualTime - time) > 0.0001) {
              throw new Error("HyperFrames GSAP timeline did not reach the requested source time");
            }
            return { compositionId, timeSeconds: time, actualTime, seekMode: "direct-gsap" };
          }, { time: timeSeconds, compositionId });
        })(), 15000, "HyperFrames seek/readiness");
      } catch (error) {
        if (/timed out/i.test(String(error?.message || error))) await discardPage(compositionId, page);
        throw error;
      }
      if (!seek || seek.compositionId !== compositionId || seek.timeSeconds !== timeSeconds) {
        throw new Error("HyperFrames preview did not acknowledge the requested frame");
      }
      let png;
      try {
        png = await withStageTimeout(
          page.screenshot({ type: "png", omitBackground: true, optimizeForSpeed: true }),
          10000,
          "HyperFrames frame screenshot"
        );
      } catch (error) {
        if (/timed out/i.test(String(error?.message || error))) await discardPage(compositionId, page);
        throw error;
      }
      if (png.length > 64 * 1024 * 1024 || png.length < 26
          || png.toString("hex", 0, 8) !== "89504e470d0a1a0a"
          || png.toString("ascii", 12, 16) !== "IHDR") throw new Error("Frame is not a bounded PNG");
      const width = png.readUInt32BE(16);
      const height = png.readUInt32BE(20);
      const bitDepth = png[24];
      const colorType = png[25];
      if (width !== 1920 || height !== 1080 || bitDepth !== 8 || colorType !== 6) {
        throw new Error("Browser screenshot must be 1920x1080 RGBA8 with alpha");
      }
      const renderer = page.__sceneBuilderGpu || {};
      await writeFrame({
        id: request.id, ok: true, protocolVersion: frameProtocolVersion,
        compositionId, frameIndex, frameRate, timeSeconds,
        width, height, format: "png", bitDepth, colorType, alphaMode: "straight",
        colorSpace: "srgb", transferMode: "png-host-staging",
        gpuRenderer, gpuVendor, webglRenderer: renderer.renderer || "",
        webglVendor: renderer.vendor || ""
      }, png);
    } catch (error) {
      process.stdout.write(JSON.stringify({ id: request.id, ok: false, error: String(error?.message || error).slice(0, 1500) }) + "\n");
    }
  }
  await closePages();
  if (browser) await browser.close().catch(() => {});
} catch (error) {
  process.stdout.write(JSON.stringify({ ready: false, error: String(error?.stack || error) }) + "\n");
  await closePages();
  if (browser) await browser.close().catch(() => {});
  process.exitCode = 1;
}
