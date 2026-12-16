//! 统一文本输入事件模型（GPUI InputHandler 语义映射 · 平台无关内核）。
//!
//! 边界（架构红线）：
//!   - 本模块**只建模与适配**：把平台输入翻译成语义命令，附加 Session/seq/revision 信封。
//!   - **不保存任何权威文本**、**不实现 Backspace/Selection/Undo 等编辑算法**。
//!   - offset 一律 UTF-8 byte（对齐 winit / TSF / Web）；Go 适配边界再 byte→rune。
//!   - grapheme 边界由 Go 内核用 uniseg 判定，Rust 不算。
//!
//! 渐进实施：本模块先独立建模（不替换 lib.rs 现有分支）；验证通过后，
//! 再把 Ime / Keyboard / Clipboard 分支逐个改为产出这里的 TextInputEvent。
//!
//! winit 0.30 事实边界：`Ime::Preedit(String, Option<(usize, usize)>)` 的第二参是
//! **preedit 字符串内部**的光标 begin/end 字节位置，并非"文档中被标记文本替换的范围"。
//! 因此文档级 marked range 由编辑器状态维护（preedit 插在哪就替换哪），本模型在
//! CompositionUpdate 里用 `marked_start = marked_end = -1`（未知/由 Core 维护）表示，
//! 并原样透传 winit 给出的 preedit 内部 sel。绝不虚构一个文档级 range。

use std::sync::atomic::{AtomicU64, Ordering};

/// UTF-8 byte offset。-1 表示"未提供 / 由 Core 维护"（不能当合法偏移使用）。
pub type Offset = i32;
pub const OFFSET_UNKNOWN: Offset = -1;

/// 全局会话 ID 源：跨窗口/App 实例单调，杜绝 session_id 复用导致的串台。
static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

/// 平台无关的文本输入语义命令。
/// 每个变体只描述"发生了什么"，不含任何编辑结果（文本怎么变由 GoX EditorState 决定）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextCommand {
    /// IME 组合文本开始/更新。text 为整串 preedit；marked_* 文档级替换范围
    /// 未知时为 OFFSET_UNKNOWN；sel_* 为 winit 给出的 preedit 内部光标字节位置。
    CompositionUpdate {
        text: String,
        marked_start: Offset,
        marked_end: Offset,
        sel_start: Offset,
        sel_end: Offset,
    },
    /// 整串提交（一次 ReplaceRange，禁止逐 rune）。根治中文多字符丢字。
    CompositionCommit { text: String },
    /// 取消组合文本（焦点切换 / winit 空 preedit）。
    CompositionCancel,
    /// 语义删除意图；grapheme 边界由 Go 内核判定。
    DeleteBackward,
    DeleteForward,
    /// 删除光标前后指定字节数（DeleteSurroundingText）。
    DeleteSurrounding { before: Offset, after: Offset },
    /// 系统反向设置选区（UTF-8 byte）。
    SetSelection { anchor: Offset, head: Offset },
    /// 快捷键 / 控制命令（key 为规范名，如 "escape"/"select_all"/"paste"）。
    KeyCommand { key: String, mods: String },
    /// 聚焦某输入节点。
    Focus { node_id: String },
    /// 失焦（携带将被丢弃的会话 id，供对端丢弃迟到事件）。
    Blur { node_id: String },
}

/// 带会话信封的输入事件。三字段职责严格分离：
///   session_id —— 一次聚焦会话；seq —— 会话内事件序；revision —— 文本状态版本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextInputEvent {
    pub session_id: u64,
    pub seq: u64,
    pub revision: u64,
    pub focused_node_id: String,
    pub command: TextCommand,
}

/// 一次聚焦会话的内部状态。
#[derive(Debug, Clone)]
struct Session {
    id: u64,
    node_id: String,
    composing: bool,
}

/// 会话 + 序号 + 版本管理器。负责：分配会话、保序、丢弃迟到/失配事件。
#[derive(Debug)]
pub struct InputSessionManager {
    seq: u64,
    revision: u64,
    current: Option<Session>,
    /// 本会话最近已受理序号；由 accept() 推进，与 emit 序号分账。
    last_seen_seq: u64,
}

impl Default for InputSessionManager {
    fn default() -> Self {
        Self::new()
    }
}

impl InputSessionManager {
    pub fn new() -> Self {
        Self { seq: 0, revision: 0, current: None, last_seen_seq: 0 }
    }

    fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    pub fn current_session_id(&self) -> Option<u64> {
        self.current.as_ref().map(|s| s.id)
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// 权威文本变更后由 Go 回推递增（Rust 侧只登记，不改文本）。
    pub fn bump_revision(&mut self) -> u64 {
        self.revision += 1;
        self.revision
    }

    /// 聚焦：若已有不同节点，先产出 blur（+ 若在组合中则 composition_cancel），
    /// 再分配全新 session_id 并产出 focus。返回按序事件列表。
    pub fn focus(&mut self, node_id: &str) -> Vec<TextInputEvent> {
        let mut out = Vec::with_capacity(3);
        if let Some(old) = self.current.take() {
            if old.node_id == node_id {
                // 同节点重复聚焦：不换会话，避免打断正在进行的 IME。
                self.current = Some(old);
                return out;
            }
            // old 已从 current 取出，直接用它的会话信息构造收尾事件（不能走 wrap）。
            let (oid, onode, orev) = (old.id, old.node_id, self.revision);
            if old.composing {
                out.push(TextInputEvent {
                    session_id: oid,
                    seq: self.next_seq(),
                    revision: orev,
                    focused_node_id: onode.clone(),
                    command: TextCommand::CompositionCancel,
                });
            }
            out.push(TextInputEvent {
                session_id: oid,
                seq: self.next_seq(),
                revision: orev,
                focused_node_id: onode,
                command: TextCommand::Blur { node_id: String::new() },
            });
        }
        let id = NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed);
        self.current = Some(Session { id, node_id: node_id.to_string(), composing: false });
        out.push(self.wrap(TextCommand::Focus { node_id: node_id.to_string() }));
        out
    }

    /// 失焦：产出 composition_cancel（若在组合中）+ blur，并清空当前会话。
    pub fn blur(&mut self) -> Vec<TextInputEvent> {
        let mut out = Vec::with_capacity(2);
        if let Some(old) = self.current.take() {
            // 注意顺序：先 cancel 用旧会话，再 blur。
            if old.composing {
                out.push(TextInputEvent {
                    session_id: old.id,
                    seq: self.next_seq(),
                    revision: self.revision,
                    focused_node_id: old.node_id.clone(),
                    command: TextCommand::CompositionCancel,
                });
            }
            out.push(TextInputEvent {
                session_id: old.id,
                seq: self.next_seq(),
                revision: self.revision,
                focused_node_id: old.node_id,
                command: TextCommand::Blur { node_id: String::new() },
            });
        }
        out
    }

    /// 把命令封装为当前会话的事件；无焦点时返回 None（输入被丢弃，绝不落到无主会话）。
    pub fn emit(&mut self, command: TextCommand) -> Option<TextInputEvent> {
        if self.current.is_none() {
            return None;
        }
        if matches!(command, TextCommand::CompositionUpdate { .. }) {
            if let Some(s) = self.current.as_mut() {
                s.composing = true;
            }
        }
        if matches!(command, TextCommand::CompositionCommit { .. } | TextCommand::CompositionCancel) {
            if let Some(s) = self.current.as_mut() {
                s.composing = false;
            }
        }
        Some(self.wrap(command))
    }

    fn wrap(&mut self, command: TextCommand) -> TextInputEvent {
        // 先把需要的标量拷出来，避免 next_seq() 的可变借用与 current 的不可变借用冲突。
        let (session_id, focused_node_id, revision) = match self.current.as_ref() {
            Some(cur) => (cur.id, cur.node_id.clone(), self.revision),
            None => panic!("wrap requires an active session"),
        };
        let seq = self.next_seq();
        TextInputEvent { session_id, seq, revision, focused_node_id, command }
    }

    /// 判定事件是否为"迟到/过期"，应被丢弃：
    ///   - session_id 与当前会话不符（焦点已切换）；
    ///   - seq 不大于本会话最近已受理序号（乱序/重复）。
    pub fn is_stale(&self, ev: &TextInputEvent) -> bool {
        match self.current.as_ref() {
            None => true,
            Some(cur) => ev.session_id != cur.id || ev.seq == 0 || ev.seq <= self.last_seen_seq,
        }
    }

