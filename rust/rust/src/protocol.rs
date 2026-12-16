//! GX 场景树 → Rust 后端的 wire 协议（JSON）。
//!
//! Go 侧在 gxapp.Window.Draw(root) 时，把 *gxscene.Node 树序列化成下面的 SceneNode
//! 结构（JSON），经 C ABI 传进 Rust；Rust 反序列化后重建布局树并渲染。
//!
//! 设计原则：
//!   - 协议只传"结构 + 样式 + 文本 + 事件标记"，不传函数/指针（handler 在 Go 侧）；
//!   - 节点类型对齐 host：fragment(透明容器) / div(元素) / text(文本)；
//!   - props 用字符串键值（host 的 Props 是 map[string]any，序列化时归一化为 string）；
//!   - id 是 host 生成的跨帧稳定标识，Rust 侧用于命中回传。

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NodeType {
    /// 透明包装（#root/#frag/组件/分支），不画，透传 children
    Fragment,
    /// 元素节点：Kind 为标签名，Props 为样式
    Div,
    /// 文本节点：读 text
    Text,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SceneNode {
    pub r#type: NodeType,
    #[serde(default)]
    pub kind: String,
    /// host 生成的稳定 id，命中测试回传给 Go
    #[serde(default)]
    pub id: String,
    /// 样式/属性键值（已归一化为字符串）
    #[serde(default)]
    pub props: HashMap<String, String>,
    /// 仅 text 节点使用
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub children: Vec<SceneNode>,
    /// 事件名列表（如 ["onClick"]），仅作标记；真正的 handler 在 Go 侧
    #[serde(default)]
    pub events: Vec<String>,
}

/// 一次 Draw 的顶层消息。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SceneFrame {
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub title: String,
    pub root: SceneNode,
}

/// char_index 的 serde 默认值：未提供的命中事件为 -1（core 回退旧路径）。
fn default_char_index() -> i32 { -1 }

/// hit_input_x 的 serde 默认值：未命中 Input 容器时为 -1（core 不启用容器几何列）。
fn default_hit_input_x() -> f32 { -1.0 }

