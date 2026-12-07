//! Rust 侧的常驻镜像场景树（Zed 式 retained mode）。
//! 首帧 GRX1 全量建模；后续 GRX2 动作按 nodeID 打补丁，避免每帧传整棵树。

use crate::binprotocol::{FrameView, NodeType};
use std::collections::HashMap;

#[derive(Clone, Debug)]
pub struct SceneNode {
    pub typ: NodeType,
    pub kind: String,
    /// 兼容字符串身份（GRX1 帧/测试构造；GRX3 帧不再携带，为空串）。
    pub id: String,
    /// GRX3 直传的整数节点身份（热路径缓存 key：glyph_cache / emit 签名 /
    /// measured 回传）。0 = NoNode。
    pub nid: u64,
    pub text: String,
    pub props: HashMap<String, String>,
    pub events: Vec<String>,
    pub children: Vec<SceneNode>,
}

impl SceneNode {
    /// 首帧全量建树：先一次性建立「父→子」「节点→事件」整数索引，再递归装配。
    ///
    /// 旧实现每构造一个节点都要 O(N) 扫描全部节点找子节点、O(E) 扫描全部事件，
    /// 整体 O(N²+N·E)——10000 节点约 1 亿次检查。改为两遍索引 + 一遍装配：
    /// T(N,E) = O(N+E)。索引保存的是 usize 下标（不是引用/裸指针），因此场景树
    /// 后续增删节点不会留下失效引用；索引只在本次建树期间栈上存活。
    pub fn from_frame(view: &FrameView<'_>) -> Option<Self> {
        let n = view.node_count;
        if n == 0 {
            return None;
        }

        // 第一遍：parent → 直接子节点下标。DFS 前序下下标递增即子节点顺序。
        // 畸形帧防御：parent >= n 的孤儿节点不入任何索引（与旧版行为一致——
        // 旧版从 root(0) 递归，parent 越界的节点永远不会被访问到）。
        let mut children_map: Vec<Vec<usize>> = vec![Vec::new(); n];
        for ci in 0..n {
            let parent = view.node(ci).parent as usize;
            if parent < n {
                children_map[parent].push(ci);
            }
        }

        // 第二遍：node_index → 事件下标。e 递增即事件顺序（与旧版一致）。
        // 畸形帧防御：node_index >= n 的事件不入索引（旧版同样不会挂到任何节点）。
        let mut events_map: Vec<Vec<usize>> = vec![Vec::new(); n];
        for e in 0..view.event_count {
            let node_index = view.event(e).node_index;
            if node_index < n {
                events_map[node_index].push(e);
            }
        }

        // 第三遍：按索引递归装配（仅整数下标，不持有对 view 树结构的引用）。
        // on_path 环检测：畸形帧若出现 parent 环（如 1→2→1），旧版会无限递归
        // 爆栈；这里按 DAG 的 path 标记防御，正常树无环时零行为差异。
        let mut on_path = vec![false; n];
        Self::build_at(view, 0, &children_map, &events_map, &mut on_path)
    }

    /// 用预建索引在 idx 处装配一个子树。on_path[idx] 标记当前递归栈，防环。
    fn build_at(
        view: &FrameView<'_>,
        idx: usize,
        children_map: &[Vec<usize>],
        events_map: &[Vec<usize>],
        on_path: &mut [bool],
    ) -> Option<Self> {
        if on_path[idx] {
            return None; // 环：跳过回边，避免爆栈（事件泵线程绝不 panic）。
        }
        on_path[idx] = true;

        let nv = view.node(idx);
        let mut props = HashMap::new();
        for p in nv.prop_start..nv.prop_start + nv.prop_count {
            let pv = view.prop(p);
            props.insert(pv.key.to_string(), pv.val.to_string());
        }
        let mut events = Vec::new();
        for &e in &events_map[idx] {
            events.push(view.event(e).name.to_string());
        }
        let mut children = Vec::new();
        for &ci in &children_map[idx] {
            if let Some(child) = Self::build_at(view, ci, children_map, events_map, on_path) {
                children.push(child);
            }
        }

        on_path[idx] = false;
        Some(SceneNode {
            typ: nv.typ,
            kind: nv.kind.to_string(),
            id: nv.id.to_string(),
            nid: nv.node_id,
            text: nv.text.to_string(),
            props,
            events,
            children,
        })
    }

    /// 身份匹配：整数身份优先（GRX3 热路径），字符串身份兜底（GRX1/测试）。
    /// target 可为十进制字符串（GRX2 delta 的池字符串 / C ABI 回传）或任意旧 id。
    pub(crate) fn matches(&self, target: &str) -> bool {
        if !self.id.is_empty() && self.id == target {
            return true;
        }
        if self.nid != 0 {
            if let Ok(t) = target.trim().parse::<u64>() {
                return self.nid == t;
            }
        }
        false
    }

    /// 按 nodeID 递归查找可变引用。
    /// 命中节点 → 根的祖先链（含命中节点自身，由内向外）。hover 光标
    /// （CSS cursor 继承属性）沿链找第一个声明者；找不到返回空 Vec。
    pub fn find_ancestors(&self, id: &str) -> Vec<&SceneNode> {
        fn walk<'a>(n: &'a SceneNode, id: &str, path: &mut Vec<&'a SceneNode>) -> bool {
            path.push(n);
            if n.matches(id) {
                return true;
            }
            for c in &n.children {
                if walk(c, id, path) {
                    return true;
                }
            }
            path.pop();
            false
        }
        let mut path = Vec::new();
        if walk(self, id, &mut path) {
            // path 是 根→命中；反转成 由内向外。
            path.reverse();
        }
        path
    }

    pub fn find_nid_mut(&mut self, nid: u64) -> Option<&mut SceneNode> {
        if self.nid == nid && nid != 0 {
            return Some(self);
        }
        for c in &mut self.children {
            if let Some(found) = c.find_nid_mut(nid) {
                return Some(found);
            }
        }
        None
    }

    /// 统计子树节点数（含自身）。Inspector 内存面板节流采样用。
    pub fn count_nodes(&self) -> u32 {
        1 + self.children.iter().map(|c| c.count_nodes()).sum::<u32>()
    }

    pub fn find_mut(&mut self, id: &str) -> Option<&mut SceneNode> {
        if self.matches(id) {
            return Some(self);
        }
        for c in &mut self.children {
            if let Some(found) = c.find_mut(id) {
                return Some(found);
            }
        }
        None
    }

    /// 找到直接子节点中 id == child_id 的位置。
    fn child_index(&self, child_id: &str) -> Option<usize> {
        self.children.iter().position(|c| c.matches(child_id))
    }
}

