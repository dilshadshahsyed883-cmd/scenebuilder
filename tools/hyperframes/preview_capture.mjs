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
const softwareRenderer = /swiftshader|llvmpipe|softpipe|software rasterizer/i;
const enabled = value => typeof value === "string" && value.startsWith("enabled");
const desktopGpuVendors = new Map([
  [0x10de, { name: "NVIDIA", pattern: /nvidia/i }],
  [0x8086, { name: "Intel", pattern: /intel/i }],
  [0x1002, { name: "AMD", pattern: /amd|ati|radeon/i }]
]);
let activeGpuVendor = null;
const usesVerifiedHardwareWebgl = renderer => {
  const description = `${renderer?.renderer || ""} ${renderer?.vendor || ""}`;
  return !!activeGpuVendor && !!renderer?.renderer
    && !softwareRenderer.test(description)
    && activeGpuVendor.pattern.test(description);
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
  for (const page of pages.values()) await page.close().catch(() => {});
  pages.clear();
};
const reloadPages = async () => {
  for (const [compositionId, page] of pages) {
    await page.reload({ waitUntil: "domcontentloaded", timeout: 45000 });
    await waitForComposition(page);
    const renderer = await pageRenderer(page);
    if (!usesVerifiedHardwareWebgl(renderer)) {
      throw new Error(`Reloaded composition is not using verified ${activeGpuVendor?.name || "desktop"} hardware WebGL: `
        + (renderer.renderer || "unknown"));
    }
    page.__sceneBuilderGpu = renderer;
  }
};
const waitForComposition = async page => page.waitForFunction(() => {
  const frame = document.getElementById("scene-builder-hyperframes-frame");
  return !!(frame && frame.contentWindow && frame.contentDocument && frame.contentDocument.readyState === "complete");
}, { timeout: 45000 });
const pageRenderer = async page => page.evaluate(() => {
  const frame = document.getElementById("scene-builder-hyperframes-frame");
  const documentInComposition = frame && frame.contentDocument;
  if (!documentInComposition || documentInComposition.readyState !== "complete") {
    return { renderer: "", vendor: "" };
  }
  const canvas = documentInComposition.createElement("canvas");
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
    await page.goto(previewUrl + "?compositionId=" + encodeURIComponent(compositionId), {
      waitUntil: "domcontentloaded", timeout: 45000
    });
    await waitForComposition(page);
    const renderer = await pageRenderer(page);
    if (!usesVerifiedHardwareWebgl(renderer)) {
      throw new Error(`Composition page is not using verified ${activeGpuVendor?.name || "desktop"} hardware WebGL: `
        + (renderer.renderer || "unknown"));
    }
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
  const activeDevices = (gpu.devices || []).filter(device => device && device.active === true);
  if (!gpuRenderer || softwareRenderer.test(gpuRenderer) || !gpuCompositing || !webglEnabled
      || activeDevices.length !== 1) {
    throw new Error(
      "Desktop preview requires verified hardware GPU compositing, WebGL and exactly one active physical GPU: "
      + `renderer=${gpuRenderer || "unknown"}; vendor=${gpuVendor || "unknown"}; `
      + `gpu_compositing=${features.gpu_compositing ?? "unknown"}; `
      + `webgl=${features.webgl ?? "unknown"}/${features.webgl2 ?? "unknown"}; `
      + `active_devices=${activeDevices.length}`
    );
  }
  const activeDevice = activeDevices[0];
  const gpuDevice = {
    vendorId: Number(activeDevice.vendorId),
    deviceId: Number(activeDevice.deviceId),
    deviceString: String(activeDevice.deviceString || ""),
    vendorString: String(activeDevice.vendorString || ""),
    driverVendor: String(activeDevice.driverVendor || ""),
    driverVersion: String(activeDevice.driverVersion || "")
  };
  const selectedGpuVendor = desktopGpuVendors.get(gpuDevice.vendorId);
  const deviceDescription = `${gpuRenderer} ${gpuVendor} ${gpuDevice.deviceString} ${gpuDevice.vendorString}`;
  if (!selectedGpuVendor || !Number.isInteger(gpuDevice.deviceId) || gpuDevice.deviceId <= 0
      || !selectedGpuVendor.pattern.test(deviceDescription)) {
    const vendorId = Number.isInteger(gpuDevice.vendorId) ? `0x${gpuDevice.vendorId.toString(16)}` : String(gpuDevice.vendorId);
    throw new Error(
      "Chrome did not expose a matching supported NVIDIA, Intel or AMD PCI GPU identity: "
      + `vendorId=${vendorId}; renderer=${gpuRenderer}; device=${gpuDevice.deviceString}`
    );
  }
  activeGpuVendor = selectedGpuVendor;
  process.stdout.write(JSON.stringify({
    ready: true, protocolVersion: frameProtocolVersion, gpuRenderer, gpuVendor,
    gpuVendorName: activeGpuVendor.name,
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
      const seek = await page.evaluate(async ({ time, transform, compositionId }) => {
        if (typeof window.__sceneBuilderTransform !== "function" || typeof window.__sceneBuilderSeek !== "function") {
          throw new Error("Scene Builder preview seek/transform bridge is unavailable");
        }
        window.__sceneBuilderTransform(transform || {});
        return await window.__sceneBuilderSeek(time, compositionId);
      }, { time: timeSeconds, transform: request.transform || {}, compositionId });
      if (!seek || seek.compositionId !== compositionId || seek.timeSeconds !== timeSeconds) {
        throw new Error("HyperFrames preview did not acknowledge the requested frame");
      }
      const png = await page.screenshot({ type: "png", omitBackground: true, optimizeForSpeed: true });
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