    /// 对端受理事件后调用，推进 last_seen_seq（仅当事件属于当前会话且 seq 更大）。
    pub fn accept(&mut self, ev: &TextInputEvent) -> bool {
        match self.current.as_ref() {
            Some(cur) if cur.id == ev.session_id && ev.seq > self.last_seen_seq => {
                self.last_seen_seq = ev.seq;
                true
            }
            _ => false,
        }
    }
}

/// 平台事件 → 语义命令 的适配器。仅产出命令/信封，不做编辑、不持有文本。
pub struct TextInputAdapter {
    pub sessions: InputSessionManager,
}

impl Default for TextInputAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl TextInputAdapter {
    pub fn new() -> Self {
        Self { sessions: InputSessionManager::new() }
    }

    /// 直接按 winit Ime 的三个已解析字段适配（供 lib.rs 分支与单测共用）。
    /// `preedit` 为整串文本；`preedit_cursor` 为 winit 第二参（preedit 内字节光标，None=隐藏）。
    pub fn on_preedit(
        &mut self,
        preedit: &str,
        preedit_cursor: Option<(usize, usize)>,
    ) -> Option<TextInputEvent> {
        // winit 用空串 + None 表示清除 preedit。
        if preedit.is_empty() {
            return self.sessions.emit(TextCommand::CompositionCancel);
        }
        let (s, e) = preedit_cursor.unwrap_or((OFFSET_UNKNOWN as usize, OFFSET_UNKNOWN as usize));
        let (sel_start, sel_end) = if preedit_cursor.is_some() {
            (s as Offset, e as Offset)
        } else {
            (OFFSET_UNKNOWN, OFFSET_UNKNOWN)
        };
        self.sessions.emit(TextCommand::CompositionUpdate {
            text: preedit.to_string(),
            marked_start: OFFSET_UNKNOWN, // 文档级 marked range 由 Go EditorState 维护
            marked_end: OFFSET_UNKNOWN,
            sel_start,
            sel_end,
        })
    }

    /// 整串提交：一次命令携带整串 UTF-8，从根上消除逐 rune 丢字。
    pub fn on_commit(&mut self, text: &str) -> Option<TextInputEvent> {
        self.sessions.emit(TextCommand::CompositionCommit { text: text.to_string() })
    }

    /// 键盘语义：调用方（lib.rs 分支）已完成平台判定，这里只把语义归一成命令。
    pub fn on_semantic_key(&mut self, cmd: SemanticKey) -> Option<TextInputEvent> {
        let c = match cmd {
            SemanticKey::Backspace => TextCommand::DeleteBackward,
            SemanticKey::Delete => TextCommand::DeleteForward,
            SemanticKey::Escape => TextCommand::KeyCommand {
                key: "escape".into(),
                mods: String::new(),
            },
            SemanticKey::KeyCommand { key, mods } => TextCommand::KeyCommand { key, mods },
        };
        self.sessions.emit(c)
    }

    /// 焦点切换：返回按序事件（cancel → blur → focus），天然隔离旧会话迟到事件。
    pub fn on_focus(&mut self, node_id: &str) -> Vec<TextInputEvent> {
        self.sessions.focus(node_id)
    }

    /// 确保存在会话：部分平台/测试注入会跳过 Ime::Enabled 直接来 Preedit/Commit，
    /// 此时兜底建会话，避免事件被无主丢弃（保住文本不丢）。已有会话则 no-op。
    pub fn ensure_session(&mut self, node_id: &str) {
        if self.sessions.current_session_id().is_none() {
            let _ = self.sessions.focus(node_id);
        }
    }

    pub fn on_blur(&mut self) -> Vec<TextInputEvent> {
        self.sessions.blur()
    }
}

/// lib.rs 键盘分支归一化后的语义键（不含修饰键文本回放）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SemanticKey {
    Backspace,
    Delete,
    Escape,
    KeyCommand { key: String, mods: String },
}