/// Rust → Go 的事件消息（JSON），经事件回调传回 Go 侧 DispatchBubble。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InputEvent {
    /// "click" / "pointer_down" / "pointer_up" / "pointer_move" / "wheel" /
    /// "key" / "ime_preedit" / "ime_commit" / "focus" / "blur" / "backspace"
    pub kind: String,
    /// 命中的 host 节点 id
    #[serde(default)]
    pub node_id: String,
    /// 事件名（click 时为 "onClick" 等）
    #[serde(default)]
    pub event: String,
    /// ime 文本 / preedit
    #[serde(default)]
    pub text: String,
    /// 位置（点击 / 指针 / 滚轮增量）
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub y: f32,
    /// 修饰键（key / pointer 事件）：空串或 "ctrl" / "ctrl+shift+alt+super" 之一。
    /// 独立字段而非布尔位：翻译层按 contains 判断，可读性与跨语言序列化都更稳。
    #[serde(default)]
    pub mods: String,
    /// 控件当前值（IME commit / onInput / onChange）。
    #[serde(default)]
    pub value: String,
    /// 滚动偏移（onScroll / wheel）。
    #[serde(default)]
    pub scroll_top: f32,
    #[serde(default)]
    pub scroll_left: f32,
    /// 视口尺寸（onResize）。
    #[serde(default)]
    pub width: f32,
    #[serde(default)]
    pub height: f32,

    // ---- 核心交互事件扩展字段（对齐 gxscene.EventField*） ----
    /// wheel：滚动量与单位（0=像素 1=行 2=页）。
    #[serde(default)]
    pub delta_x: f32,
    #[serde(default)]
    pub delta_y: f32,
    #[serde(default)]
    pub delta_mode: i32,
    /// 键盘物理键码（KeyboardEvent.code）。
    #[serde(default)]
    pub code: String,
    /// 键盘长按重复。
    #[serde(default)]
    pub repeat: bool,
    /// 鼠标连击计数 / 按键位掩码。
    #[serde(default)]
    pub detail: i32,
    #[serde(default)]
    pub buttons: i32,
    /// 焦点/移入移出的相关目标 ID。
    #[serde(default)]
    pub related_target: String,
    /// 指针：ID / 类型 / 压力 / 主指针。
    #[serde(default)]
    pub pointer_id: i32,
    #[serde(default)]
    pub pointer_type: String,
    #[serde(default)]
    pub pressure: f32,
    #[serde(default)]
    pub is_primary: bool,
    /// beforeInput/input：输入类型与插入文本。
    #[serde(default)]
    pub input_type: String,
    #[serde(default)]
    pub data: String,
    /// change：选中态。
    #[serde(default)]
    pub checked: bool,
    /// touch：触点列表（JSON 数组字符串，元素为 {id,x,y,pageX,pageY,radiusX,radiusY,force,targetId}）。
    #[serde(default)]
    pub touches_json: String,
    #[serde(default)]
    pub changed_touches_json: String,

    // ---- 全量事件扩展字段（对齐 gxscene.EventField*） ----
    /// drag/drop：序列化数据载荷。
    #[serde(default)]
    pub data_transfer: String,
    /// animation*：动画名。
    #[serde(default)]
    pub animation_name: String,
    /// transition*：过渡属性名。
    #[serde(default)]
    pub property_name: String,
    /// animation*/transition*：已运行秒数与伪元素。
    #[serde(default)]
    pub elapsed_time: f32,
    #[serde(default)]
    pub pseudo_element: String,
    /// visibilityChange：可见性状态；pageShow/pageHide：bfcache 标记。
    #[serde(default)]
    pub visibility_state: String,
    #[serde(default)]
    pub persisted: bool,
    /// 媒体：当前时间 / 总时长 / 音量 / 静音。
    #[serde(default)]
    pub current_time: f32,
    #[serde(default)]
    pub duration: f32,
    #[serde(default)]
    pub volume: f32,
    #[serde(default)]
    pub muted: bool,
    /// copy/cut/paste：剪贴板文本。
    #[serde(default)]
    pub clipboard_data: String,
    /// composition*：正在组合的文本。
    #[serde(default)]
    pub composition_data: String,
    /// SVG 元素精确点击：ID 颜色缓冲反查出的图元 data-path-id（<path id=…>）。
    /// 仅 SVG img 节点的 click 事件携带；桥接层写入 SyntheticEvent["pathId"]。
    #[serde(default)]
    pub path_id: String,

    // ---- 字级命中（渲染层 cluster 表二分结果）----
    /// 点击落在文本节点内的第几个 grapheme cluster（行内列，逐 cluster 实测）。
    /// -1 表示未提供/非文本命中，core 回退旧路径。用于 Input/Editor 光标精准定位。
    #[serde(default = "default_char_index")]
    pub char_index: i32,
    /// 字级命中的文本节点 id（十进制字符串），与 char_index 成对回传。
    /// core 据此沿祖先链反查命中的是哪个 Input 实例，解决多输入框跨框错配。
    /// 空串表示未提供（编辑器/老 wire/非文本命中）——编辑器行号仍走行盒几何。
    #[serde(default)]
    pub hit_node_id: String,
    /// 命中文本节点沿祖先最近的「编辑器行」节点 id（带 data-line 的 gx-editor-row，
    /// 十进制串）。core 把它与几何命中的行盒 nid 比对，验证字级列的来源确实是
    /// 当前编辑器行——防止旁边普通 Text / 别的编辑器的字级命中被误用到光标定位。
    /// 空串 / "0" 表示命中文本不属于任何编辑器行（普通 Text / 单行 Input / 老 wire）。
    #[serde(default)]
    pub hit_owner_id: String,
    /// 本次 pointer 事件是否由渲染层做过字级命中探测。true 表示 hit_node_id/char_index
    /// 是本次命中的真实结果（哪怕命中普通 Text/空白，hit_node_id 也可能为空）；
    /// core 据此决定是否允许"回退到当前焦点 Input"——仅老 wire（false）才回退，
    /// 新后端命中非 Input 时必须返回 false，避免误改焦点框光标。
    #[serde(default)]
    pub hit_probe: bool,
    /// 命中「Input 容器」的节点 id（十进制串，带 gx-input-id 的容器，矩形含尾部空白）。
    /// 与 hit_node_id（字级命中的文本节点）区分：点击文字尾部空白时字级命中失败
    /// （hit_node_id 空），但容器命中成功——core 据此仍定位该 Input，用 hit_input_x
    /// 走几何列。空串表示本次点击不在任何 Input 容器内（普通 Text / 空白）。
    #[serde(default)]
    pub hit_input_id: String,
    /// 点击相对命中 Input 容器左边缘的 x 像素（命中容器时填 x-bx），供 core 几何列计算。
    /// -1 表示未提供（未命中容器 / 老 wire）。core 用它算列并 clamp 到 [0,runeLen]。
    #[serde(default = "default_hit_input_x")]
    pub hit_input_x: f32,

    // ---- 统一文本输入协议（UTF-8 byte offset；全 serde default 向后兼容）----
    // 三者职责分离：session_id=聚焦会话、seq=会话内事件序、revision=文本状态版本。
    /// 聚焦会话 id（一次 focus→blur；跨窗口/App 全局单调）。0 表示非输入事件。
    #[serde(default)]
    pub session_id: u64,
    /// 会话内事件序号（单调递增，保序；0 表示非输入事件）。
    #[serde(default)]
    pub seq: u64,
    /// 文本状态版本（权威文本每次变更递增；Go 用于丢弃过期事件）。
    #[serde(default)]
    pub revision: u64,
    /// Preedit 替换的文档范围起止（UTF-8 byte）；-1 表示由 Core 维护。
    #[serde(default)]
    pub marked_start: i32,
    #[serde(default)]
    pub marked_end: i32,
    /// Composition 内部选区 / OS 反向选区（UTF-8 byte）；-1 表示无。
    #[serde(default)]
    pub sel_start: i32,
    #[serde(default)]
    pub sel_end: i32,
    /// DeleteSurroundingText：删除光标前/后的字节数。
    #[serde(default)]
    pub delete_before: i32,
    #[serde(default)]
    pub delete_after: i32,
}

