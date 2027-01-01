package clock

import (
	"testing"
	"time"
)

func TestParseRFC3339PreservesInstantAndOffset(t *testing.T) {
	for _, tc := range []struct {
		name, input string
		offset      int
		sec, nano   int64
	}{
		{"space separator, Unicode minus and one fractional digit", "1969-12-31 18:30:00.1−05:30", -19_800, 0, 100_000_000},
		{"lowercase separators and truncated fraction", "1970-01-01t00:00:00.123456789987654321987654321z", 0, 0, 123_456_789},
		{"leap second clamps onto the preceding second across the epoch", "1970-01-01T05:29:60.125+05:30", 19_800, -1, 125_000_000},
		{"lowest civil year with largest positive offset", "0000-01-01T00:00:00+23:59", 86_340, -62_167_305_540, 0},
		{"highest civil year with largest negative offset", "9999-12-31T23:59:59-23:59", -86_340, 253_402_387_139, 0},
		{"negative zero offset", "1970-01-01T00:00:00-00:00", 0, 0, 0},
	} {
		t.Run(tc.name, func(t *testing.T) {
			got, err := ParseRFC3339(tc.input)
			if err != nil {
				t.Fatalf("ParseRFC3339(%q): %v", tc.input, err)
			}
			want := time.Unix(tc.sec, tc.nano).UTC()
			_, offset := got.Zone()
			if !got.Equal(want) || offset != tc.offset {
				t.Fatalf("ParseRFC3339(%q) = %s UTC with offset %d, want %s with offset %d", tc.input, got.UTC(), offset, want, tc.offset)
			}
		})
	}
}

func TestParseRFC3339RejectsValuesOutsideSupportedGrammar(t *testing.T) {
	for _, tc := range []struct{ name, input string }{
		{"invalid calendar day", "2025-02-29T00:00:00Z"},
		{"seconds above leap second", "2026-01-01T00:00:61Z"},
		{"signed civil year", "-0001-01-01T00:00:00Z"},
		{"five-digit civil year", "10000-01-01T00:00:00Z"},
		{"absent offset", "2026-01-01T00:00:00"},
		{"offset hours out of range", "2026-01-01T00:00:00+24:00"},
		{"offset minutes out of range", "2026-01-01T00:00:00-23:60"},
		{"offset without colon", "2026-01-01T00:00:00+0130"},
		{"fraction separator without digits", "2026-01-01T00:00:00.Z"},
		{"comma fraction separator", "2026-01-01T00:00:00,1Z"},
		{"nondigit beyond retained fraction", "2026-01-01T00:00:00.123456789xZ"},
		{"trailing timezone annotation", "2026-01-01T00:00:00Z[UTC]"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if got, err := ParseRFC3339(tc.input); err == nil {
				t.Fatalf("ParseRFC3339(%q) accepted invalid value as %s", tc.input, got)
			}
		})
	}
}