// ---- GRX2/GRX3 动作帧解析 ----
//
// GRX2：magic 0x3258_5247，动作 24 字节，node/child/before id 走字符串池。
// GRX3：magic 0x3358_5247，动作 48 字节，id 全部 u64 直传（NodeID 本就是
// uint64，字符串化纯属传输负担）：
//   o+0  kind u8 | o+8 node_id u64 | o+16 child_id u64 | o+24 before_id u64
//   o+32 key_off u32 | o+36 blob_off u32 | o+40 val_off u32 | o+44 blob_len u32

const DELTA_MAGIC: u32 = 0x3258_5247; // "GRX2"
// GRX3 增量帧独立 magic（"GRX3D"）：全量帧占用 0x3358_5247。二者若共用，
// Renderer::apply_frame 先试 FrameView::parse 会把增量帧误判为全量快照，
// 字段错位后 pool_str 读越界 offset → panic 杀死事件泵线程（GUI E2E 场景
// 10 之后所有交互失效的根因）。与 Go 侧 deltaMagicV3 同步。
const DELTA_MAGIC_V3: u32 = 0x3358_5248;
const DELTA_HEADER: usize = 16;
const ACTION_SZ: usize = 24;
const ACTION_SZ_V3: usize = 48;
const ACT_SET_ATTR: u8 = 0;
const ACT_SET_TEXT: u8 = 1;
const ACT_SET_HANDLE: u8 = 2;
const ACT_INSERT_BEFORE: u8 = 3;
const ACT_REMOVE_CHILD: u8 = 4;
const ACT_MOVE_CHILD: u8 = 5;
const ACT_REPLACE_CHILDREN: u8 = 6;

// 与 binprotocol.rs 同理：解析在事件泵线程，越界绝不 panic。
fn u32at(b: &[u8], o: usize) -> u32 {
    let s = match b.get(o..o + 4) {
        Some(s) => s,
        None => return 0,
    };
    u32::from_le_bytes([s[0], s[1], s[2], s[3]])
}
fn u16at(b: &[u8], o: usize) -> u16 {
    let s = match b.get(o..o + 2) {
        Some(s) => s,
        None => return 0,
    };
    u16::from_le_bytes([s[0], s[1]])
}
fn u64at(b: &[u8], o: usize) -> u64 {
    match b.get(o..o + 8) {
        Some(s) => u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]),
        None => 0,
    }
}

/// 解码后的统一动作意图（GRX2 字符串 id → parse 成 u64；GRX3 直读 u64）。
/// id = 0 表示「无」——找不到目标节点时动作被丢弃（Host 全量重建兜底）。
struct ActionIntent {
    kind: u8,
    node_id: u64,
    child_id: u64,
    before_id: u64,
    key: String,
    val: String,
    blob_off: u32,
    blob_len: u32,
}

pub struct DeltaView<'a> {
    buf: &'a [u8],
    count: usize,
    pool_off: usize,
    /// 内嵌子树 blob 区起点 = pool_off + pool_len。
    blob_off: usize,
    action_sz: usize,
}

impl<'a> DeltaView<'a> {
    pub fn parse(buf: &'a [u8]) -> Option<Self> {
        if buf.len() < DELTA_HEADER {
            return None;
        }
        let action_sz = match u32at(buf, 0) {
            DELTA_MAGIC => ACTION_SZ,
            DELTA_MAGIC_V3 => ACTION_SZ_V3,
            _ => return None,
        };
        let count = u32at(buf, 8) as usize;
        let pool_len = u32at(buf, 12) as usize;
        let pool_off = DELTA_HEADER + count.checked_mul(action_sz)?;
        let blob_off = pool_off + pool_len;
        if blob_off > buf.len() {
            return None;
        }
        Some(DeltaView {
            buf,
            count,
            pool_off,
            blob_off,
            action_sz,
        })
    }