impl InputEvent {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// 构造 onScroll 事件（wheel / 滚动容器回投），event 名固定 "onScroll"。
    pub fn scroll(node_id: &str, scroll_top: f32, scroll_left: f32) -> Self {
        Self {
            kind: "scroll".into(),
            node_id: node_id.to_string(),
            event: "onScroll".into(),
            scroll_top,
            scroll_left,
            ..Default::default()
        }
    }

    /// 构造 onResize 全局事件（node_id 为空，承载新视口尺寸）。
    pub fn resize(width: f32, height: f32) -> Self {
        Self {
            kind: "resize".into(),
            event: "onResize".into(),
            width,
            height,
            ..Default::default()
        }
    }

    /// 构造 onSubmit 表单提交事件。
    pub fn submit(node_id: &str) -> Self {
        Self {
            kind: "submit".into(),
            node_id: node_id.to_string(),
            event: "onSubmit".into(),
            ..Default::default()
        }
    }

    /// 构造控件值变化事件（native 为 "onInput" / "onChange"）。
    pub fn input(node_id: &str, native: &str, value: &str) -> Self {
        Self {
            kind: "input".into(),
            node_id: node_id.to_string(),
            event: native.to_string(),
            value: value.to_string(),
            ..Default::default()
        }
    }

    /// 构造点击事件（命中节点 + 命中的 JSX 事件名）。
    pub fn click(node_id: &str, native: &str, x: f32, y: f32) -> Self {
        Self {
            kind: "click".into(),
            node_id: node_id.to_string(),
            event: native.to_string(),
            x,
            y,
            ..Default::default()
        }
    }

