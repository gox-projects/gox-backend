package rustbackend

// SetDragPayload 在原生拖拽的 onDragStart handler 中调用，写入本次拖拽会话的
// dataTransfer 载荷（任意序列化字符串，通常是 JSON）。随后的 onDragOver / onDrop
// handler 通过 scene.EventContext 的 SyntheticEvent.DataTransfer() 读回同一载荷。
//
// 这与浏览器的 DataTransfer.setData/getData 语义一致：源在 dragstart 设置，
// 目标在 drop 读取；数据真正经过 backend 的原生事件链路往返，而非应用内全局状态。
func SetDragPayload(payload string) {
	cDragSetPayload(payload)
}

// GetDragPayload 读回 backend 当前持有的 dataTransfer 载荷。
// 正常业务无需调用（drop 事件会经 wire 自动回投）；仅用于往返验证与诊断。
func GetDragPayload() string {
	return cDragGetPayload()
}
