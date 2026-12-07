package rustbackend

// 桌面平台能力的 Rust 后端实现 + 向 gox-core/platform 的注册。
//
// 分层：
//   - 需要原生窗口/系统集成的能力（窗口控制、剪贴板图片、屏幕、快捷键、
//     托盘、菜单、消息对话框）→ 走 Rust C ABI（见 ffi.go 包装）。
//   - 进程应用型能力（通知、Shell、自启动、更新器、状态持久化、环境信息）
//     → 本文件用系统命令 + 标准库实现，零新增静态库依赖。
//
// 注册入口：Backend.InitBackend() 调 RegisterPlatform()，进程级一次。

import (
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"runtime"
	"sort"
	"strings"
	"sync"
	"unsafe"

	"github.com/robertpanvip/gox-core/platform"
)

// leaseActiveWindow 返回当前活跃窗口的 C 句柄及租约释放函数（P0 UAF 修复）。
// 单窗口场景恒为唯一窗口；多窗口场景取 regKey 最大者（最近创建，确定性的
// 「活跃窗口」定义）。
//
// 审查 P1：旧实现 `for range windows { last = w }` 依赖 Go map 的随机遍历顺序，
// 多窗口下平台全局控制 API（SetTitle/SetSize/...）会随机作用到任意窗口——
// 同一段代码两次运行可能操作不同窗口。现改为按单调 regKey 取最大者，行为确定。
// 另：gox-core 的 Host 已按 Capabilities.MultiWindow 拒绝 Rust/GPUI 后端多开，
// 正常路径下本函数恒返回唯一窗口；此处确定性选择是防御性兜底（如直接注入
// Window、绕过 Host 的诊断/测试路径）。
//
// 调用方【必须】在操作完成后调用 done()，且所有 cgo 调用须在两者之间完成——
// 这保证 Close 的 destroy 会等待本操作结束。句柄 nil 时 done 仍必须调用（空实现）。
// 锁序：windowsMu → leaseMu → mu，与 Close 不冲突（Close 持 leaseMu 写锁时
// 不取 windowsMu，直到 destroy 完成后才注销注册表）。
func leaseActiveWindow() (unsafe.Pointer, func()) {
	noop := func() {}
	windowsMu.Lock()
	last := pickActiveWindow(windows)
	windowsMu.Unlock()
	if last == nil {
		return nil, noop
	}
	h, ok := last.leaseHandle()
	if !ok {
		return nil, noop
	}
	return h, last.releaseLease
}

// pickActiveWindow 从注册表确定性地选「活跃窗口」= regKey 最大者（最近创建）。
// 调用方须持有 windowsMu。独立成纯函数便于单测确定性（审查 P1）。
func pickActiveWindow(regs map[uintptr]*Window) *Window {
	var last *Window
	var maxKey uintptr
	for key, w := range regs {
		if last == nil || key > maxKey {
			last, maxKey = w, key
		}
	}
	return last
}

// ---- 1. 窗口运行时控制 ----

type nativeWindowCtl struct{}