    /// 构造鼠标事件（dblclick/contextmenu 等）：detail 连击计数、buttons 按键位。
    pub fn mouse(node_id: &str, native: &str, x: f32, y: f32, detail: i32, buttons: i32) -> Self {
        Self {
            kind: "mouse".into(),
            node_id: node_id.to_string(),
            event: native.to_string(),
            x, y, detail, buttons,
            ..Default::default()
        }
    }

    /// 构造滚轮事件（onWheel）。
    pub fn wheel(node_id: &str, x: f32, y: f32, dx: f32, dy: f32, mode: i32) -> Self {
        Self {
            kind: "wheel".into(),
            node_id: node_id.to_string(),
            event: "onWheel".into(),
            x, y, delta_x: dx, delta_y: dy, delta_mode: mode,
            ..Default::default()
        }
    }

    /// 构造键盘事件（native 为 onKeyDown/onKeyUp/onKeyPress）。
    pub fn key(node_id: &str, native: &str, key: &str, code: &str, repeat: bool, mods: &str) -> Self {
        Self {
            kind: "key".into(),
            node_id: node_id.to_string(),
            event: native.to_string(),
            text: key.to_string(),
            code: code.to_string(),
            repeat,
            mods: mods.to_string(),
            ..Default::default()
        }
    }

    /// 构造指针事件（native 为 onPointerDown 等）。
    pub fn pointer(node_id: &str, native: &str, x: f32, y: f32, id: i32, typ: &str,
                   pressure: f32, is_primary: bool, buttons: i32) -> Self {
        Self {
            kind: "pointer".into(),
            node_id: node_id.to_string(),
            event: native.to_string(),
            x, y, pointer_id: id, pointer_type: typ.to_string(),
            pressure, is_primary, buttons,
            ..Default::default()
        }
    }

    /// 构造触摸事件（touches_json / changed_touches_json 为触点 JSON 数组）。
    pub fn touch(node_id: &str, native: &str, x: f32, y: f32,
                 touches: &str, changed: &str) -> Self {
        Self {
            kind: "touch".into(),
            node_id: node_id.to_string(),
            event: native.to_string(),
            x, y,
            touches_json: touches.to_string(),
            changed_touches_json: changed.to_string(),
            ..Default::default()
        }
    }

    /// 构造焦点事件（onFocus/onBlur/onFocusIn/onFocusOut）。
    pub fn focus(node_id: &str, native: &str, related: &str) -> Self {
        Self {
            kind: "focus".into(),
            node_id: node_id.to_string(),
            event: native.to_string(),
            related_target: related.to_string(),
            ..Default::default()
        }
    }

    /// 构造输入前事件（onBeforeInput）：输入类型、插入文本、控件当前值。
    pub fn before_input(node_id: &str, input_type: &str, data: &str, value: &str) -> Self {
        Self {
            kind: "input".into(),
            node_id: node_id.to_string(),
            event: "onBeforeInput".into(),
            input_type: input_type.to_string(),
            data: data.to_string(),
            value: value.to_string(),
            ..Default::default()
        }
    }

    /// 构造拖放事件族（onDragStart/onDrag/.../onDrop）。
    pub fn drag(node_id: &str, native: &str, x: f32, y: f32, data: &str) -> Self {
        Self {
            kind: "drag".into(),
            node_id: node_id.to_string(),
            event: native.to_string(),
            x, y,
            data_transfer: data.to_string(),
            ..Default::default()
        }
    }

    /// 构造动画事件族（onAnimationStart/End/Iteration/Cancel）。
    pub fn animation(node_id: &str, native: &str, name: &str, elapsed: f32, pseudo: &str) -> Self {
        Self {
            kind: "animation".into(),
            node_id: node_id.to_string(),
            event: native.to_string(),
            animation_name: name.to_string(),
            elapsed_time: elapsed,
            pseudo_element: pseudo.to_string(),
            ..Default::default()
        }
    }

