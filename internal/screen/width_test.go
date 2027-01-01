package screen

import (
	"context"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"
	"unicode/utf8"
)

func TestScreenWidthParity(t *testing.T) {
	peer := os.Getenv("CAFLEET_RUST_CLOCK_TEST")
	if peer == "" {
		t.Skip("set CAFLEET_RUST_CLOCK_TEST to the root Rust libtest binary for width parity")
	}
	if !filepath.IsAbs(peer) {
		t.Fatalf("CAFLEET_RUST_CLOCK_TEST must be absolute: %q", peer)
	}
	path := filepath.Join(t.TempDir(), "scalar-widths")
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, peer, "coding_agent::geometry::tests::go_width_peer", "--exact", "--ignored")
	cmd.Env = append(os.Environ(), "CAFLEET_RUST_WIDTH_OUTPUT="+path)
	if log, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("Rust scalar widths: %v\n%s", err, log)
	}
	oracle, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	const unicodeScalarCount = utf8.MaxRune + 1 - 0x800
	if len(oracle) != unicodeScalarCount {
		t.Fatalf("Rust oracle contains %d records, want %d", len(oracle), unicodeScalarCount)
	}

	var widthDifferences, promotionDifferences []widthOverride
	index := 0
	for scalar := rune(0); scalar <= utf8.MaxRune; scalar++ {
		if !utf8.ValidRune(scalar) {
			continue
		}
		record := oracle[index]
		index++
		wantWidth, wantPromotion := record&3, (record>>2)&1
		if record > 7 || wantWidth > 2 || (wantPromotion == 1 && wantWidth != 1) {
			t.Fatalf("invalid Rust width record %#02x for %U", record, scalar)
		}
		if runeColumns(scalar) != int(wantWidth) {
			widthDifferences = extendWidthOverrides(widthDifferences, scalar, wantWidth)
		}
		if promotesWithVS16(scalar) != (wantPromotion == 1) {
			promotionDifferences = extendWidthOverrides(promotionDifferences, scalar, wantPromotion)
		}
	}
	if len(widthDifferences) != 0 {
		t.Errorf("scalar widths differ; exact override intervals (Rust columns):\n%s", formatWidthOverrides(widthDifferences))
	}
	if len(promotionDifferences) != 0 {
		t.Errorf("VS16 promotion differs; exact override intervals (Rust predicate):\n%s", formatWidthOverrides(promotionDifferences))
	}
}

type widthOverride struct {
	first, last rune
	value       byte
}

func extendWidthOverrides(overrides []widthOverride, scalar rune, value byte) []widthOverride {
	if len(overrides) != 0 {
		last := &overrides[len(overrides)-1]
		if last.last+1 == scalar && last.value == value {
			last.last = scalar
			return overrides
		}
	}
	return append(overrides, widthOverride{first: scalar, last: scalar, value: value})
}

func formatWidthOverrides(overrides []widthOverride) string {
	var output strings.Builder
	for _, interval := range overrides {
		fmt.Fprintf(&output, "%U..%U %d\n", interval.first, interval.last, interval.value)
	}
	return output.String()
}
