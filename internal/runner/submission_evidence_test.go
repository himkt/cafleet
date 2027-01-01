package runner

import (
	"testing"

	"github.com/himkt/cafleet/internal/detector"
)

func TestSubmissionEvidenceTrailingNewlineIsLiteralMismatch(t *testing.T) {
	inspection := detector.ComposerInspection{Guard: "clear", Comparison: "trailing_newline", Fits: true}
	if got := stagedLiteralObstacle(inspection); got != "literal_mismatch" {
		t.Fatalf("unexpected stop cause for a trailing newline: %q", got)
	}
}