    /// 构造过渡事件族（onTransitionRun/Start/End/Cancel）。
    pub fn transition(node_id: &str, native: &str, property: &str, elapsed: f32, pseudo: &str) -> Self {
        Self {
            kind: "transition".into(),
            node_id: node_id.to_string(),
            event: native.to_string(),
            property_name: property.to_string(),
            elapsed_time: elapsed,
            pseudo_element: pseudo.to_string(),
            ..Default::default()
        }
    }

    /// 构造合成输入事件族（onCompositionStart/Update/End）。
    pub fn composition(node_id: &str, native: &str, data: &str) -> Self {
        Self {
            kind: "composition".into(),
            node_id: node_id.to_string(),
            event: native.to_string(),
            composition_data: data.to_string(),
            ..Default::default()
        }
    }

    /// 构造剪贴板事件族（onCopy/onCut/onPaste）。
    pub fn clipboard(node_id: &str, native: &str, text: &str) -> Self {
        Self {
            kind: "clipboard".into(),
            node_id: node_id.to_string(),
            event: native.to_string(),
            clipboard_data: text.to_string(),
            ..Default::default()
        }
    }

    /// 构造媒体事件族（onPlay/onPause/onTimeUpdate/...）。
    pub fn media(node_id: &str, native: &str, current: f32, duration: f32, volume: f32, muted: bool) -> Self {
        Self {
            kind: "media".into(),
            node_id: node_id.to_string(),
            event: native.to_string(),
            current_time: current,
            duration,
            volume,
            muted,
            ..Default::default()
        }
    }

