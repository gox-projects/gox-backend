package web

import (
	"errors"

	scene "github.com/robertpanvip/gox-core/runtime/scene"
)

// ElemID 是 DOM 元素的后端句柄。js 驱动下是 js.Value 的索引，mem 驱动下是
// 内存元素地址；后端核心只把它当不透明整数，不解释其含义。0 表示无效。
type ElemID uint64

const noElem ElemID = 0

// Driver 是 Web 后端与「DOM 实现」之间的最小契约。syscall/js 驱动与内存驱动
// 都实现它，让后端核心（reconcile / 事件 / 能力）与平台解耦、可在 native 单测。
//
// 方法语义刻意贴近真实 DOM：Create/Remove/InsertBefore/SetAttr/SetText，
// 因此 js 驱动几乎是直译，mem 驱动则维护一棵镜像树供断言。
type Driver interface {
	// Create 按场景 Kind 创建元素。"#text" 创建文本节点，其余创建对应 HTML 标签；
	// "#root"/"#frag" 这类透明节点由后端核心处理，不会下传到 Create。
	Create(kind string, id scene.NodeID) ElemID
	// Mount 把元素挂到宿主容器（js 为 querySelector 选中的节点/body，mem 为内存根）。
	Mount(e ElemID)
	// Destroy 移除并释放元素及其子树。
	Destroy(e ElemID)
	// InsertBefore 把 child 插入 parent，位于 before 之前；before==0 表示追加到末尾。
	InsertBefore(parent, child, before ElemID)
	// SetAttr 设置属性/样式。key 是 GX 样式名（bg/font-size/...）或普通 DOM 属性名，
	// 由驱动负责映射到 CSS。
	SetAttr(e ElemID, key, value string)
	// RemoveAttr 移除属性；value 为空串时驱动需把该 key 恢复默认（回退）。
	RemoveAttr(e ElemID, key string)
	// SetText 设置文本节点的文本内容。
	SetText(e ElemID, text string)
	// SetRichText 用一次 innerHTML 写入带内联着色的富文本分段（语法高亮场景：
	// 一行代码不再是几十个 span 节点，而是单个节点一次写入）。text 为拼接后的
	// 纯文本回退，html 为已转义、带 <span style=color> 的片段。
	SetRichText(e ElemID, html string)
	// Listen 为元素注册事件监听。event 是规范化事件名（click/input/...，无 on 前缀）。
	// 回调 fired 由浏览器/测试触发，携带合成事件字段；后端据此构造 SyntheticEvent 回投。
	Listen(e ElemID, event string, cb func(fired FiredEvent))
	// ListenGlobal 注册 window 级全局事件（resize / scroll）。js 驱动用
	// window.addEventListener；mem 驱动记录回调供测试手动触发。
	ListenGlobal(name string, cb func(fired FiredEvent))
	// Focus 让元素获得焦点。
	Focus(e ElemID)
	// Rect 读取元素最近一次布局矩形，ok=false 表示无布局（未挂载/隐藏）。
	Rect(e ElemID) (x, y, w, h float32, ok bool)
	// ComputedStyle 读取元素的计算样式（含默认/inherit/伪状态由 DOM 决定）。
	// state 为空读基础态，否则为 "hover"/"focus"/"active"/"disabled"。
	ComputedStyle(e ElemID, state string) map[string]string
	// CanvasOps 把 v1 canvas 绘制指令（JSON）交给驱动解释（静态矢量图标等）。
	// mem 驱动记录指令供断言；js 驱动用 2D context 全量重放。
	CanvasOps(e ElemID, opsJSON string)
	// CanvasCmds 把 v2 位图命令流（JSON）交给驱动解释（命令式 getContext）。
	// js 驱动在持久画布上按游标增量执行；mem 驱动记录命令流供断言。
	CanvasCmds(e ElemID, cmdsJSON string)
	// VideoControl 对 video 元素执行命令式播放控制。op 取值见 videoControl* 常量：
	// play/pause/load/seek/muted/loop/rate/volume。js 驱动调 HTMLVideoElement 的
	// 对应方法与属性；mem 驱动镜像到 VideoState 供 native 断言。
	VideoControl(e ElemID, op, value string)
	// VideoState 读 video 元素的实时播放状态。ok=false 表示元素无效/非 video。
	VideoState(e ElemID) (VideoStateData, bool)
	// AudioControl 对 audio 元素执行命令式播放控制。op 取值见 audioControl* 常量。
	// js 驱动调 HTMLAudioElement 的对应方法与属性；mem 驱动镜像到 AudioStateData。
	AudioControl(e ElemID, op, value string)
	// AudioState 读 audio 元素的实时播放状态。ok=false 表示元素无效/非 audio。
	AudioState(e ElemID) (AudioStateData, bool)
}

