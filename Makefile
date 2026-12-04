# GoX 后端实现构建与测试入口（需 Go 1.27+）
# 本仓含 Rust/Skia/Web/GPU 后端与 Skia 绑定，只依赖相邻 gox-core 仓的 gxapp.Backend 契约。
GO := go
TOOLCHAIN := GOTOOLCHAIN=go1.27.4

# 本仓含 Go 源码的模块（顶层无 module，仅 go.work 容器）。
MODULES := rust/go skia web third_party/skia
# Rust 静态库构建脚本（cgo 链接需要）。
RUST_BUILD := rust/rust/build.sh

.PHONY: build test test-rust clean all

all: build

## build-rust: 编译 Rust 静态库并剥离 LTO section
build-rust:
	bash $(RUST_BUILD)

## build: 编译 Rust 静态库 + 校验 Go 模块
build: build-rust
	@set -e; for m in $(MODULES); do \
	  echo "==> $$m"; \
	  (cd $$m && $(TOOLCHAIN) $(GO) build ./...) || exit 1; \
	done
	@echo "构建完成"

## test: 逐个模块运行测试（需先 build-rust 产出静态库）
test:
	@set -e; for m in $(MODULES); do \
	  echo "==> $$m"; \
	  (cd $$m && $(TOOLCHAIN) $(GO) test ./...) || exit 1; \
	done
	@echo "全部模块测试通过"

## test-rust: Rust crate 测试
test-rust:
	cargo test --manifest-path rust/rust/Cargo.toml
	cargo test --manifest-path gpu/Cargo.toml

## gxprintfix: 构建编译期打印改写工具（普通 print → gxos.Print，Console 可展开对象）
gxprintfix:
	cd rust && $(TOOLCHAIN) $(GO) build -o $(CURDIR)/gxprintfix ./go/cmd/gxprintfix

## test-inspect-printfix: 验证「零改动 print → 改写 → Console 展开对象」全链路
test-inspect-printfix:
	bash rust/tests/e2e_printfix.sh

## test-inspect-debug: 验证第一梯队调试能力（盒模型分层/事件流/panic 堆栈）全链路
test-inspect-debug:
	bash rust/tests/e2e_inspect_debug.sh

## test-inspect-perf: 验证第二梯队性能面板（帧采样/FPS/图元/前端曲线）全链路
test-inspect-perf:
	bash rust/tests/e2e_inspect_perf.sh

## test-inspect-repaint: 验证重绘闪烁（变化节点闪绿淡出）开关与前端联动全链路
test-inspect-repaint:
	bash rust/tests/e2e_inspect_repaint.sh

## test-inspect-editprops: 验证实时属性编辑（读/写/撤销/断连恢复 + 前端可编辑 UI）全链路
test-inspect-editprops:
	bash rust/tests/e2e_inspect_editprops.sh

## test-inspect-mem: 验证内存面板（RSS/节点数采样 + Go 堆合并 + 前端渲染）全链路
test-inspect-mem:
	bash rust/tests/e2e_inspect_mem.sh

## clean: 清理 Rust 构建产物
clean:
	rm -rf rust/rust/target gpu/target
