// run.mjs：用真实 Chromium 跑 GoX Web 后端全量事件 E2E。
//
// 前置：已在 web/ 下编译好 e2e/e2e.wasm，并把 wasm_exec.js 拷入 e2e/。
// 运行：NODE_PATH=$(npm root -g) node e2e/run.mjs
//
// 覆盖 native 测试无法触及的 mapFiredEvent（js&&wasm）字段提取逻辑：
// 在浏览器里派发真实 DOM 事件，读回 wasm handler 捕获的字段做断言。

import http from "node:http";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { createRequire } from "node:module";

const require = createRequire(import.meta.url);
const { chromium } = require("playwright");

const here = path.dirname(fileURLToPath(import.meta.url));
const PORT = 18765;

const MIME = {
  ".html": "text/html; charset=utf-8",
  ".js": "application/javascript; charset=utf-8",
  ".wasm": "application/wasm",
};

const server = http.createServer((req, res) => {
  let p = req.url.split("?")[0];
  if (p === "/") p = "/index.html";
  const file = path.join(here, path.normalize(p));
  if (!file.startsWith(here)) {
    res.writeHead(403).end();
    return;
  }
  fs.readFile(file, (err, data) => {
    if (err) {
      res.writeHead(404).end("not found: " + p);
      return;
    }
    res.writeHead(200, { "Content-Type": MIME[path.extname(file)] || "application/octet-stream" });
    res.end(data);
  });
});

function assert(cond, msg) {
  if (!cond) throw new Error("ASSERT FAILED: " + msg);
}

function approx(a, b, tol = 1e-3) {
  return Math.abs(Number(a) - Number(b)) <= tol;
}