/// 键盘语义分类（纯函数，平台无关；winit 的 Key→字符串判定留在 lib.rs）。
///
/// 输入：规范键名（如 "Backspace"/"Escape"/"a"、方向键名），
///       `ctrl`/`alt`/`super`，以及该键是否产生可打印文本。
/// 返回 None 表示"普通字符输入"，交现有 ime_commit 兼容通道（阶段 6 再统一）。
///
/// 要点：
///   - Escape 归一为 key_command("escape")，**不再由 Rust 决定关窗**；
///   - Ctrl+A/C/X/V/Z/Y → select_all/copy/cut/paste/undo/redo；
///     剪贴板读写由 Rust 侧在 lib.rs 填 clipboard_data（这里只给语义）。
pub fn classify_key(
    name: &str,
    ctrl: bool,
    alt: bool,
    super_key: bool,
    has_text: bool,
    mods: &str,
) -> Option<SemanticKey> {
    // 系统级控制键优先级最高（即使带文本也不回放）。
    if name == "Escape" {
        return Some(SemanticKey::Escape);
    }
    if name == "Backspace" {
        return Some(SemanticKey::Backspace);
    }
    if name == "Delete" {
        return Some(SemanticKey::Delete);
    }
    if ctrl && !alt && !super_key {
        let lower = name.to_ascii_lowercase();
        let cmd = match lower.as_str() {
            "a" => "select_all",
            "c" => "copy",
            "x" => "cut",
            "v" => "paste",
            "z" => "undo",
            "y" => "redo",
            _ => return None,
        };
        return Some(SemanticKey::KeyCommand { key: cmd.into(), mods: mods.into() });
    }
    // 普通可打印字符：None → 兼容通道。方向键/Home/End 等无文本非控制键也 None
    // （由 lib.rs 继续发原始 key kind，翻译层消费光标移动）。
    let _ = has_text;
    None
}

