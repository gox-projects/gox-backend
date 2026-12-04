package web

import "testing"

func TestScaleRadius(t *testing.T) {
	cases := []struct{ in, want string }{
		{"12", "14.88"},
		{"12px", "14.88px"},
		{"0", "0"},
		{"8 12", "8 12"}, // 多值回退
	}
	for _, tc := range cases {
		if got := scaleRadius(tc.in, 1.24); got != tc.want {
			t.Errorf("scaleRadius(%q)=%q, want %q", tc.in, got, tc.want)
		}
	}
}

func TestIsCapsuleRadius(t *testing.T) {
	cases := []struct {
		in   string
		want bool
	}{
		{"50%", true},
		{"999", true},
		{"999px", true},
		{"12", false},
		{"12px", false},
		{"", false},
	}
	for _, tc := range cases {
		if got := isCapsuleRadius(tc.in); got != tc.want {
			t.Errorf("isCapsuleRadius(%q)=%v, want %v", tc.in, got, tc.want)
		}
	}
}
