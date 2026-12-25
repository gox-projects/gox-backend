# gox-backend

GoX 的渲染后端实现仓。与原单体仓拆分后，和 [gox-core](https://github.com/robertpanvip/gox-core)（编译器 / 运行时）、[gox-sample](https://github.com/robertpanvip/gox-sample)（命令行工具 / 平台示例）共同构成三仓布局。

## 目录结构

```
gox-backend/
├── rust/        Rust 后端（Go cgo Adapter + Rust Runtime + Wire 协议）
│   ├── go/          module gox-backend-rust（Go Adapter）
│   ├── rust/        Rust staticlib（libgxbackend_rust）
│   └── android/     module gox-backend-android（Android/V2 能力层）
├── skia/        Skia 后端（module gox-backend-skia）
├── web/         Web/wasm 后端（module gox-backend-web）
├── gpu/         GPU 抽象（gx_gpu，Rust crate）
├── third_party/skia/  Skia 绑定（module gox-skia）
├── testdata/threeway/ 三端一致性用例（skia/web/rust 共享）
└── scripts/           threeway-parity.sh 三端一致性校验
```

各后端只依赖 `gox-core` 的 `app.Backend` 契约，core 对后端零编译依赖。

## 后端角色（三端定位，文档与回归矩阵一致）

| 后端 | 定位 | 回归职责 |
|---|---|---|
| **Rust/wgpu**（`rust/` + `gpu/`） | **主要生产渲染 + GPU 回归**。`app.Use(rb.NewBackend())` 是桌面 app 与 probe/离屏自动化的主路径；无硬件 GPU 时由 Mesa llvmpipe 软件模拟，仍是同一套 WGSL 管线。 | 四级一致性（L1 行为 / L2 布局 / L3 视觉 / L4 性能）主后端；`threeway-parity.sh` 成员 |
| **Skia**（`skia/`） | **CPU Raster 参考渲染 + 独立验证**。`skia/offscreen_driver.go` 实现完整 `AppDriver`，可经真实 `app.Render()` 跑真实 GX 应用（声明式探针 `gox-probe snapshot/run`）；在 Skia/Yoga 与 Rust/Taffy 两套不同布局引擎上做交叉校验。 | **`threeway-parity.sh` 正式回归成员**（rect/text-dy/order/hit 语义一致性）；非生产桌面渲染后端 |
| **Web/wasm**（`web/`） | **浏览器平台 + DOM Mirror 验证**。 | `threeway-parity.sh` 成员；浏览器 DOM/Canvas 镜像一致性 |

> "Skia 是 CPU 参考后端、Rust 是生产后端"指的是**生产渲染职责**，不表示 Skia 不参与回归——恰恰相反，Skia 是三端一致性矩阵的正式成员，用独立渲染栈（CPU raster + Yoga）验证 Rust（GPU + Taffy）的语义正确性。此前"Skia 不是第二套回归后端"的表述与 `threeway-parity.sh` 及真实 `AppDriver` 实现不符，已更正。

三端能力矩阵、Offscreen 模式与已知边界见 [gox-probe README](https://github.com/robertpanvip/gox-sample/blob/main/cmd/gox-probe/README.md)；三端一致性用例为 `testdata/threeway/cases.json`，运行 `bash scripts/threeway-parity.sh`。

## 仓库布局与 Go Module 发布

三仓本地开发需相邻放置（同一父目录下），`go.mod` 用相对路径 `replace` 互相引用：

```
<parent>/
├── gox-core/       编译器 / 运行时 / 组件库
├── gox-backend/    ← 本仓（渲染后端）
└── gox-sample/     命令行工具 / 平台示例
```

### 两种依赖模式（不可混用）

| 模式 | gox-core 依赖写法 | 适用 |
|---|---|---|
| **本地三仓开发** | `require github.com/robertpanvip/gox-core v0.0.0` + `replace => ../../gox-core` | 三仓相邻、源码联调（当前仓库状态） |
| **正式发布** | `require github.com/robertpanvip/gox-core vX.Y.Z`（真实已发布版本），**无 replace** | 用户通过 `go get` 安装 Backend 模块 |

> **为什么不继承 replace**：Go 不会继承依赖模块里的 `replace` 指令——它只在主模块（consumer）的 go.mod 生效。因此若把带 `v0.0.0 + 相对 replace` 的 go.mod 发出去，`go get` 安装 Backend 的用户既拿不到那个不存在于 proxy 的 `v0.0.0`，也不会执行仓库里的相对 replace，依赖解析直接失败。

### 发布前必检（强制）

发布任何 Go 模块前运行发布就绪检查，确保最终 go.mod 不含本地占位版本/相对 replace：

```bash
bash scripts/check-release-gomod.sh          # 检查本仓所有依赖 gox-core 的 go.mod
bash scripts/check-release-gomod.sh rust/go  # 也可只检查指定目录
```

发现 `v0.0.0` 或相对 replace 时脚本退出码 1、拒绝发布。发布流程：
1. 先把 gox-core 的对应版本 tag 推到 Go proxy（确认 `go list -m github.com/robertpanvip/gox-core@vX.Y.Z` 可解析）；
2. 将各模块 `require` 升级到该版本、删除相对 `replace`；
3. `go mod tidy && go build ./... && bash scripts/check-release-gomod.sh` 全绿后才打 tag 发布。

> `rust/go` 的正式发布模块使用真实 `gox-core` 版本且不含相对 `replace`；本地联调仍由根 `go.work` 或消费项目的 replace 完成。

## 使用预编译 Rust 后端（无需 Rust）

正式用户无需安装 Rust toolchain，也无需执行 `cargo build`。先 checkout 本仓，再运行一条命令下载当前平台的静态库：

```bash
bash scripts/install-rust-prebuilt.sh
# 可选：固定到某个正式版本（不设置则自动选择最新 rust-v* Release）
GX_RUST_VERSION=rust-v0.5.1 bash scripts/install-rust-prebuilt.sh
```

脚本会下载 GitHub Release 资产、校验 SHA256，并安装到 cgo 期望的 `rust/rust/target/release/`。支持 Linux x86_64、macOS arm64、Windows x86_64，以及 Android arm64/x86_64。Linux 仍需 GTK3、C 编译器和 pkg-config。

## 构建与测试

源码开发需 Go 1.27+ 与 Rust toolchain；使用预编译产物时不需 Rust。

```bash
make build        # 编译 Rust 静态库 + 校验各 Go 模块
make test         # 各 Go 模块测试（需先 build 产出静态库）
make test-rust    # Rust crate 测试
make build-rust   # 仅编译 Rust 静态库
```

Rust 静态库构建后需剥离 LLVM bitcode section（Go 1.24+ 的 cgo 安全检查要求），`rust/rust/build.sh` 已自动处理。

三端一致性校验（Web / Skia / Rust）：

```bash
bash scripts/threeway-parity.sh
```

## 截屏 / 标注 / 识别能力（PixPin 类应用底座）

在「把 GX 场景渲染成窗口」之外，后端补齐了「采集桌面已有像素与全局输入 → 编辑 → 识别 → 录制」的完整能力链，供截图、贴图、长截图、OCR、录屏类应用消费。**Go API 统一在 `rust/go` 包**（`import rb "github.com/gox-projects/gox-backend/rust/go"`）：

| 能力 | Go API | Rust C ABI / 平台实现 |
|---|---|---|
| 屏幕/窗口抓屏 | `CaptureScreens()` `ListWindows()` `CaptureScreenRect(x,y,w,h)` `CaptureWindow(id)` `EncodeCapturePNG(img)` | `gx_capture_screen_rgba` / `gx_capture_window_rgba` / `gx_window_list`；Win32 BitBlt+PrintWindow、macOS CoreGraphics、Linux X11 |
| 取色 / 滤镜 / 标注 | `ColorAt(img,x,y,fmt)` `ParseColor(s)` `ApplyFilter(img,rect,kind,param)` `DrawAnnotations(img,json)` | `gx_color_at` / `gx_filter_apply`（马赛克/模糊/聚光灯）/ `gx_annotate_draw`（矩形/椭圆/线/箭头/画笔）；纯 Rust 三端一致 |
| 全局鼠标/键盘流 | `SetGlobalInputHandler(fn)` `StartGlobalInput()` `PumpGlobalInput()` `StopGlobalInput()` | `gx_global_input_*`；Win32 WH_MOUSE_LL/WH_KEYBOARD_LL、macOS CGEventTap、Linux XRecord(Xtst) |
| 二维码识别 | `DetectBarcodes(img)` `RenderQRCode(s,size)` | 纯 Go gozxing，支持一图多码 |
| 离线 OCR | `RecognizeText(img, lang)` | 平台原生：Linux tesseract CLI / macOS Vision / Windows Media.Ocr WinRT，均返回词级 bbox 与置信度 |
| 录屏编码 | `NewScreenRecorder(cfg)` `Start/Stop` `EncodeFrames(frames,cfg)` | Go 编排 ffmpeg：MP4 / GIF / WebP，支持区域与帧率 |

平台权限：macOS 抓屏需 TCC「屏幕录制」授权、全局输入需「辅助功能」授权；Linux 需 X11（抓屏用 libX11，全局输入用 libXtst）与 `tesseract`（OCR）；Windows 无需额外授权。所有新增 C ABI 均经 `ffi_guard!` 兜底 panic，堆缓冲配 `*_free` 释放；`gx_global_input_pump` 与 `gx_platform_pump` 一样由宿主主循环轮询驱动，回调在 pump 线程派发。

## 子模块文档

- [Rust 后端协议](rust/PROTOCOL.md) · [Rust 后端基准](rust/BENCHMARK.md)
- [Skia 后端](skia/README.md) · [GPU 抽象](gpu/README.md)
