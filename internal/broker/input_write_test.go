package broker

import (
	"crypto/sha256"
	"fmt"
	"testing"
)

func TestInputPayloadDigestUsesCanonicalLiteralAndRun(t *testing.T) {
	const literal = "say \"hi\" λ <&> /\\\n"
	for _, test := range []struct {
		runID     int64
		kind      InputKind
		canonical string
	}{
		{7, "prompt", `{"kind":"prompt","literal":"say \"hi\" λ <&> /\\\n","run_id":7}`},
		{7, "exec", `{"kind":"exec","literal":"say \"hi\" λ <&> /\\\n","run_id":7}`},
		{8, "prompt", `{"kind":"prompt","literal":"say \"hi\" λ <&> /\\\n","run_id":8}`},
	} {
		got, err := InputPayloadDigest(test.runID, test.kind, literal)
		want := fmt.Sprintf("%x", sha256.Sum256([]byte(test.canonical)))
		if err != nil || got != want {
			t.Errorf("digest of %s = %q, %v; want %q", test.canonical, got, err, want)
		}
	}
}
