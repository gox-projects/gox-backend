# Web 后端浏览器 E2E（全量事件字段）

这套 E2E 在**真实 Chromium** 里运行 `gxweb` 的 wasm 构建，派发真实 DOM 事件，
验证 `mapFiredEvent`（`dom_js.go`，构建标签 `js && wasm`）的字段提取逻辑。
native 单测用的是 `memDriver`，无法执行这段 wasm 专有代码——这是本 E2E 存在的理由。

## 前置

- Go（官方发行版自带 js/wasm target）
- Node.js + 全局 playwright（含 Chromium）：

  ```bash
  npm i -g playwright
  npx playwright install chromium
  ```

## 运行

任意目录下执行：

```bash
bash web/e2e/run.sh
```

脚本会：编译 wasm 探针 → 拷贝 `wasm_exec.js` → 启动本地 HTTP server 与 Chromium
→ 派发事件 → 断言字段 → 打印 `N/N 通过`。失败时以非零码退出。

## 覆盖

- 新增全量事件族的字段提取：拖放 `dataTransfer`、剪贴板 `clipboardData`、
  动画 `animationName`/`elapsedTime`/`pseudoElement`、过渡 `propertyName`、
  媒体 `currentTime`/`duration`/`volume`/`muted`、合成输入 `compositionData`、
  文档生命周期 `visibilityState`/`persisted`（全局事件链路）。
- 核心事件回归：`wheel`/`key`/`pointer` 的多词小写 DOM 名注册与字段映射。

## 结构

- `main.go`（`js && wasm`）：渲染带各事件 handler 的场景树，把捕获字段写回 `window.__gxEvents`。
- `index.html`：加载 wasm 的最小挂载页。
- `run.mjs`：playwright 驱动，派发事件并断言。
- `run.sh`：一键编译+运行。`e2e.wasm` / `wasm_exec.js` 为生成产物，已 gitignore。