func (nativeWindowCtl) SetTitle(title string) error {
	h, done := leaseActiveWindow()
	defer done()
	if h == nil || !cWinSetTitle(h, title) {
		return errors.New("rustbackend: SetTitle 失败")
	}
	return nil
}
func (nativeWindowCtl) SetSize(w, ht int) error {
	h, done := leaseActiveWindow()
	defer done()
	if h == nil || !cWinSetSize(h, w, ht) {
		return errors.New("rustbackend: SetSize 失败")
	}
	return nil
}
func (nativeWindowCtl) SetPosition(x, y int) error {
	h, done := leaseActiveWindow()
	defer done()
	if h == nil || !cWinSetPosition(h, x, y) {
		return errors.New("rustbackend: SetPosition 失败")
	}
	return nil
}
func (nativeWindowCtl) GetBounds() (x, y, w, h int, err error) {
	handle, done := leaseActiveWindow()
	defer done()
	if handle == nil {
		return 0, 0, 0, 0, errors.New("rustbackend: 无活跃窗口")
	}
	x, y, w, h, ok := cWinGetBounds(handle)
	if !ok {
		return 0, 0, 0, 0, errors.New("rustbackend: GetBounds 失败")
	}
	return
}
func (nativeWindowCtl) Maximize() error {
	h, done := leaseActiveWindow()
	defer done()
	if h != nil && cWinMaximize(h) {
		return nil
	}
	return errors.New("rustbackend: Maximize 失败")
}
func (nativeWindowCtl) Minimize() error {
	h, done := leaseActiveWindow()
	defer done()
	if h != nil && cWinMinimize(h) {
		return nil
	}
	return errors.New("rustbackend: Minimize 失败")
}
func (nativeWindowCtl) Restore() error {
	h, done := leaseActiveWindow()
	defer done()
	if h != nil && cWinRestore(h) {
		return nil
	}
	return errors.New("rustbackend: Restore 失败")
}
func (nativeWindowCtl) SetFullscreen(on bool) error {
	h, done := leaseActiveWindow()
	defer done()
	if h != nil && cWinFullscreen(h, on) {
		return nil
	}
	return errors.New("rustbackend: SetFullscreen 失败")
}
func (nativeWindowCtl) Center() error {
	h, done := leaseActiveWindow()
	defer done()
	if h != nil && cWinCenter(h) {
		return nil
	}
	return errors.New("rustbackend: Center 失败")
}

// ---- 2. 剪贴板增强（图片 / HTML；文本复用已有的 ClipboardGet/Set） ----

type nativeClipboard struct{}

func (nativeClipboard) Text() (string, error) { return ClipboardGet(), nil }
func (nativeClipboard) SetText(t string) error {
	if !ClipboardSet(t) {
		return errors.New("rustbackend: 剪贴板不可用")
	}
	return nil
}
func (nativeClipboard) Image() ([]byte, error) {
	png, ok := cClipboardGetImage()
	if !ok {
		return nil, platform.ErrUnsupported
	}
	return png, nil
}
func (nativeClipboard) SetImage(png []byte) error {
	if !cClipboardSetImage(png) {
		return errors.New("rustbackend: 写剪贴板图片失败")
	}
	return nil
}
func (nativeClipboard) HTML() (string, string, error) {
	// arboard 的 HTML 支持有限，本轮走系统命令读取（macOS pbpaste -Prefer html 等）。
	return htmlClipboardRead()
}
func (nativeClipboard) SetHTML(html, plain string) error {
	return htmlClipboardWrite(html, plain)
}
func (nativeClipboard) Clear() error {
	// 写空文本等效清空（各平台通用）。
	if !ClipboardSet("") {
		return errors.New("rustbackend: 清空剪贴板失败")
	}
	return nil
}

// ---- 3. 屏幕信息 ----

type nativeScreen struct{}

type screenWire struct {
	ID          string        `json:"id"`
	Name        string        `json:"name"`
	Bounds      platform.Rect `json:"bounds"`
	ScaleFactor float64       `json:"scaleFactor"`
	Primary     bool          `json:"primary"`
}