async function main() {
  await new Promise((resolve) => server.listen(PORT, "127.0.0.1", resolve));
  const browser = await chromium.launch({ headless: true, args: ["--no-sandbox"] });
  const page = await browser.newPage();
  const errors = [];
  page.on("pageerror", (e) => errors.push(String(e)));
  page.on("console", (m) => {
    if (m.type() === "error") errors.push("console: " + m.text());
  });

  let failures = 0;
  let checks = 0;
  const check = (cond, msg) => {
    checks++;
    if (!cond) {
      failures++;
      console.error("  ✗ " + msg);
    } else {
      console.log("  ✓ " + msg);
    }
  };

  try {
    await page.goto(`http://127.0.0.1:${PORT}/index.html`);
    await page.waitForFunction(() => window.__gxReady === true, { timeout: 15000 });

    const initErr = await page.evaluate(() => window.__gxError || "");
    assert(initErr === "", "wasm 初始化错误: " + initErr);

    // 等待目标 DOM 元素挂载（场景树 Draw 完成）。元素可能是 0 尺寸，用 attached 即可。
    await page.waitForSelector("[data-gx-id]", { state: "attached", timeout: 5000 });

    // 读取捕获结果的助手：派发后读 window.__gxEvents[name]（JSON 字符串）。
    const captured = async (name) => {
      const raw = await page.evaluate((n) => window.__gxEvents[n] || "", name);
      return raw ? JSON.parse(raw) : null;
    };

    // ---- 拖放：DragEvent + DataTransfer ----
    console.log("\n[drag/drop]");
    await page.evaluate(() => {
      const el = document.querySelector("[data-gx-id]");
      const dt = new DataTransfer();
      dt.setData("text/plain", '{"text":"payload"}');
      el.dispatchEvent(new DragEvent("drop", { bubbles: true, dataTransfer: dt }));
    });
    let ev = await captured("onDrop");
    check(ev !== null, "onDrop handler 被触发");
    check(ev && ev.data.dataTransfer === '{"text":"payload"}',
      `dataTransfer 提取正确 (got: ${ev && JSON.stringify(ev.data.dataTransfer)})`);
    check(ev && ev.type === "drop", `Type=drop (got: ${ev && ev.type})`);

    // ---- 剪贴板：ClipboardEvent + clipboardData ----
    console.log("\n[clipboard]");
    await page.evaluate(() => {
      const el = document.querySelector("[data-gx-id]");
      const dt = new DataTransfer();
      dt.setData("text/plain", "paste-me");
      const ce = new ClipboardEvent("paste", { bubbles: true });
      // Chromium 下通过构造参数或 defineProperty 注入 clipboardData。
      Object.defineProperty(ce, "clipboardData", { value: dt });
      el.dispatchEvent(ce);
    });
    ev = await captured("onPaste");
    check(ev !== null, "onPaste handler 被触发");
    check(ev && ev.data.clipboardData === "paste-me",
      `clipboardData 提取正确 (got: ${ev && JSON.stringify(ev.data.clipboardData)})`);

    // ---- 动画：AnimationEvent ----
    console.log("\n[animation]");
    await page.evaluate(() => {
      const el = document.querySelector("[data-gx-id]");
      el.dispatchEvent(new AnimationEvent("animationend", {
        bubbles: true, animationName: "fade", elapsedTime: 1.5, pseudoElement: "::before",
      }));
    });
    ev = await captured("onAnimationEnd");
    check(ev !== null, "onAnimationEnd handler 被触发");
    check(ev && ev.data.animationName === "fade", `animationName 提取 (got: ${ev && ev.data.animationName})`);
    check(ev && approx(ev.data.elapsedTime, 1.5), `elapsedTime 提取 (got: ${ev && ev.data.elapsedTime})`);
    check(ev && ev.data.pseudoElement === "::before", `pseudoElement 提取 (got: ${ev && ev.data.pseudoElement})`);

    // ---- 过渡：TransitionEvent ----
    console.log("\n[transition]");
    await page.evaluate(() => {
      const el = document.querySelector("[data-gx-id]");
      el.dispatchEvent(new TransitionEvent("transitionend", {
        bubbles: true, propertyName: "opacity", elapsedTime: 0.3, pseudoElement: "",
      }));
    });
    ev = await captured("onTransitionEnd");
    check(ev !== null, "onTransitionEnd handler 被触发");
    check(ev && ev.data.propertyName === "opacity", `propertyName 提取 (got: ${ev && ev.data.propertyName})`);
    check(ev && approx(ev.data.elapsedTime, 0.3), `elapsedTime 提取 (got: ${ev && ev.data.elapsedTime})`);

    // ---- 媒体：普通 Event + target 上挂媒体属性 ----
    console.log("\n[media]");
    await page.evaluate(() => {
      const el = document.querySelector("[data-gx-id]");
      Object.defineProperty(el, "currentTime", { value: 12, configurable: true });
      Object.defineProperty(el, "duration", { value: 100, configurable: true });
      Object.defineProperty(el, "volume", { value: 0.7, configurable: true });
      Object.defineProperty(el, "muted", { value: true, configurable: true });
      el.dispatchEvent(new Event("timeupdate", { bubbles: true }));
    });
    ev = await captured("onTimeUpdate");
    check(ev !== null, "onTimeUpdate handler 被触发");
    check(ev && approx(ev.data.currentTime, 12), `currentTime 提取 (got: ${ev && ev.data.currentTime})`);
    check(ev && approx(ev.data.duration, 100), `duration 提取 (got: ${ev && ev.data.duration})`);
    check(ev && approx(ev.data.volume, 0.7), `volume 提取 (got: ${ev && ev.data.volume})`);
    check(ev && ev.data.muted === true, `muted 提取 (got: ${ev && ev.data.muted})`);

    // ---- 合成输入：CompositionEvent ----
    console.log("\n[composition]");
    await page.evaluate(() => {
      const el = document.querySelector("[data-gx-id]");
      el.dispatchEvent(new CompositionEvent("compositionupdate", {
        bubbles: true, data: "你好",
      }));
    });
    ev = await captured("onCompositionUpdate");
    check(ev !== null, "onCompositionUpdate handler 被触发");
    check(ev && ev.data.compositionData === "你好",
      `compositionData 提取 (got: ${ev && JSON.stringify(ev.data.compositionData)})`);

    // ---- 可见性：document 级 visibilitychange ----
    console.log("\n[lifecycle]");
    await page.evaluate(() => {
      Object.defineProperty(document, "visibilityState", { value: "hidden", configurable: true });
      document.dispatchEvent(new Event("visibilitychange"));
    });
    ev = await captured("onVisibilityChange");
    check(ev !== null, "onVisibilityChange 全局 handler 被触发");
    check(ev && ev.data.visibilityState === "hidden",
      `visibilityState 提取 (got: ${ev && ev.data.visibilityState})`);

    // ---- 页面显示：PageTransitionEvent persisted ----
    await page.evaluate(() => {
      window.dispatchEvent(new PageTransitionEvent("pageshow", { persisted: true }));
    });
    ev = await captured("onPageShow");
    check(ev !== null, "onPageShow 全局 handler 被触发");
    check(ev && ev.data.persisted === true, `persisted 提取 (got: ${ev && ev.data.persisted})`);

    // ---- 回归：wheel / key / pointer（多词事件小写名注册）----
    console.log("\n[regression core events]");
    await page.evaluate(() => {
      const el = document.querySelector("[data-gx-id]");
      el.dispatchEvent(new WheelEvent("wheel", { bubbles: true, deltaX: 10, deltaY: -20, deltaMode: 1 }));
    });
    ev = await captured("onWheel");
    check(ev && approx(ev.data.deltaX, 10) && approx(ev.data.deltaY, -20) && ev.data.deltaMode === 1,
      `wheel 字段 (got: ${ev && JSON.stringify(ev.data)})`);

    await page.evaluate(() => {
      const el = document.querySelector("[data-gx-id]");
      el.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, key: "a", code: "KeyA", repeat: true }));
    });
    ev = await captured("onKeyDown");
    check(ev && ev.data.code === "KeyA" && ev.data.repeat === true,
      `key 字段 (got: ${ev && JSON.stringify(ev.data)})`);

    await page.evaluate(() => {
      const el = document.querySelector("[data-gx-id]");
      el.dispatchEvent(new PointerEvent("pointerdown", {
        bubbles: true, pointerId: 7, pointerType: "pen", pressure: 0.5, isPrimary: true,
      }));
    });
    ev = await captured("onPointerDown");
    check(ev && ev.data.pointerType === "pen" && approx(ev.data.pressure, 0.5) && ev.data.isPrimary === true,
      `pointer 字段 (got: ${ev && JSON.stringify(ev.data)})`);

    if (errors.length) {
      console.error("\n页面错误:");
      for (const e of errors) console.error("  " + e);
      failures += errors.length;
    }
  } finally {
    await browser.close();
    server.close();
  }

  console.log(`\n结果: ${checks - failures}/${checks} 通过, ${failures} 失败`);
  if (failures > 0) process.exit(1);
}

main().catch((e) => {
  console.error(e);
  server.close();
  process.exit(1);
});
