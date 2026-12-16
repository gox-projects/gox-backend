package rustbackend

// inputEvent 是 Rust → Go 的事件 wire 结构（与 Rust protocol::InputEvent 对齐）。
type inputEvent struct {
	Kind       string  `json:"kind"`
	NodeID     string  `json:"node_id"`
	Event      string  `json:"event"`
	Text       string  `json:"text"`
	X          float32 `json:"x"`
	Y          float32 `json:"y"`
	Mods       string  `json:"mods"`
	Value      string  `json:"value"`
	ScrollTop  float32 `json:"scroll_top"`
	ScrollLeft float32 `json:"scroll_left"`
	Width      float32 `json:"width"`
	Height     float32 `json:"height"`

	DeltaX    float32 `json:"delta_x"`
	DeltaY    float32 `json:"delta_y"`
	DeltaMode int     `json:"delta_mode"`
	Code      string  `json:"code"`
	Repeat    bool    `json:"repeat"`
	Detail    int     `json:"detail"`
	Buttons   int     `json:"buttons"`
	RelatedTarget string `json:"related_target"`
	PointerID   int     `json:"pointer_id"`
	PointerType string  `json:"pointer_type"`
	Pressure    float32 `json:"pressure"`
	IsPrimary   bool    `json:"is_primary"`
	InputType   string  `json:"input_type"`
	Data        string  `json:"data"`
	Checked     bool    `json:"checked"`
	TouchesJSON        string `json:"touches_json"`
	ChangedTouchesJSON string `json:"changed_touches_json"`

	DataTransfer    string  `json:"data_transfer"`
	AnimationName   string  `json:"animation_name"`
	PropertyName    string  `json:"property_name"`
	ElapsedTime     float32 `json:"elapsed_time"`
	PseudoElement   string  `json:"pseudo_element"`
	VisibilityState string  `json:"visibility_state"`
	Persisted       bool    `json:"persisted"`
	CurrentTime     float32 `json:"current_time"`
	Duration        float32 `json:"duration"`
	Volume          float32 `json:"volume"`
	Muted           bool    `json:"muted"`
	ClipboardData   string  `json:"clipboard_data"`
	CompositionData string  `json:"composition_data"`
	PathID          string  `json:"path_id"`

	// CharIndex 是渲染层字级命中回传的行内 rune 列（pointer 事件携带）。
	// 用指针区分「字段缺失/未提供」(nil → 对外 -1，core 回退几何命中)
	// 与「命中第 0 列」(指向 0)——Go 的 int 零值无法区分这两种状态。
	CharIndex *int `json:"char_index"`

	// HitNodeID 是字级命中的文本节点 id（十进制串），与 CharIndex 成对回传。
	// core 据此沿祖先链反查命中的是哪个 Input 实例，解决多输入框跨框错配。
	// 空串表示未提供（编辑器/老 wire/非文本命中）。
	HitNodeID string `json:"hit_node_id"`

	// HitOwnerID 是命中文本节点沿祖先最近的「编辑器行」节点 id（带 data-line 的
	// gx-editor-row，十进制串）。core 把它与几何命中的行盒 nid 比对，验证字级列
	// 确实来自当前编辑器行——防止旁边普通 Text / 别的编辑器的命中被误用。
	// 空串 / "0" 表示命中文本不属于任何编辑器行（普通 Text / 单行 Input / 老 wire）。
	HitOwnerID string `json:"hit_owner_id"`

	// HitProbe 表示本次 pointer 事件做过字级命中探测（新后端恒 true）。
	// 用指针区分"字段缺失"（nil=老 wire）与显式 false；老 wire 才允许回退焦点。
	HitProbe *bool `json:"hit_probe"`

	// HitInputID 是命中的「Input 容器」节点 id（带 gx-input-id 的容器，矩形含尾部空白）。
	// 与 HitNodeID（字级命中的文本节点）区分：点击文字尾部空白字级命中失败时，
	// 容器命中仍成功——core 据此定位该 Input 并用 HitInputX 走几何列。
	// 空串表示本次点击不在任何 Input 容器内（普通 Text / 空白 / 老 wire）。
	HitInputID string `json:"hit_input_id"`

	// HitInputX 是点击相对命中 Input 容器左边缘的 x 像素，供 core 几何列计算。
	// -1 表示未提供（未命中容器 / 老 wire）；core 仅当 HitInputID 非空时使用它。
	HitInputX float64 `json:"hit_input_x"`
}