func (nativeScreen) All() ([]platform.ScreenInfo, error) {
	h, done := leaseActiveWindow()
	j := cScreenList(h)
	done()
	if j == "" {
		return nil, platform.ErrUnsupported
	}
	var wire []screenWire
	if err := json.Unmarshal([]byte(j), &wire); err != nil {
		return nil, err
	}
	out := make([]platform.ScreenInfo, 0, len(wire))
	for _, w := range wire {
		out = append(out, platform.ScreenInfo{
			ID: w.ID, Name: w.Name, Bounds: w.Bounds,
			ScaleFactor: w.ScaleFactor, Primary: w.Primary,
		})
	}
	sort.Slice(out, func(i, j int) bool {
		if out[i].Primary != out[j].Primary {
			return out[i].Primary
		}
		return out[i].ID < out[j].ID
	})
	return out, nil
}
func (nativeScreen) Primary() (platform.ScreenInfo, error) {
	all, err := nativeScreen{}.All()
	if err != nil {
		return platform.ScreenInfo{}, err
	}
	for _, s := range all {
		if s.Primary {
			return s, nil
		}
	}
	if len(all) > 0 {
		return all[0], nil
	}
	return platform.ScreenInfo{}, platform.ErrUnsupported
}
func (nativeScreen) Nearest(p platform.Point) (platform.ScreenInfo, error) {
	all, err := nativeScreen{}.All()
	if err != nil {
		return platform.ScreenInfo{}, err
	}
	var best platform.ScreenInfo
	bestDist := 1e18
	for _, s := range all {
		dx := s.Bounds.X - p.X
		dy := s.Bounds.Y - p.Y
		if p.X >= s.Bounds.X && p.X <= s.Bounds.X+s.Bounds.Width && p.Y >= s.Bounds.Y && p.Y <= s.Bounds.Y+s.Bounds.Height {
			return s, nil
		}
		d := dx*dx + dy*dy
		if d < bestDist {
			bestDist = d
			best = s
		}
	}
	if bestDist < 1e18 {
		return best, nil
	}
	return platform.ScreenInfo{}, platform.ErrUnsupported
}
func (nativeScreen) DIPToPhysical(p platform.Point) (platform.Point, error) {
	s, err := nativeScreen{}.Nearest(p)
	if err != nil {
		return p, err
	}
	k := s.ScaleFactor
	if k <= 0 {
		k = 1
	}
	return platform.Point{X: p.X * k, Y: p.Y * k}, nil
}
func (nativeScreen) PhysicalToDIP(p platform.Point) (platform.Point, error) {
	s, err := nativeScreen{}.Nearest(platform.Point{X: p.X, Y: p.Y})
	if err != nil {
		return p, err
	}
	k := s.ScaleFactor
	if k <= 0 {
		k = 1
	}
	return platform.Point{X: p.X / k, Y: p.Y / k}, nil
}

// ---- 4. 消息对话框 ----

type nativeDialog struct{}

func (nativeDialog) OpenFile(opts platform.OpenOptions) ([]string, error) {
	return (&NativeFileDialog{}).OpenFile(platformFileOptions(opts))
}
func (nativeDialog) SaveFile(opts platform.SaveOptions) (string, error) {
	// 保存对话框：借用 zenity --save-dialog / osascript / PowerShell。
	return saveFileOS(opts)
}
func (nativeDialog) Message(opts platform.MessageOptions) (int, error) {
	lv := int(opts.Level)
	ok := cDialogMessage(opts.Title, opts.Message, lv)
	if !ok {
		return -1, nil
	} // 用户取消
	return 0, nil
}

// ---- 5. 全局快捷键（状态与事件分发见 platform_events.go） ----

type nativeShortcut struct{}

func (nativeShortcut) Register(acc string, fn func()) error {
	norm := normalizeAccelerator(acc)
	if !cHotkeyRegister(norm) {
		return fmt.Errorf("rustbackend: 注册快捷键失败: %s", acc)
	}
	registerHotkeyHandler(norm, fn)
	return nil
}
func (nativeShortcut) Unregister(acc string) error {
	norm := normalizeAccelerator(acc)
	unregisterHotkeyHandler(norm)
	if !cHotkeyUnregister(norm) {
		return fmt.Errorf("rustbackend: 注销快捷键失败: %s", acc)
	}
	return nil
}
func (nativeShortcut) Clear() {
	cHotkeyClear()
	clearHotkeyHandlers()
}

// ---- 6. 托盘 + 菜单（JSON 序列化菜单树 → Rust） ----

type nativeTray struct{}

func (nativeTray) SetIcon(png []byte) error {
	rgba, w, h, err := decodePNGToRGBA(png)
	if err != nil {
		return err
	}
	return trayCreate(rgba, w, h, "", "[]")
}
func (nativeTray) SetTitle(title string) error {
	return trayCreate(nil, 0, 0, title, "[]")
}
func (nativeTray) SetMenu(items []platform.MenuItem) error {
	j, err := json.Marshal(menuItemsToWire(items))
	if err != nil {
		return err
	}
	return trayCreate(nil, 0, 0, "", string(j))
}
func (nativeTray) OnTrayClick(fn func()) error {
	setTrayClickHandler(fn)
	return nil
}
func (nativeTray) Destroy() error {
	cTrayDestroy()
	return nil
}