/// Legacy 适配：旧 kind → 语义命令（只在协议入口用；内部处理器只认 TextCommand）。
/// 返回 None 表示该 kind 不属于文本编辑事件（click/pointer 等不在此适配）。
pub fn legacy_kind_to_command(kind: &str, text: &str) -> Option<TextCommandSpec> {
    let spec = match kind {
        "ime_commit" | "input" => TextCommandSpec::Commit(text.to_string()),
        "ime_preedit" | "composition" => TextCommandSpec::Update(text.to_string()),
        "backspace" => TextCommandSpec::DeleteBackward,
        "delete" => TextCommandSpec::DeleteForward,
        _ => return None,
    };
    Some(spec)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextCommandSpec {
    Commit(String),
    Update(String),
    DeleteBackward,
    DeleteForward,
}

/// 把统一事件转成 wire 事件，供 lib.rs 的事件分支 fire。
///
/// 渐进兼容：kind 沿用旧名（ime_preedit / ime_commit / key / backspace / focus / blur），
/// Go 侧现有消费者零改动；新字段（session/seq/revision/sel/marked/delete）同时附加，
/// 供新适配层消费。`legacy_kind` 由调用方按命令语义传入。
pub fn to_wire(ev: &TextInputEvent, legacy_kind: &str) -> crate::protocol::InputEvent {
    let mut out = crate::protocol::InputEvent {
        kind: legacy_kind.to_string(),
        node_id: ev.focused_node_id.clone(),
        ..Default::default()
    };
    out.session_id = ev.session_id;
    out.seq = ev.seq;
    out.revision = ev.revision;
    match &ev.command {
        TextCommand::CompositionUpdate { text, marked_start, marked_end, sel_start, sel_end } => {
            out.text = text.clone();
            out.marked_start = *marked_start;
            out.marked_end = *marked_end;
            out.sel_start = *sel_start;
            out.sel_end = *sel_end;
            out.composition_data = text.clone();
        }
        TextCommand::CompositionCommit { text } => {
            // 整串落地：text 一次性带全，Go 侧据此整串 ReplaceRange。
            out.text = text.clone();
        }
        TextCommand::CompositionCancel => {
            // 空 preedit = 清屏；保留会话信封。
            out.text = String::new();
        }
        TextCommand::DeleteSurrounding { before, after } => {
            out.delete_before = *before;
            out.delete_after = *after;
        }
        TextCommand::SetSelection { anchor, head } => {
            out.sel_start = *anchor;
            out.sel_end = *head;
        }
        TextCommand::KeyCommand { key, mods } => {
            out.event = key.clone();
            out.text = key.clone();
            out.mods = mods.clone();
        }
        TextCommand::DeleteBackward | TextCommand::DeleteForward => {
            out.event = String::new();
        }
        TextCommand::Focus { node_id } => {
            out.node_id = node_id.clone();
        }
        TextCommand::Blur { node_id } => {
            out.node_id = node_id.clone();
        }
    }
    out
}

/// UTF-8 byte 边界校验（约束 1：offset 只能落在合法字符边界）。
pub fn is_utf8_boundary(s: &str, off: Offset) -> bool {
    if off < 0 || off as usize > s.len() {
        return false;
    }
    s.is_char_boundary(off as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_keeps_whole_cjk_string() {
        let mut a = TextInputAdapter::new();
        let _ = a.on_focus("in-1");
        let ev = a.on_commit("你好世界").unwrap();
        match ev.command {
            TextCommand::CompositionCommit { text } => assert_eq!(text, "你好世界"),
            other => panic!("expected commit, got {:?}", other),
        }
        // 整串一次事件，不是 4 次逐字符；seq: focus=1, commit=2
        assert_eq!(ev.seq, 2);
    }

    #[test]
    fn preedit_keeps_winit_byte_cursor() {
        let mut a = TextInputAdapter::new();
        let _ = a.on_focus("in-1");
        // winit: Ime::Preedit("啊b", Some((3, 3))) —— 3 是"啊"的字节宽
        let ev = a.on_preedit("啊b", Some((3, 3))).unwrap();
        match ev.command {
            TextCommand::CompositionUpdate { text, sel_start, sel_end, marked_start, marked_end } => {
                assert_eq!(text, "啊b");
                assert_eq!((sel_start, sel_end), (3, 3));
                assert_eq!((marked_start, marked_end), (OFFSET_UNKNOWN, OFFSET_UNKNOWN));
            }
            other => panic!("expected update, got {:?}", other),
        }
    }

    #[test]
    fn empty_preedit_cancels_composition() {
        let mut a = TextInputAdapter::new();
        let _ = a.on_focus("in-1");
        let _ = a.on_preedit("a", Some((1, 1)));
        let ev = a.on_preedit("", None).unwrap();
        assert_eq!(ev.command, TextCommand::CompositionCancel);
    }

    #[test]
    fn seq_is_monotonic_within_session() {
        let mut a = TextInputAdapter::new();
        let _ = a.on_focus("in-1");
        let s1 = a.on_commit("a").unwrap().seq;
        let s2 = a.on_commit("b").unwrap().seq;
        let s3 = a.on_commit("c").unwrap().seq;
        assert!(s1 < s2 && s2 < s3, "seq must be strictly increasing: {s1},{s2},{s3}");
    }

    #[test]
    fn focus_switch_isolates_stale_session() {
        let mut a = TextInputAdapter::new();
        let evs1 = a.on_focus("in-1");
        let ev1 = a.on_commit("旧会话").unwrap();
        // 切焦点：产出 cancel(若在组合中) + blur + focus，session_id 全换
        let evs2 = a.on_focus("in-2");
        let last = evs2.last().unwrap();
        assert_eq!(last.command, TextCommand::Focus { node_id: "in-2".into() });
        assert_ne!(ev1.session_id, last.session_id);
        // 旧会话事件被判过期
        assert!(a.sessions.is_stale(&ev1));
        assert!(!evs1.is_empty());
    }

    #[test]
    fn composing_cancel_emitted_on_focus_switch() {
        let mut a = TextInputAdapter::new();
        let _ = a.on_focus("in-1");
        let _ = a.on_preedit("ni", Some((2, 2))); // composing = true
        let evs = a.on_focus("in-2");
        assert!(evs.iter().any(|e| e.command == TextCommand::CompositionCancel));
        assert!(evs.iter().any(|e| matches!(e.command, TextCommand::Blur { .. })));
    }

    #[test]
    fn no_focus_drops_input() {
        let mut a = TextInputAdapter::new();
        assert!(a.on_commit("x").is_none(), "input without focus must be dropped");
        assert!(a.on_preedit("x", Some((1, 1))).is_none());
    }

    #[test]
    fn accept_rejects_out_of_order_and_wrong_session() {
        let mut a = TextInputAdapter::new();
        let _ = a.on_focus("in-1");
        let e1 = a.on_commit("a").unwrap();
        let e2 = a.on_commit("b").unwrap();
        assert!(a.sessions.accept(&e1));
        assert!(a.sessions.accept(&e2));
        assert!(!a.sessions.accept(&e1), "duplicate/old seq must be rejected");
        let mut forged = e1.clone();
        forged.session_id += 1000;
        assert!(!a.sessions.accept(&forged));
    }

    #[test]
    fn legacy_kinds_map_to_canonical() {
        assert_eq!(
            legacy_kind_to_command("ime_commit", "中文"),
            Some(TextCommandSpec::Commit("中文".into()))
        );
        assert_eq!(legacy_kind_to_command("backspace", ""), Some(TextCommandSpec::DeleteBackward));
        assert_eq!(legacy_kind_to_command("click", ""), None);
    }

    #[test]
    fn classify_key_semantics() {
        assert_eq!(classify_key("Escape", false, false, false, false, ""), Some(SemanticKey::Escape));
        assert_eq!(classify_key("Backspace", false, false, false, false, ""), Some(SemanticKey::Backspace));
        assert_eq!(classify_key("Delete", false, false, false, false, ""), Some(SemanticKey::Delete));
        assert_eq!(
            classify_key("a", true, false, false, true, "ctrl"),
            Some(SemanticKey::KeyCommand { key: "select_all".into(), mods: "ctrl".into() })
        );
        assert_eq!(
            classify_key("V", true, false, false, true, "ctrl"),
            Some(SemanticKey::KeyCommand { key: "paste".into(), mods: "ctrl".into() })
        );
        // Alt+Ctrl 组合不算纯 Ctrl 快捷键，不误判
        assert_eq!(classify_key("a", true, true, false, true, "ctrl+alt"), None);
        // 普通字符 / 方向键 → 兼容通道
        assert_eq!(classify_key("b", false, false, false, true, ""), None);
        assert_eq!(classify_key("Left", false, false, false, false, ""), None);
    }

    #[test]
    fn to_wire_preedit_keeps_sel_and_envelope() {
        let mut a = TextInputAdapter::new();
        let _ = a.on_focus("in-1");
        let ev = a.on_preedit("啊b", Some((3, 3))).unwrap();
        let w = to_wire(&ev, "ime_preedit");
        assert_eq!(w.kind, "ime_preedit"); // 旧 kind 兼容
        assert_eq!(w.text, "啊b");
        assert_eq!((w.sel_start, w.sel_end), (3, 3)); // 字节光标透传
        assert_eq!((w.marked_start, w.marked_end), (OFFSET_UNKNOWN, OFFSET_UNKNOWN));
        assert_eq!(w.session_id, ev.session_id);
        assert_eq!(w.seq, ev.seq);
        assert_eq!(w.composition_data, "啊b");
    }

    #[test]
    fn to_wire_key_command_carries_clipboard_payload() {
        let mut a = TextInputAdapter::new();
        let _ = a.on_focus("in-1");
        let ev = a.on_semantic_key(SemanticKey::KeyCommand {
            key: "paste".into(),
            mods: "ctrl".into(),
        }).unwrap();
        let mut w = to_wire(&ev, "key_command");
        w.clipboard_data = "系统剪贴板内容".into(); // lib.rs 由 Rust 读 OS 剪贴板填
        assert_eq!(w.kind, "key_command");
        assert_eq!(w.event, "paste");
        assert_eq!(w.text, "paste");
        assert_eq!(w.clipboard_data, "系统剪贴板内容");
        assert_eq!(w.mods, "ctrl");
        assert_eq!(w.seq, ev.seq);
    }

    #[test]
    fn to_wire_commit_is_whole_string() {
        let mut a = TextInputAdapter::new();
        let _ = a.on_focus("in-1");
        let ev = a.on_commit("中文输入法一次提交").unwrap();
        let w = to_wire(&ev, "ime_commit");
        assert_eq!(w.kind, "ime_commit");
        assert_eq!(w.text, "中文输入法一次提交"); // 整串，不是首 rune
        assert_eq!(w.seq, ev.seq);
        // commit 不携带 preedit range 字段（避免 Go 误当作替换范围）
        assert_eq!(w.marked_start, 0);
    }

    #[test]
    fn utf8_boundary_rules() {
        let s = "啊b"; // 啊=3字节, b=1字节
        assert!(is_utf8_boundary(s, 0));
        assert!(is_utf8_boundary(s, 3));
        assert!(is_utf8_boundary(s, 4));
        assert!(!is_utf8_boundary(s, 1), "byte 1 is mid-codepoint");
        assert!(!is_utf8_boundary(s, 2));
        assert!(!is_utf8_boundary(s, -1));
        assert!(!is_utf8_boundary(s, 5));
    }
}
