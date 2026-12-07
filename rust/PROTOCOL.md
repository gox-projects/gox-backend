# GX → Rust 后端 二进制场景协议（GRX 系列）

目标：**零解析开销**。场景树扁平化成定长 C struct 数组 + 字符串池；Rust 侧直接按字节偏移读取，无需 JSON 解析 / 字符串分配。

> **本协议是 Go（`serialize_bin.go` / `serialize_delta.go`）与 Rust（`binprotocol.rs` / `scene.rs`）之间的字节级契约。任何字段改动必须两侧同步，并以 Golden Fixtures 回归（见文末）。**

## 设计原则

- **host 协议本身是好的**：GX 已有 `scene.Node` 全量树与 `scene.Change` 增量指令。本协议只解决"如何高效地把这些结构跨 C ABI 传过去"，不改变 host 语义。
- **字符串池去重**：属性名（如 `bg`、`width`）在整棵树里重复几百次，只在池里存一次，节点用 `u32` 索引引用。
- **小端 + 定长**：所有整数 **little-endian**，struct 无 padding（手动布局），Rust 侧按字节偏移读。
- **零拷贝 + 越界不 panic**：解析在事件泵线程执行，任何越界读写一律降级为 0 / 空串，绝不 unwind（否则一次坏帧就杀死整个 UI 事件循环）。

## 协议版本总览（重要：4 种帧，4 个 Magic）

| 简称 | 用途 | Magic（小端 u32） | Magic 字面值 | 节点/动作定长 | ID 形态 |
|---|---|---|---|---|---|
| **GRX1** | 全量场景（legacy） | `0x31585247` | `"GRX1"` | Node 32 B | 字符串 NodeID（十进制） |
| **GRX2** | 增量动作（legacy） | `0x32585247` | `"GRX2"` | Action 24 B | 字符串 NodeID（字符串池） |
| **GRX3** | 全量场景（当前） | `0x33585247` | `"GRX3"` | Node **40 B** | **uint64 NodeID 直传** |
| **GRX3D** | 增量动作（当前） | `0x33585248` | `"GRX3D"` | Action **48 B** | **uint64 NodeID 直传** |

> **⚠️ GRX3 全量帧（0x33585247）与 GRX3D 增量帧（0x33585248）的 Magic 不同，绝不能只写成一个 "GRX3" 标识。** 二者若共用，`Renderer::apply_frame` 先试 `FrameView::parse` 会把增量帧误判为全量快照，字段错位后 `pool_str` 读越界 offset → panic 杀死事件泵线程（GUI E2E 场景 10 之后所有交互失效的历史根因）。解析顺序固定为：先按 magic 分派，GRX1/GRX3 → 全量路径，GRX2/GRX3D → 增量路径。

版本演进：**首帧用全量帧（GRX1 或 GRX3）建镜像树，后续变更用增量帧（GRX2 或 GRX3D）打补丁**。GRX3/GRX3D 是当前生产路径（Go 侧 `serializeFrameBinV3` / `serializeDeltaV3`，Rust 侧 `MAGIC_V3` / `DELTA_MAGIC_V3`）；GRX1/GRX2 保留兼容旧帧与测试构造。

---

## 一、全量帧（GRX1 / GRX3，retained-mode 基线）

整个帧是一个连续的字节 buffer，分五段：

```
┌──────────────┬──────────────┬──────────────┬──────────────┬──────────────┐
│ FrameHeader  │ Node[]       │ Prop[]       │ Event[]      │ StringPool   │
│ (24 bytes)   │ (32/40 B)    │ (12 B each)  │ (12 B each)  │ (变长 bytes) │
└──────────────┴──────────────┴──────────────┴──────────────┴──────────────┘
```

段偏移推导（Rust `FrameView::parse`）：
- `nodes_off = 24`
- `props_off = 24 + node_count × NODE_SZ`（GRX1 `NODE_SZ=32`，GRX3 `NODE_SZ_V3=40`）
- `events_off = props_off + prop_count × 12`
- `pool_off = events_off + event_count × 12`
- `event_count` **不在 header 里**，由总长反推：`(buf.len() - props_off - prop_count×12 - pool_len) / 12`；余数非 0 → 帧非法。

### 1.1 FrameHeader（24 B，小端，GRX1/GRX3 共用布局）

| 偏移 | 类型 | 字段 | 说明 |
|---|---|---|---|
| 0 | u32 | magic | `0x31585247`(GRX1) / `0x33585247`(GRX3) |
| 4 | u32 | width | 窗口宽 |
| 8 | u32 | height | 窗口高 |
| 12 | u32 | node_count | 节点数 |
| 16 | u32 | prop_count | 属性数 |
| 20 | u32 | str_pool_len | 字符串池字节数 |

### 1.2 Node GRX1（32 B，小端）

