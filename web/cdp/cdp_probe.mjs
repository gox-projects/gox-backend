// cdp_probe.mjs：GoX Web 后端的浏览器 CDP 截图 + 原生输入桥。
//
// 职责（严格遵守诚实原则）：
//   - 用真实 Chromium（playwright/CDP）加载 GoX wasm 页面，__gxReady 后才操作；
//   - screenshot：用 CDP Page.captureScreenshot（经 page.screenshot）抓**真实浏览器
//     合成像素**，写 PNG、算 sha256——不是 DOM 镜像计数、不是伪造 PNG；
//   - 原生输入：page.mouse.click / page.keyboard 走 CDP Input 域，触发浏览器原生
//     命中测试 → 真实 DOM 事件 → wasm gxweb 回投场景树（native-translation 链路），
//     绝不直接往场景树派发合成事件冒充；
//   - 任一能力不可用（浏览器缺失/wasm 未就绪）明确失败，不静默降级。
//
// 协议：stdin 逐行 JSON 命令，stdout 逐行 JSON 响应（单行，便于 Go 侧 bufio 读取）。
// 命令：
//   {"cmd":"open","url":"http://127.0.0.1:PORT/","viewport":{"width":800,"height":600}}
//   {"cmd":"screenshot","path":"/tmp/x.png"}
//   {"cmd":"click","x":100,"y":50}
//   {"cmd":"dblclick","x":100,"y":50}
//   {"cmd":"key","key":"Enter"}
//   {"cmd":"type","selector":"[data-gx-id]","value":"abc"}
//   {"cmd":"events"}                     → 读 window.__gxEvents
//   {"cmd":"eval","expr":"..."}          → page.evaluate
//   {"cmd":"close"}
//
// 运行：NODE_PATH=$(npm root -g) node cdp_probe.mjs

import { createRequire } from "node:module";
import fs from "node:fs";
import path from "node:path";
import crypto from "node:crypto";
import readline from "node:readline";

const require = createRequire(import.meta.url);
let chromium = null;
try {
  ({ chromium } = require("playwright"));
} catch (e) {
  process.stdout.write(
    JSON.stringify({ ok: false, error: "playwright 未安装（NODE_PATH 须含全局 node_modules）: " + e.message }) + "\n"
  );
  process.exit(1);
}

let browser = null;
let page = null;

async function handle(cmd) {
  switch (cmd.cmd) {
    case "open": {
      if (browser) await browser.close();
      browser = await chromium.launch({ headless: true, args: ["--no-sandbox"] });
      page = await browser.newPage({
        viewport: {
          width: cmd.viewport?.width || 800,
          height: cmd.viewport?.height || 600,
        },
        deviceScaleFactor: 1,
      });
      await page.goto(cmd.url, { waitUntil: "load", timeout: 20000 });
      await page.waitForFunction(() => window.__gxReady === true, { timeout: 20000 });
      const initErr = await page.evaluate(() => window.__gxError || "");
      if (initErr) throw new Error("wasm 初始化错误: " + initErr);
      return { ok: true, backend: "chromium-cdp", url: cmd.url };
    }
    case "screenshot": {
      if (!page) throw new Error("未 open");
      if (!cmd.path) throw new Error("screenshot 缺 path");
      // page.screenshot 走 CDP Page.captureScreenshot：真实浏览器合成像素。
      const buf = await page.screenshot({ type: "png", animations: "disabled" });
      fs.mkdirSync(path.dirname(cmd.path), { recursive: true });
      fs.writeFileSync(cmd.path, buf);
      const sha256 = crypto.createHash("sha256").update(buf).digest("hex");
      return { ok: true, path: cmd.path, sha256, bytes: buf.length, mode: "browser-cdp" };
    }
    case "click": {
      if (!page) throw new Error("未 open");
      // CDP Input.dispatchMouseEvent：浏览器原生命中测试 → DOM click → wasm handler。
      await page.mouse.click(Number(cmd.x) || 0, Number(cmd.y) || 0);
      return { ok: true, input_path: "native-translation", x: cmd.x, y: cmd.y };
    }
    case "dblclick": {
      if (!page) throw new Error("未 open");
      await page.mouse.dblclick(Number(cmd.x) || 0, Number(cmd.y) || 0);
      return { ok: true, input_path: "native-translation", x: cmd.x, y: cmd.y };
    }
    case "key": {
      if (!page) throw new Error("未 open");
      await page.keyboard.press(String(cmd.key || ""));
      return { ok: true, input_path: "native-translation", key: cmd.key };
    }
    case "type": {
      if (!page) throw new Error("未 open");
      if (!cmd.selector) throw new Error("type 缺 selector");
      await page.fill(cmd.selector, String(cmd.value || ""));
      return { ok: true, input_path: "native-translation", selector: cmd.selector };
    }
    case "events": {
      if (!page) throw new Error("未 open");
      const events = await page.evaluate(() => JSON.parse(JSON.stringify(window.__gxEvents || {})));
      return { ok: true, events };
    }
    case "eval": {
      if (!page) throw new Error("未 open");
      const value = await page.evaluate(String(cmd.expr || "null"));
      return { ok: true, value };
    }
    case "close": {
      if (browser) await browser.close();
      browser = null;
      page = null;
      // 响应写出后立即退出，避免 Go 侧 Wait 阻塞。
      setTimeout(() => process.exit(0), 20);
      return { ok: true };
    }
    default:
      throw new Error("未知命令: " + cmd.cmd);
  }
}

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
// readline 的 line 事件不等待 async handler；必须串行化，否则 screenshot 会在 open 完成前执行。
let chain = Promise.resolve();
rl.on("line", (line) => {
  if (!line.trim()) return;
  chain = chain.then(async () => {
    let out;
    try {
      const cmd = JSON.parse(line);
      out = await handle(cmd);
    } catch (e) {
      out = { ok: false, error: String(e && e.message ? e.message : e) };
    }
    process.stdout.write(JSON.stringify(out) + "\n");
  });
});

process.on("SIGTERM", async () => {
  if (browser) await browser.close();
  process.exit(0);
});
