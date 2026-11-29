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
}