    /// 构造文档生命周期事件（onLoad/onUnload/onVisibilityChange/onPageShow/...）。
    /// node_id 为空表示全局事件。
    pub fn lifecycle(node_id: &str, native: &str, visibility: &str, persisted: bool) -> Self {
        Self {
            kind: "lifecycle".into(),
            node_id: node_id.to_string(),
            event: native.to_string(),
            visibility_state: visibility.to_string(),
            persisted,
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_event_constructors() {
        let s = InputEvent::scroll("vp", 42.0, 7.0);
        assert_eq!((s.kind.as_str(), s.event.as_str(), s.scroll_top, s.scroll_left),
                   ("scroll", "onScroll", 42.0, 7.0));
        let r = InputEvent::resize(800.0, 600.0);
        assert_eq!((r.kind.as_str(), r.event.as_str(), r.width, r.height),
                   ("resize", "onResize", 800.0, 600.0));
        let sub = InputEvent::submit("form");
        assert_eq!((sub.kind.as_str(), sub.event.as_str()), ("submit", "onSubmit"));
        let inp = InputEvent::input("field", "onInput", "hello");
        assert_eq!((inp.event.as_str(), inp.value.as_str()), ("onInput", "hello"));
        // 新字段序列化后带正确键名（Go wire 结构按此反序列化）。
        let json = s.to_json();
        assert!(json.contains("\"scroll_top\"") && json.contains("\"scroll_left\""), "{}", json);
    }

    #[test]
    fn input_event_char_index_wire() {
        // 字级命中：Rust 序列化 char_index + hit_node_id，Go wire 按此键名反序列化。
        let ev = InputEvent {
            kind: "pointer_down".into(),
            char_index: 7,
            hit_node_id: "42".into(),
            hit_owner_id: "17".into(),
            hit_probe: true,
            hit_input_id: "9".into(),
            hit_input_x: 123.5,
            ..Default::default()
        };
        let json = ev.to_json();
        assert!(json.contains("\"char_index\":7"), "{}", json);
        assert!(json.contains("\"hit_node_id\":\"42\""), "{}", json);
        assert!(json.contains("\"hit_owner_id\":\"17\""), "{}", json);
        assert!(json.contains("\"hit_probe\":true"), "{}", json);
        assert!(json.contains("\"hit_input_id\":\"9\""), "{}", json);
        assert!(json.contains("\"hit_input_x\":123.5"), "{}", json);
        // 回读一致。
        let back: InputEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(back.char_index, 7);
        assert_eq!(back.hit_node_id, "42");
        assert_eq!(back.hit_owner_id, "17", "命中所属编辑器行节点 id 应回读一致");
        assert!(back.hit_probe, "命中探测标志应回读为 true");
        assert_eq!(back.hit_input_id, "9", "命中 Input 容器 id 应回读一致");
        assert_eq!(back.hit_input_x, 123.5, "相对容器左缘 x 应回读一致");
        // 未命中为 -1，序列化保留（Go 据此判定回退几何命中）。
        let miss = InputEvent {
            kind: "pointer_down".into(), char_index: -1, hit_input_x: -1.0, ..Default::default()
        };
        let back: InputEvent = serde_json::from_str(&miss.to_json()).unwrap();
        assert_eq!(back.char_index, -1);
        assert_eq!(back.hit_node_id, "", "未命中时 nid 应为空串");
        assert_eq!(back.hit_input_id, "", "未命中 Input 容器时 id 应为空串");
        assert_eq!(back.hit_input_x, -1.0, "未命中 Input 容器时 x 应为 -1");
        // JSON 里缺失字段时，serde 默认值（老 wire 兼容）。
        let old: InputEvent = serde_json::from_str(r#"{"kind":"click"}"#).unwrap();
        assert_eq!(old.char_index, -1, "缺失字段应默认 -1（回退路径）");
        assert_eq!(old.hit_node_id, "", "缺失字段应默认空串");
        assert_eq!(old.hit_owner_id, "", "老 wire 缺 hit_owner_id 应默认空串");
        assert!(!old.hit_probe, "老 wire 缺 hit_probe 应默认 false（允许回退焦点）");
        assert_eq!(old.hit_input_id, "", "老 wire 缺 hit_input_id 应默认空串");
        assert_eq!(old.hit_input_x, -1.0, "老 wire 缺 hit_input_x 应默认 -1");
    }

    #[test]
    fn input_event_v2_constructors() {
        let w = InputEvent::wheel("vp", 5.0, 6.0, 10.0, -20.0, 1);
        assert_eq!((w.event.as_str(), w.delta_x, w.delta_y, w.delta_mode),
                   ("onWheel", 10.0, -20.0, 1));
        let k = InputEvent::key("f", "onKeyDown", "a", "KeyA", true, "ctrl");
        assert_eq!((k.text.as_str(), k.code.as_str(), k.repeat, k.mods.as_str()),
                   ("a", "KeyA", true, "ctrl"));
        let p = InputEvent::pointer("f", "onPointerDown", 1.0, 2.0, 3, "pen", 0.7, true, 1);
        assert_eq!((p.pointer_id, p.pointer_type.as_str(), p.pressure, p.is_primary),
                   (3, "pen", 0.7, true));
        let d = InputEvent::mouse("f", "onDblClick", 1.0, 2.0, 2, 0);
        assert_eq!((d.event.as_str(), d.detail), ("onDblClick", 2));
        let t = InputEvent::touch("f", "onTouchStart", 1.0, 2.0, "[{\"id\":1}]", "[]");
        assert_eq!(t.event.as_str(), "onTouchStart");
        assert!(t.touches_json.contains("\"id\""));
        let bi = InputEvent::before_input("f", "insertText", "x", "abc");
        assert_eq!((bi.input_type.as_str(), bi.data.as_str(), bi.value.as_str()),
                   ("insertText", "x", "abc"));
        let fo = InputEvent::focus("f", "onFocusIn", "42");
        assert_eq!(fo.related_target.as_str(), "42");
        // 新字段都在 JSON 里（Go wire 按此反序列化）。
        let json = bi.to_json();
        assert!(json.contains("\"input_type\"") && json.contains("\"data\""), "{}", json);
    }

    #[test]
    fn input_event_full_constructors() {
        let dg = InputEvent::drag("f", "onDrop", 1.0, 2.0, "{\"text\":\"x\"}");
        assert_eq!((dg.kind.as_str(), dg.data_transfer.as_str()), ("drag", "{\"text\":\"x\"}"));
        let an = InputEvent::animation("f", "onAnimationEnd", "fade", 1.5, "::before");
        assert_eq!((an.animation_name.as_str(), an.elapsed_time, an.pseudo_element.as_str()),
                   ("fade", 1.5, "::before"));
        let tr = InputEvent::transition("f", "onTransitionEnd", "opacity", 0.3, "");
        assert_eq!((tr.property_name.as_str(), tr.elapsed_time), ("opacity", 0.3));
        let co = InputEvent::composition("f", "onCompositionUpdate", "你好");
        assert_eq!(co.composition_data.as_str(), "你好");
        let cb = InputEvent::clipboard("f", "onPaste", "hello");
        assert_eq!(cb.clipboard_data.as_str(), "hello");
        let me = InputEvent::media("f", "onTimeUpdate", 12.0, 100.0, 0.7, true);
        assert_eq!((me.current_time, me.duration, me.volume, me.muted), (12.0, 100.0, 0.7, true));
        let li = InputEvent::lifecycle("", "onVisibilityChange", "hidden", false);
        assert_eq!((li.visibility_state.as_str(), li.persisted), ("hidden", false));

        // 所有新字段都带正确的 snake_case 键名序列化（Go wire 按此反序列化）。
        let json = me.to_json();
        for key in ["current_time", "duration", "volume", "muted"] {
            assert!(json.contains(&format!("\"{}\"", key)), "missing {}: {}", key, json);
        }
        let json2 = an.to_json();
        assert!(json2.contains("\"animation_name\"") && json2.contains("\"elapsed_time\"")
                && json2.contains("\"pseudo_element\""), "{}", json2);
        // 过渡 / 拖放 / 生命周期 / 剪贴板 / 合成输入的键名也逐一验证。
        let keys = [
            (tr.to_json(), ["property_name", "elapsed_time"].as_slice()),
            (dg.to_json(), ["data_transfer"].as_slice()),
            (li.to_json(), ["visibility_state", "persisted"].as_slice()),
            (cb.to_json(), ["clipboard_data"].as_slice()),
            (co.to_json(), ["composition_data"].as_slice()),
        ];
        for (json, wanted) in keys {
            for key in wanted {
                assert!(json.contains(&format!("\"{}\"", key)), "missing {}: {}", key, json);
            }
        }
    }

    /// 统一文本输入协议字段：序列化键名 + serde(default) 缺字段兼容 + 旧事件不 break。
    #[test]
    fn text_input_fields_wire_compatible() {
        let mut ev = InputEvent::default();
        ev.kind = "composition_update".into();
        ev.session_id = 7;
        ev.seq = 12;
        ev.revision = 3;
        ev.marked_start = -1;
        ev.marked_end = -1;
        ev.sel_start = 3;
        ev.sel_end = 3;
        ev.delete_before = 0;
        ev.delete_after = 0;
        let json = ev.to_json();
        for key in ["session_id", "seq", "revision", "marked_start", "marked_end",
                    "sel_start", "sel_end", "delete_before", "delete_after"] {
            assert!(json.contains(&format!("\"{}\"", key)), "missing {}: {}", key, json);
        }

        // 旧事件 JSON（无新字段）仍可反序列化为 0/-? 默认值：
        // u64 字段默认 0；i32 字段 serde(default) 默认 0（Go 侧按 -1 语义自行解释哨兵）。
        let legacy = r#"{"kind":"ime_commit","text":"你好"}"#;
        let parsed: InputEvent = serde_json::from_str(legacy).unwrap();
        assert_eq!(parsed.kind, "ime_commit");
        assert_eq!(parsed.text, "你好");
        assert_eq!(parsed.session_id, 0);
        assert_eq!(parsed.seq, 0);
        // 旧 wire 不携带 offset 字段 → 全 0（调用方以 kind 区分语义，不误读为合法 range）。
        assert_eq!(parsed.marked_start, 0);
        assert_eq!(parsed.delete_before, 0);
    }
}