    fn pool_str(&self, off: u32) -> &'a str {
        let o = self.pool_off + off as usize;
        let len = u16at(self.buf, o) as usize;
        let s = match self.buf.get(o + 2..o + 2 + len) {
            Some(s) => s,
            None => return "",
        };
        std::str::from_utf8(s).unwrap_or("")
    }

    /// 从 blob 区解析一棵内嵌子树（GRX1/GRX3 迷你帧）。
    fn subtree(&self, off: u32, len: u32) -> Option<SceneNode> {
        let start = self.blob_off + off as usize;
        let end = start + len as usize;
        if end > self.buf.len() {
            return None;
        }
        let view = FrameView::parse(&self.buf[start..end])?;
        SceneNode::from_frame(&view)
    }

    /// 解码第 i 条动作（按协议版本分派读取，输出统一意图）。
    fn action(&self, i: usize) -> Option<ActionIntent> {
        let o = DELTA_HEADER + i * self.action_sz;
        let kind = match self.buf.get(o) {
            Some(k) => *k,
            None => return None,
        };
        let (node_raw, child_raw, before_raw, key_off, blob_off, val_off, blob_len) =
            if self.action_sz == ACTION_SZ_V3 {
                (
                    u64at(self.buf, o + 8),
                    u64at(self.buf, o + 16),
                    u64at(self.buf, o + 24),
                    u32at(self.buf, o + 32),
                    u32at(self.buf, o + 36),
                    u32at(self.buf, o + 40),
                    u32at(self.buf, o + 44),
                )
            } else {
                // GRX2（Go serialize_delta.go 语义）：node/before/child（Remove、
                // Move）/key/val（Set 系）走字符串池；Insert/Replace 的 child 槽
                // 是 blob 偏移直放、val 槽是 blob 长度直放。
                let structural = matches!(kind, ACT_INSERT_BEFORE | ACT_REPLACE_CHILDREN);
                let node_s = self.pool_str(u32at(self.buf, o + 4));
                let before_s = self.pool_str(u32at(self.buf, o + 12));
                let (child_id, blob_off_v) = if structural {
                    (0u64, u32at(self.buf, o + 8))
                } else {
                    (
                        self.pool_str(u32at(self.buf, o + 8))
                            .trim()
                            .parse::<u64>()
                            .unwrap_or(0),
                        0,
                    )
                };
                let (val_v, blob_len_v) = if structural {
                    (String::new(), u32at(self.buf, o + 20))
                } else {
                    (self.pool_str(u32at(self.buf, o + 20)).to_string(), 0u32)
                };
                return Some(ActionIntent {
                    kind,
                    node_id: node_s.trim().parse::<u64>().unwrap_or(0),
                    child_id,
                    before_id: before_s.trim().parse::<u64>().unwrap_or(0),
                    key: if matches!(kind, ACT_SET_ATTR | ACT_SET_HANDLE) {
                        self.pool_str(u32at(self.buf, o + 16)).to_string()
                    } else {
                        String::new()
                    },
                    val: val_v,
                    blob_off: blob_off_v,
                    blob_len: blob_len_v,
                });
            };
        let key = if matches!(kind, ACT_SET_ATTR | ACT_SET_HANDLE) {
            self.pool_str(key_off).to_string()
        } else {
            String::new()
        };
        let val = if matches!(kind, ACT_SET_ATTR | ACT_SET_TEXT) {
            self.pool_str(val_off).to_string()
        } else {
            String::new()
        };
        Some(ActionIntent {
            kind,
            node_id: node_raw,
            child_id: child_raw,
            before_id: before_raw,
            key,
            val,
            blob_off,
            blob_len,
        })
    }

    /// 把动作应用到镜像树。返回应用的动作数。
    ///
    /// 分两阶段：
    ///  ① 属性/文本/事件动作就地修改（互不依赖，按序 apply）。
    ///  ② 结构动作先解析成「意图」数据，再逐个执行，避开 Rust 借用冲突。
    /// 查找统一走 nid（u64）优先 + 字符串兜底：GRX3 直传整数身份，
    /// GRX2 字符串 parse 后同路径。
    pub fn apply(&self, root: &mut SceneNode) -> usize {
        let mut applied = 0;

        // 阶段①：非结构动作。
        for i in 0..self.count {
            let Some(a) = self.action(i) else { continue };
            if matches!(
                a.kind,
                ACT_INSERT_BEFORE | ACT_REMOVE_CHILD | ACT_MOVE_CHILD | ACT_REPLACE_CHILDREN
            ) {
                continue;
            }
            let target = a.node_id.to_string();
            if let Some(n) = root.find_mut(&target) {
                match a.kind {
                    ACT_SET_ATTR => {
                        n.props.insert(a.key, a.val);
                    }
                    ACT_SET_TEXT => {
                        n.text = a.val;
                    }
                    ACT_SET_HANDLE => {
                        if !n.events.iter().any(|e| e == &a.key) {
                            n.events.push(a.key);
                        }
                    }
                    _ => {}
                }
                applied += 1;
            }
        }

        // 阶段②：结构动作。先解码为意图，再执行。
        enum StructOp {
            Insert {
                parent: u64,
                child: SceneNode,
                before: u64,
            },
            Remove {
                parent: u64,
                child_id: u64,
            },
            Move {
                parent: u64,
                child_id: u64,
                before: u64,
            },
            Replace {
                parent: u64,
                sub: SceneNode,
            },
        }
        let mut ops: Vec<StructOp> = Vec::new();
        for i in 0..self.count {
            let Some(a) = self.action(i) else { continue };
            match a.kind {
                ACT_INSERT_BEFORE => {
                    if let Some(child) = self.subtree(a.blob_off, a.blob_len) {
                        ops.push(StructOp::Insert {
                            parent: a.node_id,
                            child,
                            before: a.before_id,
                        });
                    }
                }
                ACT_REMOVE_CHILD => {
                    ops.push(StructOp::Remove {
                        parent: a.node_id,
                        child_id: a.child_id,
                    });
                }
                ACT_MOVE_CHILD => {
                    ops.push(StructOp::Move {
                        parent: a.node_id,
                        child_id: a.child_id,
                        before: a.before_id,
                    });
                }
                ACT_REPLACE_CHILDREN => {
                    if let Some(sub) = self.subtree(a.blob_off, a.blob_len) {
                        ops.push(StructOp::Replace {
                            parent: a.node_id,
                            sub,
                        });
                    }
                }
                _ => {}
            }
        }
        for op in ops {
            let ok = match op {
                StructOp::Insert {
                    parent,
                    child,
                    before,
                } => root
                    .find_mut(&parent.to_string())
                    .map(|p| p.insert_child_before(child, before))
                    .unwrap_or(false),
                StructOp::Remove { parent, child_id } => {
                    if let Some(p) = root.find_mut(&parent.to_string()) {
                        if let Some(pos) = p.child_index_nid(child_id) {
                            p.children.remove(pos);
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                }
                StructOp::Move {
                    parent,
                    child_id,
                    before,
                } => {
                    if let Some(p) = root.find_mut(&parent.to_string()) {
                        if let Some(pos) = p.child_index_nid(child_id) {
                            let node = p.children.remove(pos);
                            // before 可能是被移动节点自身之后的位置；remove 后重新查找锚点。
                            if before == 0 {
                                p.children.push(node);
                                true
                            } else if let Some(ins) = p.child_index_nid(before) {
                                p.children.insert(ins, node);
                                true
                            } else {
                                // 锚点缺失则退回末尾，保证不丢节点。
                                p.children.push(node);
                                true
                            }
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                }
                StructOp::Replace { parent, sub } => root
                    .find_mut(&parent.to_string())
                    .map(|p| {
                        p.children = sub.children;
                        true
                    })
                    .unwrap_or(false),
            };
            if ok {
                applied += 1;
            }
        }
        applied
    }
}

impl SceneNode {
    /// 找直接子节点中 nid == id 的位置（0 = 末尾锚点/无目标，返回 None）。
    fn child_index_nid(&self, nid: u64) -> Option<usize> {
        if nid == 0 {
            return None;
        }
        self.children.iter().position(|c| c.nid == nid)
    }

    /// 在 nid 之前插入子树；nid = 0（NoNode）追加末尾。返回是否成功。
    fn insert_child_before(&mut self, child: SceneNode, before: u64) -> bool {
        if before == 0 {
            self.children.push(child);
            return true;
        }
        if let Some(pos) = self.child_index_nid(before) {
            self.children.insert(pos, child);
            return true;
        }
        // 整数身份找不到时兜底字符串锚点（GRX1 测试/非数字 id 场景）。
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put32(b: &mut [u8], o: usize, v: u32) {
        b[o..o + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn pool_str(buf: &mut Vec<u8>, s: &str) -> u32 {
        let off = buf.len() as u32;
        buf.extend_from_slice(&(s.len() as u16).to_le_bytes());
        buf.extend_from_slice(s.as_bytes());
        off
    }

    /// 构造一个最小 GRX1 帧：N 个 text 节点，全部 parent=0（root），root 为 Div。
    /// 返回字节；root id="sub"，children id 依次 "c0","c1"...
    fn make_grx1(ids: &[&str]) -> Vec<u8> {
        let mut pool: Vec<u8> = Vec::new();
        let sub_id = pool_str(&mut pool, "sub");
        // 节点：0=root(Div), 1..=children(Text)
        let n = 1 + ids.len();
        let mut nodes = vec![0u8; n * 32];
        // root
        nodes[0] = 1; // Div
        put32(&mut nodes, 4, 0); // kind_off=0
        put32(&mut nodes, 8, sub_id);
        put32(&mut nodes, 22, ids.len() as u32 * 0); // placeholder
                                                     // child_count at offset 22 (u16)
        nodes[22..24].copy_from_slice(&(ids.len() as u16).to_le_bytes());
        put32(&mut nodes, 24, 0xFFFFFFFF);
        for (i, id) in ids.iter().enumerate() {
            let o = (i + 1) * 32;
            nodes[o] = 2; // Text
            let idoff = pool_str(&mut pool, id);
            let textoff = pool_str(&mut pool, id);
            put32(&mut nodes, o + 8, idoff);
            put32(&mut nodes, o + 12, textoff);
            put32(&mut nodes, o + 24, 0); // parent = root index 0
        }
        // pool 需要放在所有字符串构造完之后（ids 的 pool_str 在循环里追加）
        let total = 24 + nodes.len() + pool.len();
        let mut buf = vec![0u8; total];
        put32(&mut buf, 0, 0x3158_5247);
        put32(&mut buf, 4, 100);
        put32(&mut buf, 8, 100);
        put32(&mut buf, 12, n as u32);
        put32(&mut buf, 16, 0); // prop_count
        put32(&mut buf, 20, pool.len() as u32);
        buf[24..24 + nodes.len()].copy_from_slice(&nodes);
        buf[24 + nodes.len()..].copy_from_slice(&pool);
        buf
    }

    /// 构造 GRX2 帧。actions: [(kind, node_id, child_or_bloboff, before_id, blob_or_len)]
    /// blob: 追加的 blob 区。child_off 用 blob 区内的绝对偏移（相对于 blob 起点）。
    /// 语义与 Go serialize_delta.go 一致：Insert/Replace 的 child/val 槽是 blob
    /// 偏移/长度（数字直放）；其余动作的槽是 id/文本字符串（进池）。
    fn make_grx2(actions: &[(u8, &str, &str, &str, &str)], blob: &[u8]) -> Vec<u8> {
        let mut pool: Vec<u8> = Vec::new();
        let mut act_bytes = vec![0u8; actions.len() * 24];
        for (i, (kind, node, c, before, val)) in actions.iter().enumerate() {
            let o = i * 24;
            act_bytes[o] = *kind;
            put32(&mut act_bytes, o + 4, pool_str(&mut pool, node));
            let structural = matches!(*kind, ACT_INSERT_BEFORE | ACT_REPLACE_CHILDREN);
            let c_off = if structural {
                c.parse::<u32>().unwrap_or(0) // blob off 直放
            } else {
                pool_str(&mut pool, c) // id 字符串进池
            };
            put32(&mut act_bytes, o + 8, c_off);
            put32(&mut act_bytes, o + 12, pool_str(&mut pool, before));
            put32(&mut act_bytes, o + 16, 0);
            let v_off = if structural {
                val.parse::<u32>().unwrap_or(0) // blob len 直放
            } else {
                pool_str(&mut pool, val) // 文本/值进池
            };
            put32(&mut act_bytes, o + 20, v_off);
        }
        let total = 16 + act_bytes.len() + pool.len() + blob.len();
        let mut buf = vec![0u8; total];
        put32(&mut buf, 0, 0x3258_5247);
        put32(&mut buf, 4, 100);
        put32(&mut buf, 8, actions.len() as u32);
        put32(&mut buf, 12, pool.len() as u32);
        let mut o = 16;
        buf[o..o + act_bytes.len()].copy_from_slice(&act_bytes);
        o += act_bytes.len();
        buf[o..o + pool.len()].copy_from_slice(&pool);
        o += pool.len();
        buf[o..].copy_from_slice(blob);
        buf
    }

    fn base_tree() -> SceneNode {
        SceneNode {
            typ: NodeType::Div,
            kind: "div".into(),
            id: "r".into(),
            nid: 10,
            text: String::new(),
            props: Default::default(),
            events: vec![],
            children: vec![
                SceneNode {
                    typ: NodeType::Text,
                    kind: "".into(),
                    id: "a".into(),
                    nid: 11,
                    text: "A".into(),
                    props: Default::default(),
                    events: vec![],
                    children: vec![],
                },
                SceneNode {
                    typ: NodeType::Text,
                    kind: "".into(),
                    id: "b".into(),
                    nid: 12,
                    text: "B".into(),
                    props: Default::default(),
                    events: vec![],
                    children: vec![],
                },
                SceneNode {
                    typ: NodeType::Text,
                    kind: "".into(),
                    id: "c".into(),
                    nid: 13,
                    text: "C".into(),
                    props: Default::default(),
                    events: vec![],
                    children: vec![],
                },
            ],
        }
    }

    fn ids(root: &SceneNode) -> Vec<&str> {
        root.children.iter().map(|c| c.id.as_str()).collect()
    }

    /// 构造 GRX3 delta 帧（48B 动作，u64 直传）。
    /// actions: [(kind, node_id, child_id, before_id, blob_off, blob_len, val_str)]
    fn make_grx3_delta(actions: &[(u8, u64, u64, u64, u32, u32, &str)], blob: &[u8]) -> Vec<u8> {
        let mut pool: Vec<u8> = Vec::new();
        let mut act_bytes = vec![0u8; actions.len() * 48];
        for (i, (kind, node, child, before, boff, blen, val)) in actions.iter().enumerate() {
            let o = i * 48;
            act_bytes[o] = *kind;
            act_bytes[o + 8..o + 16].copy_from_slice(&node.to_le_bytes());
            act_bytes[o + 16..o + 24].copy_from_slice(&child.to_le_bytes());
            act_bytes[o + 24..o + 32].copy_from_slice(&before.to_le_bytes());
            put32(&mut act_bytes, o + 32, 0); // key_off（本测试不用）
            put32(&mut act_bytes, o + 36, *boff);
            let voff = pool_str(&mut pool, val);
            put32(&mut act_bytes, o + 40, voff);
            put32(&mut act_bytes, o + 44, *blen);
        }
        let total = 16 + act_bytes.len() + pool.len() + blob.len();
        let mut buf = vec![0u8; total];
        put32(&mut buf, 0, DELTA_MAGIC_V3); // GRX3D：独立于全量帧的 magic
        put32(&mut buf, 4, 100);
        put32(&mut buf, 8, actions.len() as u32);
        put32(&mut buf, 12, pool.len() as u32);
        let mut o = 16;
        buf[o..o + act_bytes.len()].copy_from_slice(&act_bytes);
        o += act_bytes.len();
        buf[o..o + pool.len()].copy_from_slice(&pool);
        o += pool.len();
        buf[o..].copy_from_slice(blob);
        buf
    }

    /// 构造 GRX3 全量帧（40B 节点，尾部 u64 node_id 直传，id 池槽为空串）。
    fn make_grx3_frame() -> Vec<u8> {
        let mut pool: Vec<u8> = Vec::new();
        let empty = pool_str(&mut pool, "");
        let n = 3; // root + 2 texts
        let mut buf = vec![0u8; 24 + n * 40 + pool.len()];
        put32(&mut buf, 0, 0x3358_5247);
        put32(&mut buf, 4, 100);
        put32(&mut buf, 8, 100);
        put32(&mut buf, 12, n as u32);
        put32(&mut buf, 16, 0);
        put32(&mut buf, 20, pool.len() as u32);
        // root
        buf[24] = 1; // Div
        put32(&mut buf, 24 + 4, 0); // kind_off=0
        put32(&mut buf, 24 + 8, empty);
        put32(&mut buf, 24 + 24, 0xFFFFFFFF);
        buf[24 + 22..24 + 24].copy_from_slice(&2u16.to_le_bytes());
        buf[24 + 32..24 + 40].copy_from_slice(&77u64.to_le_bytes()); // node_id
        for i in 0..2u64 {
            let o = 24 + ((i + 1) as usize) * 40;
            buf[o] = 2; // Text
            put32(&mut buf, o + 8, empty);
            put32(&mut buf, o + 24, 0); // parent = root
            buf[o + 32..o + 40].copy_from_slice(&(100 + i).to_le_bytes());
        }
        buf[24 + n * 40..].copy_from_slice(&pool);
        buf
    }

    #[test]
    fn remove_child() {
        let mut root = base_tree();
        let g2 = make_grx2(&[(ACT_REMOVE_CHILD, "10", "11", "", "")], &[]);
        let v = DeltaView::parse(&g2).unwrap();
        assert_eq!(v.apply(&mut root), 1);
        assert_eq!(ids(&root), ["b", "c"]);
    }

    #[test]
    fn move_child_before() {
        let mut root = base_tree();
        // 把 a 移到 c 之前 → b, a, c
        let g2 = make_grx2(&[(ACT_MOVE_CHILD, "10", "11", "13", "")], &[]);
        let v = DeltaView::parse(&g2).unwrap();
        assert_eq!(v.apply(&mut root), 1);
        assert_eq!(ids(&root), ["b", "a", "c"]);
    }

    #[test]
    fn move_child_to_end() {
        let mut root = base_tree();
        let g2 = make_grx2(&[(ACT_MOVE_CHILD, "10", "11", "", "")], &[]);
        let v = DeltaView::parse(&g2).unwrap();
        v.apply(&mut root);
        assert_eq!(ids(&root), ["b", "c", "a"]);
    }

    #[test]
    fn insert_before() {
        let mut root = base_tree();
        let blob = make_grx1(&["d"]);
        // Insert: c=blob offset(0), before="12", val=blob len
        let g2 = make_grx2(
            &[(ACT_INSERT_BEFORE, "10", "0", "12", &blob.len().to_string())],
            &blob,
        );
        let v = DeltaView::parse(&g2).unwrap();
        assert_eq!(v.apply(&mut root), 1);
        // 插入的是整棵子树（id="sub"），位于 b 之前
        assert_eq!(ids(&root), ["a", "sub", "b", "c"]);
    }

    #[test]
    fn replace_children() {
        let mut root = base_tree();
        let blob = make_grx1(&["x", "y"]);
        let g2 = make_grx2(
            &[(ACT_REPLACE_CHILDREN, "10", "0", "", &blob.len().to_string())],
            &blob,
        );
        let v = DeltaView::parse(&g2).unwrap();
        assert_eq!(v.apply(&mut root), 1);
        // Replace 用子树 children 覆盖 → x, y
        assert_eq!(ids(&root), ["x", "y"]);
    }

    // ---------- GRX3：NodeID uint64 直传 ----------

    #[test]
    fn grx3_frame_parses_node_id() {
        let buf = make_grx3_frame();
        let view = FrameView::parse(&buf).expect("GRX3 帧应可解析");
        assert_eq!(view.node_count, 3);
        let root = view.node(0);
        assert_eq!(root.node_id, 77, "GRX3 直传 node_id");
        assert_eq!(root.id, "", "GRX3 帧不再携带 id 字符串");
        assert_eq!(root.child_count, 2);
        assert_eq!(view.node(1).node_id, 100);
        assert_eq!(view.node(2).node_id, 101);
        // GRX3 建树 → nid 就位、id 为空串
        let tree = SceneNode::from_frame(&view).unwrap();
        assert_eq!(tree.nid, 77);
        assert_eq!(tree.children[0].nid, 100);
    }

    #[test]
    fn grx3_delta_u64_ids() {
        let mut root = base_tree();
        // Remove child nid=11（a），Move nid=13（c）到 nid=12（b）之前
        let g3 = make_grx3_delta(
            &[
                (ACT_REMOVE_CHILD, 10, 11, 0, 0, 0, ""),
                (ACT_MOVE_CHILD, 10, 13, 12, 0, 0, ""),
            ],
            &[],
        );
        let v = DeltaView::parse(&g3).expect("GRX3 delta 应可解析");
        assert_eq!(v.apply(&mut root), 2);
        assert_eq!(
            ids(&root),
            ["c", "b"],
            "remove a → [b,c]，move c before b → [c,b]"
        );
    }

    #[test]
    fn grx3_delta_insert_before() {
        let mut root = base_tree();
        let blob = make_grx1(&["d"]);
        // 在 nid=12（b）之前插入子树
        let g3 = make_grx3_delta(
            &[(ACT_INSERT_BEFORE, 10, 0, 12, 0, blob.len() as u32, "")],
            &blob,
        );
        let v = DeltaView::parse(&g3).unwrap();
        assert_eq!(v.apply(&mut root), 1);
        assert_eq!(ids(&root), ["a", "sub", "b", "c"]);
    }

    #[test]
    fn grx3_delta_set_attr_and_text() {
        let mut root = base_tree();
        let g3 = make_grx3_delta(
            &[
                (ACT_SET_ATTR, 11, 0, 0, 0, 0, "#ff0000"),
                (ACT_SET_TEXT, 13, 0, 0, 0, 0, "Z"),
            ],
            &[],
        );
        let v = DeltaView::parse(&g3).unwrap();
        assert_eq!(v.apply(&mut root), 2);
        // attr 动作需要 key——GRX3 的 key_off 槽；本 helper 未写 key 池，
        // key 为空串插入 HashMap 验证通道畅通即可。
        assert_eq!(root.children[2].text, "Z");
    }

    // ---------- 畸形帧防御：解析在事件泵线程，越界绝不 panic ----------

    #[test]
    fn scalar_readers_out_of_range_return_zero() {
        let b = [0x78u8, 0x56, 0x34, 0x12];
        assert_eq!(u32at(&b, 0), 0x1234_5678, "对齐读取应正确");
        assert_eq!(u32at(&b, 1), 0, "未对齐越界应返回 0");
        assert_eq!(u32at(&b, 8), 0, "完全越界应返回 0");
        assert_eq!(u32at(&[], 0), 0, "空 buffer 应返回 0");
        assert_eq!(u16at(&b, 0), 0x5678);
        assert_eq!(u16at(&b, 3), 0, "尾部 1 字节不足应返回 0");
        assert_eq!(u16at(&b, 100), 0);
        let b8 = [1u8, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(u64at(&b8, 0), 1);
        assert_eq!(u64at(&b8, 4), 0, "8 字节读到尾部应返回 0");
        assert_eq!(u64at(&b8, 0), 1, "重复读取不应改变 buffer");
    }

    #[test]
    fn delta_view_parse_rejects_malformed_buffers() {
        assert!(DeltaView::parse(&[]).is_none(), "空 buffer 应拒绝");
        assert!(DeltaView::parse(&[0u8; 15]).is_none(), "短于 header 应拒绝");
        let mut bad_magic = vec![0u8; 16];
        put32(&mut bad_magic, 0, 0xDEAD_BEEF);
        assert!(DeltaView::parse(&bad_magic).is_none(), "非法 magic 应拒绝");

        // count 巨大 → checked_mul 溢出或 pool_off 越界 → None，绝不 panic。
        let mut huge_count = vec![0u8; 16];
        put32(&mut huge_count, 0, DELTA_MAGIC);
        put32(&mut huge_count, 8, u32::MAX);
        assert!(DeltaView::parse(&huge_count).is_none(), "GRX2 巨大 count 应拒绝");
        let mut huge_count3 = vec![0u8; 16];
        put32(&mut huge_count3, 0, DELTA_MAGIC_V3);
        put32(&mut huge_count3, 8, u32::MAX);
        assert!(DeltaView::parse(&huge_count3).is_none(), "GRX3 巨大 count 应拒绝");

        // pool_len 越界 → blob_off > buf.len() → None。
        let mut huge_pool = vec![0u8; 16];
        put32(&mut huge_pool, 0, DELTA_MAGIC);
        put32(&mut huge_pool, 12, u32::MAX);
        assert!(DeltaView::parse(&huge_pool).is_none(), "巨大 pool_len 应拒绝");
    }

    #[test]
    fn delta_pool_str_out_of_range_is_empty() {
        let g2 = make_grx2(&[], &[]);
        let v = DeltaView::parse(&g2).unwrap();
        assert_eq!(v.pool_str(u32::MAX), "", "越界 offset 应返回空串");
        assert_eq!(v.pool_str(1000), "");
        assert_eq!(v.pool_str(0), ""); // 空池首槽
    }

    #[test]
    fn delta_action_out_of_range_never_panics() {
        let g2 = make_grx2(&[(ACT_SET_TEXT, "10", "", "", "x")], &[]);
        let v = DeltaView::parse(&g2).unwrap();
        let a0 = v.action(0).expect("第 0 条应有效");
        assert_eq!(a0.kind, ACT_SET_TEXT);
        assert_eq!(a0.node_id, 10);
        // 紧邻的 index 可能落入 pool/blob 区：零拷贝解析对越界字段一律安全降级，
        // 读到垃圾数据但绝不 unwind——这正是事件泵线程所需的"坏帧不 panic"契约。
        for i in 1..8 {
            let _ = v.action(i);
        }
        // 远超 buffer 的 index：kind 槽无字节 → None。
        assert!(v.action(10_000).is_none(), "远超 buffer 的 index 应返回 None");
    }

    #[test]
    fn delta_apply_with_corrupt_pool_offset_does_not_panic() {
        let mut root = base_tree();
        let mut g2 = make_grx2(&[(ACT_SET_TEXT, "10", "", "", "hacked")], &[]);
        // 篡改第 0 条 action 的 node_id 池 offset 为越界值：pool_str 返回空串，
        // parse::<u64>()=0 → 找不到目标节点 → 动作被安全丢弃，绝不 panic。
        put32(&mut g2, 16 + 4, u32::MAX);
        let v = DeltaView::parse(&g2).unwrap();
        assert_eq!(v.apply(&mut root), 0, "坏 offset 的动作应被跳过");
        assert_eq!(ids(&root), ["a", "b", "c"], "镜像树不应被破坏");
    }

    #[test]
    fn grx3_delta_corrupt_blob_offset_does_not_panic() {
        let mut root = base_tree();
        let mut g3 = make_grx3_delta(&[(ACT_INSERT_BEFORE, 10, 0, 12, 0, 4, "")], &[]);
        // blob_off/blob_len 指向不存在的 blob 区：subtree() 应返回 None，动作丢弃。
        put32(&mut g3, 16 + 36, u32::MAX);
        put32(&mut g3, 16 + 44, 100);
        let v = DeltaView::parse(&g3).unwrap();
        let _ = v.apply(&mut root);
        assert_eq!(ids(&root), ["a", "b", "c"], "坏 blob 不应破坏镜像树");
    }

    #[test]
    fn truncated_delta_frames_never_panic() {
        let full = make_grx2(&[(ACT_SET_TEXT, "10", "", "", "hello")], &[]);
        // 逐一截断到各种长度，parse 可能返回 None，但任何长度都不能 panic。
        for n in 0..full.len() {
            let slice = &full[..n];
            if let Some(v) = DeltaView::parse(slice) {
                let mut root = base_tree();
                let _ = v.apply(&mut root);
            }
        }
    }

    #[test]
    fn delta_magics_are_distinct_from_all_frame_magics() {
        // 全量帧 magic：GRX1=0x31585247、GRX3=0x33585247。
        // delta magic 若与任一全量帧相同，FrameView::parse 先试会把 delta
        // 误判成全量快照 → 字段错位 → pool_str 越界 → panic（真实历史 bug）。
        let frame_magics = [0x3158_5247u32, 0x3358_5247];
        for &dm in &[DELTA_MAGIC, DELTA_MAGIC_V3] {
            for &fm in &frame_magics {
                assert_ne!(dm, fm, "delta magic 0x{dm:08X} 不得等于全量帧 magic 0x{fm:08X}");
            }
        }
        assert_ne!(DELTA_MAGIC, DELTA_MAGIC_V3, "GRX2/GRX3 delta magic 必须不同");
    }

    #[test]
    fn count_nodes_includes_self_and_descendants() {
        let root = base_tree();
        assert_eq!(root.count_nodes(), 4, "root + 3 个文本子节点");
        assert_eq!(root.children[0].count_nodes(), 1, "叶子节点为 1");
    }

    #[test]
    fn find_nid_mut_locates_exact_node_and_edits_props() {
        let mut root = base_tree();
        // 精准定位中间子节点 nid=12，写入属性覆盖。
        let node = root.find_nid_mut(12).expect("nid=12 应存在");
        node.props.insert("bg".into(), "#ff0000".into());
        assert_eq!(root.children[1].props.get("bg").map(String::as_str), Some("#ff0000"));
        // 其他节点不受影响。
        assert!(root.children[0].props.is_empty());
        assert_eq!(root.find_nid_mut(99).is_none(), true, "不存在的 nid 应返回 None");
        // nid=0 是哨兵，不应命中 root（避免误编辑）。
        assert!(root.find_nid_mut(0).is_none());
    }

    // ---------- 首帧索引化构建的回归测试 ----------

    /// 通用 GRX1 帧构造。specs[i] = (parent, id, props, events)。
    /// extra_events 直接指定 (node_index, name)，用于注入越界 node_index。
    fn make_frame(
        specs: &[(u32, String, Vec<(String, String)>, Vec<String>)],
        extra_events: &[(usize, String)],
    ) -> Vec<u8> {
        let n = specs.len();
        let mut pool: Vec<u8> = Vec::new();
        let mut node_strs = Vec::with_capacity(n);
        for s in specs {
            let k = pool_str(&mut pool, "");
            let i = pool_str(&mut pool, &s.1);
            let t = pool_str(&mut pool, "");
            node_strs.push((k, i, t));
        }
        let total_props: usize = specs.iter().map(|s| s.2.len()).sum();
        let mut prop_offs = Vec::with_capacity(total_props);
        for s in specs {
            for (k, v) in &s.2 {
                prop_offs.push((pool_str(&mut pool, k), pool_str(&mut pool, v)));
            }
        }
        let base_events: usize = specs.iter().map(|s| s.3.len()).sum();
        let total_events = base_events + extra_events.len();
        let mut event_name_offs = Vec::with_capacity(total_events);
        for s in specs {
            for name in &s.3 {
                event_name_offs.push(pool_str(&mut pool, name));
            }
        }
        for (_, name) in extra_events {
            event_name_offs.push(pool_str(&mut pool, name));
        }

        let mut nodes = vec![0u8; n * 32];
        let mut ps = 0usize;
        for i in 0..n {
            let o = i * 32;
            nodes[o] = 1; // Div
            put32(&mut nodes, o + 4, node_strs[i].0); // kind_off
            put32(&mut nodes, o + 8, node_strs[i].1); // id_off
            put32(&mut nodes, o + 12, node_strs[i].2); // text_off
            put32(&mut nodes, o + 16, ps as u32); // prop_start
            nodes[o + 20..o + 22].copy_from_slice(&(specs[i].2.len() as u16).to_le_bytes());
            nodes[o + 22..o + 24].copy_from_slice(&0u16.to_le_bytes()); // child_count 占位
            put32(&mut nodes, o + 24, specs[i].0); // parent
            ps += specs[i].2.len();
        }
        let mut pbytes = vec![0u8; total_props * 12];
        for (j, (k, v)) in prop_offs.iter().enumerate() {
            put32(&mut pbytes, j * 12, *k);
            put32(&mut pbytes, j * 12 + 4, *v);
        }
        let mut ebytes = vec![0u8; total_events * 12];
        let mut ei = 0;
        for i in 0..n {
            for _ in &specs[i].3 {
                put32(&mut ebytes, ei * 12, i as u32);
                put32(&mut ebytes, ei * 12 + 4, event_name_offs[ei]);
                ei += 1;
            }
        }
        for (idx, _) in extra_events {
            put32(&mut ebytes, ei * 12, *idx as u32);
            put32(&mut ebytes, ei * 12 + 4, event_name_offs[ei]);
            ei += 1;
        }

        let mut buf = vec![0u8; 24 + nodes.len() + pbytes.len() + ebytes.len() + pool.len()];
        put32(&mut buf, 0, 0x3158_5247);
        put32(&mut buf, 4, 100);
        put32(&mut buf, 8, 100);
        put32(&mut buf, 12, n as u32);
        put32(&mut buf, 16, total_props as u32);
        put32(&mut buf, 20, pool.len() as u32);
        let mut o = 24;
        buf[o..o + nodes.len()].copy_from_slice(&nodes);
        o += nodes.len();
        buf[o..o + pbytes.len()].copy_from_slice(&pbytes);
        o += pbytes.len();
        buf[o..o + ebytes.len()].copy_from_slice(&ebytes);
        o += ebytes.len();
        buf[o..].copy_from_slice(&pool);
        buf
    }

    /// 旧版 O(N²+N·E) 建树逻辑，测试专用参考实现，用于等价性对比。
    fn naive_from_view(view: &FrameView<'_>, idx: usize) -> SceneNode {
        let nv = view.node(idx);
        let mut props = HashMap::new();
        for p in nv.prop_start..nv.prop_start + nv.prop_count {
            let pv = view.prop(p);
            props.insert(pv.key.to_string(), pv.val.to_string());
        }
        let mut events = Vec::new();
        for e in 0..view.event_count {
            let ev = view.event(e);
            if ev.node_index == idx {
                events.push(ev.name.to_string());
            }
        }
        let mut children = Vec::new();
        for ci in 0..view.node_count {
            if view.node(ci).parent as usize == idx {
                children.push(naive_from_view(view, ci));
            }
        }
        SceneNode {
            typ: nv.typ,
            kind: nv.kind.to_string(),
            id: nv.id.to_string(),
            nid: nv.node_id,
            text: nv.text.to_string(),
            props,
            events,
            children,
        }
    }

    fn assert_trees_eq(a: &SceneNode, b: &SceneNode) {
        assert_eq!(std::mem::discriminant(&a.typ), std::mem::discriminant(&b.typ));
        assert_eq!(a.kind, b.kind, "kind 不一致");
        assert_eq!(a.id, b.id, "id 不一致");
        assert_eq!(a.nid, b.nid, "nid 不一致");
        assert_eq!(a.text, b.text, "text 不一致");
        assert_eq!(a.props, b.props, "props 不一致");
        assert_eq!(a.events, b.events, "events 顺序/内容不一致");
        assert_eq!(a.children.len(), b.children.len(), "children 数量不一致");
        for (ca, cb) in a.children.iter().zip(&b.children) {
            assert_trees_eq(ca, cb);
        }
    }

    fn strs(v: &[String]) -> Vec<&str> {
        v.iter().map(String::as_str).collect()
    }

    /// 正确性：索引化构建必须与旧版逐节点扫描完全一致（结构/属性/事件顺序），
    /// 且显式断言关键顺序，避免新旧一起错。
    #[test]
    fn from_frame_matches_naive_and_preserves_order() {
        let specs: Vec<(u32, String, Vec<(String, String)>, Vec<String>)> = vec![
            (
                0xFFFF_FFFF,
                "r".into(),
                vec![("bg".into(), "red".into())],
                vec!["click".into()],
            ),
            (
                0,
                "a".into(),
                vec![("color".into(), "blue".into())],
                vec!["tap".into(), "hover".into()],
            ),
            (0, "b".into(), vec![], vec![]),
            (1, "a1".into(), vec![], vec!["input".into()]),
            (1, "a2".into(), vec![], vec![]),
            (2, "b1".into(), vec![("x".into(), "y".into())], vec![]),
        ];
        let buf = make_frame(&specs, &[]);
        let view = FrameView::parse(&buf).unwrap();
        let fast = SceneNode::from_frame(&view).unwrap();
        let naive = naive_from_view(&view, 0);
        assert_trees_eq(&fast, &naive);

        assert_eq!(fast.id, "r");
        assert_eq!(ids(&fast), ["a", "b"], "子节点顺序按 dfs 前序");
        assert_eq!(strs(&fast.events), ["click"]);
        assert_eq!(fast.props.get("bg").map(String::as_str), Some("red"));
        assert_eq!(strs(&fast.children[0].events), ["tap", "hover"], "事件顺序保持");
        assert_eq!(ids(&fast.children[0]), ["a1", "a2"]);
        assert_eq!(strs(&fast.children[0].children[0].events), ["input"]);
        assert_eq!(
            fast.children[1].children[0].props.get("x").map(String::as_str),
            Some("y")
        );
        assert_eq!(fast.count_nodes(), 6);
    }

    /// 复杂度：N=10000 星形树 + 每节点 1 事件。旧版 O(N²+N·E) 需约 1~2 亿次
    /// view.node/view.event 解析（含 pool_str），耗时数秒；索引版 O(N+E) 毫秒级。
    /// 阈值 2s 足够宽松，不误伤慢 CI，但能抓住 O(N²) 回退。
    #[test]
    fn from_frame_scales_linearly_on_large_tree() {
        use std::time::{Duration, Instant};
        const N: usize = 10_000;
        let mut specs: Vec<(u32, String, Vec<(String, String)>, Vec<String>)> =
            Vec::with_capacity(N);
        specs.push((0xFFFF_FFFF, "root".into(), vec![], vec![]));
        for i in 1..N {
            specs.push((0, format!("n{i}"), vec![], vec![format!("e{i}")]));
        }
        let buf = make_frame(&specs, &[]);
        let view = FrameView::parse(&buf).unwrap();
        let t0 = Instant::now();
        let tree = SceneNode::from_frame(&view).unwrap();
        let elapsed = t0.elapsed();
        assert_eq!(tree.count_nodes(), N as u32);
        assert_eq!(tree.children.len(), N - 1);
        assert!(
            elapsed < Duration::from_secs(2),
            "首次建树耗时 {elapsed:?}，疑似 O(N²) 回退"
        );
    }

    /// 畸形帧防御：root 自环（parent==0）、parent 越界、event node_index 越界
    /// 都不得 panic。索引版用 on_path 挡住自环回边；越界下标不入索引。
    #[test]
    fn from_frame_defends_self_loop_and_out_of_range_indices() {
        let specs: Vec<(u32, String, Vec<(String, String)>, Vec<String>)> = vec![
            (0, "r".into(), vec![], vec!["ok".into()]), // root 自环
            (0, "kid".into(), vec![], vec![]),          // 正常孩子
            (99_999, "orphan".into(), vec![], vec![]),  // parent 越界
        ];
        let buf = make_frame(&specs, &[(99_999, "bad".into())]); // event node_index 越界
        let view = FrameView::parse(&buf).unwrap();
        let tree = SceneNode::from_frame(&view).unwrap();
        assert_eq!(tree.id, "r");
        assert_eq!(ids(&tree), ["kid"], "自环回边与越界节点不应挂到 root");
        assert_eq!(strs(&tree.events), ["ok"], "越界 node_index 事件应被忽略");
        assert_eq!(tree.count_nodes(), 2);
    }

    // ---------- 跨语言 Golden Fixtures（PROTOCOL.md §六） ----------
    //
    // Go 侧 rust/go/grx_fixture_test.go 用真实序列化器生成 testdata/grx/*.bin，
    // 这里读同一批二进制数据断言解析结果——两侧共享同一份字节，任一侧字段
    // 漂移都会被对侧测试抓住。CARGO_MANIFEST_DIR = gox-backend/rust/rust，
    // 上溯两级到 gox-backend 再进 testdata/grx。

    fn fixture_path(name: &str) -> std::path::PathBuf {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        manifest.join("..").join("..").join("testdata").join("grx").join(name)
    }

    fn read_fixture(name: &str) -> Vec<u8> {
        let p = fixture_path(name);
        std::fs::read(&p).unwrap_or_else(|e| panic!("读取 fixture {} 失败（需先 Go 侧 GRX_FIXTURE_GEN=1 生成）: {e}", p.display()))
    }

    fn fixture_magic(b: &[u8]) -> u32 {
        if b.len() < 4 { return 0; }
        u32::from_le_bytes([b[0], b[1], b[2], b[3]])
    }

    #[test]
    fn grx_golden_fixtures_parse_consistently() {
        // 四个 magic 两两不同，尤其 GRX3 Full(0x33585247) ≠ GRX3D Delta(0x33585248)。
        let cases: &[(&str, u32)] = &[
            ("grx1_full.bin", 0x3158_5247),
            ("grx3_full.bin", 0x3358_5247),
            ("grx2_delta.bin", 0x3258_5247),
            ("grx3_delta.bin", 0x3358_5248),
        ];
        let mut seen = std::collections::HashMap::new();
        for (name, want) in cases {
            let buf = read_fixture(name);
            let got = fixture_magic(&buf);
            assert_eq!(got, *want, "{name} magic 不符");
            if let Some(prev) = seen.insert(got, *name) {
                panic!("magic 0x{got:08X} 被 {prev} 与 {name} 共用");
            }
        }

        // GRX1 全量：字符串 id 建树。root id 应是十进制 "1"，3 个节点。
        let g1 = read_fixture("grx1_full.bin");
        let v1 = FrameView::parse(&g1).expect("GRX1 fixture 应可解析");
        let t1 = SceneNode::from_frame(&v1).expect("GRX1 应能建树");
        assert_eq!(v1.node_count, 3, "fixture 树 = root + 2 子节点");
        assert_eq!(t1.id.as_str(), "1", "GRX1 id 走字符串池");
        assert_eq!(t1.children.len(), 2);

        // GRX3 全量：u64 node_id 直传，id 为空串但 nid 就位。
        let g3 = read_fixture("grx3_full.bin");
        let v3 = FrameView::parse(&g3).expect("GRX3 fixture 应可解析");
        let t3 = SceneNode::from_frame(&v3).expect("GRX3 应能建树");
        assert_eq!(v3.node_count, 3);
        assert_eq!(t3.id.as_str(), "", "GRX3 帧不带 id 字符串");
        assert_eq!(t3.nid, 1, "GRX3 尾部 u64 node_id 直传");
        assert_eq!(t3.children.len(), 2);

        // GRX2 增量：字符串 id，可解析出动作。
        let g2 = read_fixture("grx2_delta.bin");
        let d2 = DeltaView::parse(&g2).expect("GRX2 fixture 应可解析");
        assert!(d2.count > 0, "GRX2 应含动作");

        // GRX3D 增量：独立 magic，48B 动作，可解析出动作。
        let g3d = read_fixture("grx3_delta.bin");
        let d3 = DeltaView::parse(&g3d).expect("GRX3D fixture 应可解析");
        assert!(d3.count > 0, "GRX3D 应含动作");
        // 关键回归：GRX3D 帧不能被 FrameView::parse 误判为全量帧。
        assert!(FrameView::parse(&g3d).is_none(), "GRX3D magic 不得被全量解析器接受");
    }
}