| 偏移 | 类型 | 字段 | 说明 |
|---|---|---|---|
| 0 | u8 | type | 0=fragment 1=div 2=text |
| 1 | u8 | flags | bit0: has_events |
| 2 | u16 | reserved | 0 |
| 4 | u32 | kind_off | kind 字符串池偏移 |
| 8 | u32 | id_off | host 稳定 id 字符串池偏移（十进制 NodeID） |
| 12 | u32 | text_off | 文本池偏移（text 节点） |
| 16 | u32 | prop_start | 该节点属性在 Prop[] 的起始索引 |
| 20 | u16 | prop_count | 属性个数 |
| 22 | u16 | child_count | 直接子节点数 |
| 24 | u32 | parent | 父节点索引；`0xFFFFFFFF`=无（root） |
| 28 | u32 | reserved2 | 0 |

### 1.3 Node GRX3（40 B，小端）— 当前全量帧

**前 32 字节与 GRX1 完全相同**，尾部追加 8 字节：

| 偏移 | 类型 | 字段 | 说明 |
|---|---|---|---|
| 0..32 | — | （同 GRX1 Node 32 B） | kind_off / id_off / text_off / prop_start / prop_count / child_count / parent / reserved2 |
| 32 | u64 | node_id | **NodeID 直传**（Go `scene.NodeID` 本就是 uint64）；GRX3 帧的 `id_off` 指向空串，身份只看此字段 |

Rust 解析按 magic 分派：`NODE_SZ_V3=40` 时读尾部 u64 作 `nid`；GRX1 则从 `id_off` 字符串 `parse::<u64>()` 补齐 `nid`（失败=0）。`SceneNode` 同时保留 `id: String`（兼容）与 `nid: u64`（热路径缓存 key）。

### 1.4 Prop（12 B，小端）

| 偏移 | 类型 | 字段 |
|---|---|---|
| 0 | u32 | key_off |
| 4 | u32 | val_off |
| 8 | u32 | reserved（0） |

### 1.5 Event（12 B，小端）

| 偏移 | 类型 | 字段 |
|---|---|---|
| 0 | u32 | node_index（目标节点在 Node[] 的下标） |
| 4 | u32 | event_name_off |
| 8 | u32 | reserved（0） |

### 1.6 StringPool

连续字节，每个字符串用 `u16 长度 + 字节` 前缀（不 NUL 结尾）。所有 off 指向长度字段起点。相同字符串（属性名、事件名）去重。越界 offset → 返回空串，绝不 panic。

---

## 二、增量帧（GRX2 / GRX3D，retained-mode 补丁）

```
┌──────────────┬──────────────┬──────────────┬──────────────┐
│ DeltaHeader  │ Action[]     │ StringPool   │ SubtreeBlobs │
│ (16 bytes)   │ (24/48 B)    │ (变长 bytes) │ (变长 bytes) │
└──────────────┴──────────────┴──────────────┴──────────────┘
```

段偏移推导（Rust `DeltaView::parse`）：
- `action_sz = 24`(GRX2) / `48`(GRX3D)，由 magic 决定
- `pool_off = 16 + action_count × action_sz`
- `blob_off = pool_off + pool_len`
- blob 区总长 = `buf.len() - blob_off`（Header 无需新增字段）。

### 2.1 DeltaHeader（16 B，小端，GRX2/GRX3D 共用布局）

| 偏移 | 类型 | 字段 | 说明 |
|---|---|---|---|
| 0 | u32 | magic | `0x32585247`(GRX2) / `0x33585248`(GRX3D) |
| 4 | u32 | width | 窗口宽 |
| 8 | u32 | action_count | 动作数 |
| 12 | u32 | pool_len | StringPool 字节数（blob 区由此推导） |

### 2.2 Action GRX2（24 B，小端）

| 偏移 | 类型 | 字段 | 说明 |
|---|---|---|---|
| 0 | u8 | code | 动作类型（见 §2.4） |
| 1 | u8 | flags | 保留 |
| 2 | u16 | reserved | 0 |
| 4 | u32 | node_id_off | 目标节点 host id（字符串池偏移） |
| 8 | u32 | arg1 | 字符串池偏移 **或** blob 区偏移 |
| 12 | u32 | arg2 | 字符串池偏移（锚点 id） |
| 16 | u32 | arg3 | 字符串池偏移（key） |
| 20 | u32 | arg4 | 字符串池偏移 **或** blob 长度 |

### 2.3 Action GRX3D（48 B，小端）— 当前增量帧

字节 1..8 为保留区（kind 之外的 7 字节不用），ID 全部 u64 直传：

| 偏移 | 类型 | 字段 | 说明 |
|---|---|---|---|
| 0 | u8 | kind | 动作类型（见 §2.4） |
| 1..8 | — | reserved | 7 字节保留（0） |
| 8 | u64 | node_id | 目标节点 NodeID（0=无） |
| 16 | u64 | child_id | 子节点 NodeID（Remove/Move 用） |
| 24 | u64 | before_id | 锚点 NodeID（0=末尾） |
| 32 | u32 | key_off | 属性 key 字符串池偏移（SetAttr/SetHandle） |
| 36 | u32 | blob_off | 子树 blob 偏移（Insert/Replace） |
| 40 | u32 | val_off | 值文本字符串池偏移（SetAttr/SetText） |
| 44 | u32 | blob_len | 子树 blob 长度（Insert/Replace） |

