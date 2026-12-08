// render.mjs：用真实 Chromium + GoX Web 后端 wasm 渲染 threeway 共享场景，
// 逐场景抓浏览器合成像素作为 golden PNG。
//
// 前置：golden.wasm 与 wasm_exec.js 已由 run.sh 编译/拷贝。
// 用法（web/ 目录下）：node golden/render.mjs [--cases PATH] [--out DIR] [--only NAME]
//
// 输出：OUT/<case>.png + manifest.json（含视口、sha256、场景名）。
// 关键：视口与 threeway cases.json 的 viewport 一致；body 白底与 Rust/Skia
// 后端画布同口径（见 index.html）。

import http from "node:http";
import fs from "node:fs";
import path from "node:path";
import crypto from "node:crypto";
import { fileURLToPath } from "node:url";
import { createRequire } from "node:module";

const require = createRequire(import.meta.url);
const { chromium } = require("playwright");

const here = path.dirname(fileURLToPath(import.meta.url));
const webDir = path.dirname(here);
const PORT = 18791;

const MIME = {
  ".html": "text/html; charset=utf-8",
  ".js": "application/javascript; charset=utf-8",
  ".wasm": "application/wasm",
};

function arg(name, def) {
  const i = process.argv.indexOf("--" + name);
  return i >= 0 && i + 1 < process.argv.length ? process.argv[i + 1] : def;
}

const casesPath = arg("cases", path.join(webDir, "..", "testdata", "threeway", "cases.json"));
const outDir = arg("out", path.join(webDir, "..", "testdata", "golden"));
const only = arg("only", "");

const server = http.createServer((req, res) => {
  let p = req.url.split("?")[0];
  if (p === "/") p = "/index.html";
  const file = path.join(here, path.normalize(p));
  if (!file.startsWith(here)) { res.writeHead(403).end(); return; }
  fs.readFile(file, (err, data) => {
    if (err) { res.writeHead(404).end("not found: " + p); return; }
    res.writeHead(200, { "Content-Type": MIME[path.extname(file)] || "application/octet-stream" });
    res.end(data);
  });
});

async function main() {
  const suite = JSON.parse(fs.readFileSync(casesPath, "utf8"));
  const [vw, vh] = suite.viewport || [300, 200];
  fs.mkdirSync(outDir, { recursive: true });

  await new Promise((r) => server.listen(PORT, "127.0.0.1", r));
  const browser = await chromium.launch({ headless: true });
  const page = await browser.newPage({ viewport: { width: vw, height: vh }, deviceScaleFactor: 1 });
  const errors = [];
  page.on("pageerror", (e) => errors.push(String(e)));

  const manifest = { backend: "web-wasm-chromium", viewport: [vw, vh], cases: [] };
  let failed = 0;

  try {
    await page.goto(`http://127.0.0.1:${PORT}/index.html`);
    await page.waitForFunction(() => window.__gxGoldenReady === true, { timeout: 20000 });
    const initErr = await page.evaluate(() => window.__gxGoldenError || "");
    if (initErr) throw new Error("wasm 初始化: " + initErr);
    // 注入视口，供 wasm 给场景根补 width/height（与 Rust/Skia 白底同口径）。
    await page.evaluate((vp) => { window.__gxGoldenViewport = vp; }, [vw, vh]);

    for (const c of suite.cases) {
      if (only && c.name !== only) continue;
      const sceneJSON = JSON.stringify(c.scene);
      const renderErr = await page.evaluate((s) => window.renderGolden(s), sceneJSON);
      if (renderErr) {
        console.error(`  ✗ ${c.name}: ${renderErr}`);
        failed++;
        continue;
      }
      const pngPath = path.join(outDir, c.name + ".png");
      await page.screenshot({ path: pngPath });
      const buf = fs.readFileSync(pngPath);
      const sha = crypto.createHash("sha256").update(buf).digest("hex");
      manifest.cases.push({ name: c.name, png: path.basename(pngPath), sha256: sha, bytes: buf.length });
      console.log(`  ✓ ${c.name} (${buf.length} bytes)`);
    }

    fs.writeFileSync(path.join(outDir, "manifest.json"), JSON.stringify(manifest, null, 2));
  } finally {
    await browser.close();
    server.close();
  }

  if (errors.length) {
    console.error("页面错误:", errors.join("\n"));
    failed += errors.length;
  }
  console.log(`\n浏览器 golden: ${manifest.cases.length} 场景, ${failed} 失败 → ${outDir}`);
  if (failed > 0) process.exit(1);
}

main().catch((e) => { console.error(e); server.close(); process.exit(1); });