type nativeMenu struct{}

func (nativeMenu) SetApplicationMenu(items []platform.MenuItem) error {
	j, err := json.Marshal(menuItemsToWire(items))
	if err != nil {
		return err
	}
	if !cMenuSetApp(string(j)) {
		return errors.New("rustbackend: 设置应用菜单失败")
	}
	installAppMenuHandlers(items)
	return nil
}
func (nativeMenu) ShowContextMenu(items []platform.MenuItem, at platform.Point) error {
	j, err := json.Marshal(menuItemsToWire(items))
	if err != nil {
		return err
	}
	h, done := leaseActiveWindow()
	ok := h != nil && cMenuPopup(h, string(j), int(at.X), int(at.Y))
	done()
	if !ok {
		return platform.ErrUnsupported // Linux/macOS 本轮降级
	}
	installContextMenuHandlers(items)
	return nil
}
func (nativeMenu) HideContextMenu() error { return nil } // muda 菜单自动关闭

// trayCreate：合并式更新托盘（参数可部分为空，Rust 侧按空值跳过）。
func trayCreate(rgba []byte, w, h int, title, menuJSON string) error {
	// 当前 Rust gx_tray_create 需要合法 icon；无 icon 时用 1x1 透明像素占位。
	if len(rgba) == 0 {
		rgba = []byte{0, 0, 0, 0}
		w, h = 1, 1
	}
	if !cTrayCreate(rgba, w, h, title, menuJSON) {
		return errors.New("rustbackend: 托盘操作失败")
	}
	return nil
}

// ---- 7. 环境信息 ----

type nativeEnv struct{}

func (nativeEnv) Info() platform.EnvInfo {
	lang := os.Getenv("LANG")
	if lang == "" {
		lang = os.Getenv("LC_ALL")
	}
	if i := strings.IndexAny(lang, "._"); i > 0 {
		lang = lang[:i]
	}
	screens, _ := (nativeScreen{}).All()
	return platform.EnvInfo{
		OS: runtime.GOOS, Arch: runtime.GOARCH,
		OSVersion: osVersion(), AppVersion: appVersion(),
		Language: lang, DarkMode: isDarkMode(), ScreenCount: len(screens),
	}
}
func (nativeEnv) IsDarkMode() bool { return isDarkMode() }

// ---- 注册入口 ----

// 平台注册状态（评审 P1 可重入）：用带锁状态机替代 sync.Once——ShutdownPlatform
// 会把 Shortcut/Tray 等置回 noop，若 Once 已消耗，同一进程内重建 Host 时能力
// 无法重新注册。现在 Shutdown 时清零 registered，下次 RegisterPlatform 可重注册。
var (
	registerMu     sync.Mutex
	platformIsRegd bool
)

// RegisterPlatform 注册所有本后端实现到 gox-core/platform。幂等且可重入。
func RegisterPlatform() {
	registerMu.Lock()
	defer registerMu.Unlock()
	if platformIsRegd {
		return
	}
	installPlatformEventCb()
	platform.Clipboard.Set(nativeClipboard{})
	platform.Dialog.Set(nativeDialog{})
	platform.WindowCtl.Set(nativeWindowCtl{})
	platform.Screen.Set(nativeScreen{})
	platform.Shortcut.Set(nativeShortcut{})
	platform.Tray.Set(nativeTray{})
	platform.Menu.Set(nativeMenu{})
	platform.Env.Set(nativeEnv{})
	platform.Notify.Set(nativeNotify{})
	platform.Shell.Set(nativeShell{})
	platform.Autostart.Set(nativeAutostart{})
	platform.State.Set(nativeState{})
	platform.Updater.Set(&nativeUpdater{})
	platformIsRegd = true
}

// ShutdownPlatform 进程退出时清理快捷键/托盘回调，并允许下次重建 Host 时重注册。
func ShutdownPlatform() {
	registerMu.Lock()
	platformIsRegd = false
	registerMu.Unlock()
	cHotkeyClear()
	cTrayDestroy()
	platform.Shortcut.Set(nil)
	platform.Tray.Set(nil)
}