Go 侧 `Change.NodeID` 是字符串，序列化时用 `parseChangeID` 转 u64（空串=0=NoNode；非法字符串→0→动作被丢弃）。

### 2.4 动作类型（GRX2/GRX3D 通用 code）

| code | 名称 | GRX2 参数 | GRX3D 参数 | 语义 |
|---|---|---|---|---|
| 0 | SetAttr | node_id, arg3=key, arg4=value | node_id, key_off, val_off | 更新目标节点属性（覆盖/新增） |
| 1 | SetText | node_id, arg4=text | node_id, val_off | 更新 text 节点文本 |
| 2 | SetHandle | node_id, arg3=event | node_id, key_off | 更新事件处理器标记 |
| 3 | InsertBefore | node_id=父, arg1=blob_off, arg2=before_id, arg4=blob_len | node_id, before_id, blob_off, blob_len | 解析 blob 子树插到 before_id 之前（0=末尾） |
| 4 | RemoveChild | node_id=父, arg1=child_id | node_id, child_id | 移除指定子节点 |
| 5 | MoveChild | node_id=父, arg1=child_id, arg2=before_id | node_id, child_id, before_id | 移动已有子节点到 before_id 之前（0=末尾） |
| 6 | ReplaceChildren | node_id=父, arg1=blob_off, arg4=blob_len | node_id, blob_off, blob_len | 用 blob 子树的 children 整体替换目标 children |

### 2.5 SubtreeBlobs

结构动作（InsertBefore / ReplaceChildren）携带的**内嵌迷你全量帧**（24 B header + Node[]/Prop[]/Event[]/StringPool 完整结构，通常为 GRX1，测试亦可 GRX3）。Rust `DeltaView::subtree(off, len)` 在 blob 区按偏移切片后调 `FrameView::parse` + `SceneNode::from_frame` 解析挂接。

---

## 三、C ABI（全量/增量共用入口）

```c
// buf 前缀 magic 自动分辨协议版本：
//   0x31585247=GRX1 全量 | 0x32585247=GRX2 增量
//   0x33585247=GRX3 全量 | 0x33585248=GRX3D 增量
// 返回 0=ok, 非0=错误。
int gx_window_draw(void* handle, const uint8_t* buf, int len);
```

Rust 侧解析顺序：`FrameView::parse` 只接受 GRX1/GRX3 magic；`DeltaView::parse` 只接受 GRX2/GRX3D magic。二者 magic 集合互斥，杜绝误判。

## 四、性能预期

- 序列化：Go 侧一次遍历 + 字符串池哈希，几百节点 < 50µs
- 传输：一次 C 调用，零拷贝（指针直传）
- 首帧解析：Rust 侧两遍索引（parent→children / node→events）+ 一遍装配，T(N,E)=O(N+E)（`SceneNode::from_frame`）
- 增量解析：Rust 侧按 u64 id 对镜像树打补丁，稳态每帧几十字节，与场景规模无关

## 五、兼容性与其他语言实现须知

1. **保留 GRX1/GRX2**：旧帧、测试构造、内嵌 blob 仍用 GRX1；实现新后端时四种 magic 都要能按上表分派，不可只认 GRX3。
2. **两个 GRX3 Magic 必须分开**：Full=`0x33585247`、Delta=`0x33585248`，见 §总览警示。
3. **大小端统一小端**：所有 u16/u32/u64 用 little-endian（`binary.LittleEndian` / `u32::from_le_bytes`）。
4. **定长无 padding**：Node 32/40 B、Action 24/48 B、Prop/Event 12 B；不要按 C struct 自然对齐推导。
5. **越界降级不 panic**：解析在事件泵线程，坏帧必须静默忽略/降级，否则杀死 UI 事件循环。
6. **事件回传独立**：Rust → Go 的 `InputEvent` 仍走 JSON（低频，与本协议无关）。

## 六、Golden Fixtures（跨语言字节级回归）

为防止 Go/Rust 两侧字段漂移，协议 fixture 集中在共享目录 `gox-backend/testdata/grx/`：

```
testdata/grx/
├── grx1_full.bin        # 全量：GRX1，字符串 id
├── grx3_full.bin        # 全量：GRX3，u64 node_id
├── grx2_delta.bin       # 增量：GRX2，字符串 id
├── grx3_delta.bin       # 增量：GRX3D，u64 node_id
└── expected.json        # 每份 fixture 的期望解析结果（可作为快照）
```

- **Go 侧**：`rust/go/grx_fixture_test.go` 读取 `../../testdata/grx/*.bin`，用真实 `serialize*` 输出比对字节，或用解析断言结构。
- **Rust 侧**：`rust/rust/src/binprotocol.rs` / `scene.rs` 的测试通过 `env!("CARGO_MANIFEST_DIR")` 上溯到同一目录读相同 `.bin`，断言解析结果。
- **新增/修改协议字段时**：先从 Go 重新生成 fixture，再让 Rust 测试读取同一份；两侧都通过才算协议一致。

fixture 生成与字段契约的 Go 侧细则见 `rust/go/grx3_contract_test.go`（逐字段字节布局 + 畸形字节喂 Rust 不 panic）。
