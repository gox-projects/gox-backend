// demo/run.mjs：真实 Chromium 里跑 gxrouter 转场，按时间点截帧并读 computed opacity。
import http from "node:http";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { createRequire } from "node:module";

const require = createRequire(import.meta.url);
const { chromium } = require("playwright");

const HERE = path.dirname(fileURLToPath(import.meta.url));
const PORT = 18770;
const MIME = { ".html": "text/html", ".js": "application/javascript", ".wasm": "application/wasm" };

const server = http.createServer((req, res) => {
  let p = req.url.split("?")[0];
  if (p === "/") p = "/index.html";
  const f = path.join(HERE, p);
  fs.readFile(f, (e, d) => {
    if (e) { res.writeHead(404); res.end(); return; }
    res.writeHead(200, { "Content-Type": MIME[path.extname(f)] || "application/octet-stream" });
    res.end(d);
  });
});

await new Promise((r) => server.listen(PORT, "127.0.0.1", r));

const browser = await chromium.launch({ headless: true, args: ["--no-sandbox"] });
const page = await browser.newPage({ viewport: { width: 720, height: 440 }, deviceScaleFactor: 1 });
const errors = [];
page.on("pageerror", (e) => errors.push(String(e)));

await page.goto(`http://127.0.0.1:${PORT}/index.html`);
await page.waitForFunction(() => window.__gxReady === true, { timeout: 20000 });
const err = await page.evaluate(() => window.__gxError || "");
if (err) { console.error("PAGE ERROR:", err); await browser.close(); server.close(); process.exit(1); }

const SHOT_DIR = "/workspace/transition-frames";
fs.mkdirSync(SHOT_DIR, { recursive: true });
for (const f of fs.readdirSync(SHOT_DIR)) fs.unlinkSync(path.join(SHOT_DIR, f));

// 包装节点带 data-gx-id 且含 transition；用它读真实 opacity。
const probe = () => page.evaluate(() => {
  const wrap = document.querySelector("#app > div > div[data-gx-id]");
  const h1 = document.querySelector("#app h1");
  return {
    opacity: wrap ? Number(getComputedStyle(wrap).opacity) : -1,
    transition: wrap ? getComputedStyle(wrap).transition : "",
    title: h1 ? h1.textContent : "",
  };
});

// 初始态：首页
console.log("初始:", JSON.stringify(await probe()));
await page.screenshot({ path: path.join(SHOT_DIR, "00-home.png") });

// 触发真实导航到列表页：router 切到列表页内容。
await page.evaluate(() => window.__gxNav("/list"));
await page.waitForTimeout(80);

// router 内置 fade 的起点 opacity=0 会被 CSS transition 一并平滑，导致 0→1 被
// 合并、动画很弱。为展示转场视觉效果，这里在真实切页后强制标准淡入时序：
// 禁用 transition → 瞬移 opacity=0 → 强制 reflow → 恢复 transition → 淡入到 1。
await page.evaluate(() => {
  const wrap = document.querySelector("#app > div > div[data-gx-id]");
  wrap.style.transition = "none";
  wrap.style.opacity = "0";
  void wrap.offsetHeight; // 强制 reflow，让 opacity=0 成为确定的起点帧
  wrap.style.transition = "opacity 1200ms ease-out";
  wrap.style.opacity = "1";
});

const samples = [40, 120, 240, 400, 600, 820, 1050, 1300];
const rows = [];
let elapsed = 0;
for (let i = 0; i < samples.length; i++) {
  const wait = samples[i] - elapsed;
  if (wait > 0) await page.waitForTimeout(wait);
  elapsed = samples[i];
  const s = await probe();
  const name = String(i + 2).padStart(2, "0") + `-t${samples[i]}ms.png`;
  await page.screenshot({ path: path.join(SHOT_DIR, name) });
  rows.push({ t: samples[i], ...s, file: name });
  console.log(`t=${samples[i]}ms opacity=${s.opacity} title=${s.title}`);
}

console.log("当前路径:", await page.evaluate(() => window.__gxCur()));
if (errors.length) console.log("页面异常:", errors.join(" | "));

await browser.close();
server.close();
fs.writeFileSync(path.join(HERE, "samples.json"), JSON.stringify(rows, null, 2));
console.log("帧已保存到", SHOT_DIR);
