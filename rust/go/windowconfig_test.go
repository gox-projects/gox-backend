package rustbackend

import (
	"testing"

	app "github.com/robertpanvip/gox-core/runtime/app"
)

func TestDecoratedC(t *testing.T) {
	tests := []struct {
		name string
		in   *bool
		want int
	}{
		{"unset", nil, -1},
		{"no-decorations", app.NoDecorations(), 0},
		{"with-decorations", app.WithDecorations(), 1},
	}
	for _, tt := range tests {
		if got := decoratedC(tt.in); got != tt.want {
			t.Errorf("%s: decoratedC = %d, want %d", tt.name, got, tt.want)
		}
	}
}