// VideoControl 操作码（对齐 VideoHandle 的写方法与 gxvideo Prop*）。
const (
	videoControlPlay   = "play"
	videoControlPause  = "pause"
	videoControlLoad   = "load"
	videoControlSeek   = "seek"   // value=秒
	videoControlMuted  = "muted"  // value=true/false
	videoControlLoop   = "loop"   // value=true/false
	videoControlRate   = "rate"   // value=倍率
	videoControlVolume = "volume" // value=0..1
)

// VideoStateData 是驱动层读回的 video 实时状态，字段对齐 scene.VideoState。
type VideoStateData struct {
	CurrentTime  float64
	Duration     float64
	Volume       float64
	PlaybackRate float64
	Paused       bool
	Ended        bool
	Muted        bool
	Loop         bool
}

// AudioControl 操作码（对齐 AudioHandle 的写方法与 gxaudio Prop*）。
const (
	audioControlPlay   = "play"
	audioControlPause  = "pause"
	audioControlLoad   = "load"
	audioControlSeek   = "seek"   // value=秒
	audioControlMuted  = "muted"  // value=true/false
	audioControlLoop   = "loop"   // value=true/false
	audioControlRate   = "rate"   // value=倍率
	audioControlVolume = "volume" // value=0..1
)

// AudioStateData 是驱动层读回的 audio 实时状态，字段对齐 scene.AudioState。
type AudioStateData struct {
	CurrentTime  float64
	Duration     float64
	Volume       float64
	PlaybackRate float64
	Paused       bool
	Ended        bool
	Muted        bool
	Loop         bool
}

// FiredEvent 是浏览器事件回投到 Go 的统一载荷。字段与 scene.SyntheticEvent 对齐，
// 驱动只负责把平台原生事件映射进来，后端核心据此构造合成事件。
type FiredEvent struct {
	Name       string // 规范化事件名（click/input/keydown/...）
	NodeID     scene.NodeID
	X, Y       float64
	Button     int
	Key        string
	Mods       uint8 // scene.Modifier 位掩码
	Value      string // input/textarea 的当前值
	ScrollTop  float64 // scroll 事件：元素/文档滚动偏移
	ScrollLeft float64
	Width      float64 // resize 事件：新视口尺寸
	Height     float64
	Raw        any // 平台原生对象，原样放进 SyntheticEvent.Raw

	// 核心交互事件的扩展字段（对齐 scene.EventField* / SyntheticEvent getter）。
	DeltaX, DeltaY float64 // wheel：滚动量
	DeltaMode      int     // wheel：0=像素 1=行 2=页
	Code           string  // 键盘物理键码（KeyboardEvent.code）
	Repeat         bool    // 键盘长按重复
	Detail         int     // 鼠标连击计数
	Buttons        int     // 鼠标按键位掩码
	RelatedTarget  string  // 焦点/移入移出的相关目标 ID
	PointerID      int     // 指针 ID
	PointerType    string  // "mouse"/"pen"/"touch"
	Pressure       float64 // 指针压力 0..1
	IsPrimary      bool    // 是否主指针
	Touches        []scene.TouchPoint // touch：全部触点
	ChangedTouches []scene.TouchPoint // touch：本次变化的触点
	InputType      string               // beforeInput/input：输入类型
	Data           string               // InputEvent.data
	Checked        bool                 // change：复选框/单选选中态

	// 全量事件扩展字段（对齐 scene.EventField* / SyntheticEvent getter）。
	DataTransfer   string  // drag/drop：序列化数据（JSON 字符串）
	AnimationName  string  // animation*：动画名
	PropertyName   string  // transition*：过渡属性名
	ElapsedTime    float64 // animation*/transition*：已运行秒数
	PseudoElement  string  // animation*/transition*：伪元素名
	VisibilityState string // visibilityChange："visible"/"hidden"
	Persisted      bool    // pageShow/pageHide：是否来自 bfcache
	CurrentTime    float64 // 媒体：当前时间
	Duration       float64 // 媒体：总时长
	Volume         float64 // 媒体：音量
	Muted          bool    // 媒体：静音
	ClipboardData  string  // copy/cut/paste：剪贴板文本
	CompositionData string // composition*：正在组合的文本
}

var (
	errNotOpen    = errors.New("web: 窗口未打开")
	errClosed     = errors.New("web: 窗口已关闭")
	errNoSuchNode = errors.New("web: 事件目标节点已不存在")
)
