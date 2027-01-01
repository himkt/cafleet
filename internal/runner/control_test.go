package runner

import (
	"bytes"
	"encoding/binary"
	"testing"

	"github.com/himkt/cafleet/internal/control"
)

func TestRunningShutdownEncodesIncompleteCleanup(t *testing.T) {
	for _, tc := range []struct {
		exit *control.LifecycleExit
		want string
	}{
		{&control.LifecycleExit{Kind: "Signal", Value: 9}, `{"Signal":9}`},
		{nil, "null"},
	} {
		frame, err := encodeRunningShutdown(control.ShutdownReply{
			NativeExit: tc.exit, CleanupState: "incomplete", Diagnostics: []string{"first", "second"},
		}, nil)
		want := `{"protocol_version":3,"result":{"native_exit":` + tc.want + `,"cleanup_state":"incomplete","diagnostics":["first","second"]}}`
		if err != nil || !bytes.Equal(frame, runningControlWire(want)) {
			t.Fatalf("shutdown frame = %q, %v, want framed %s", frame, err, want)
		}
	}
}

func runningControlWire(body string) []byte {
	return append(binary.BigEndian.AppendUint32(nil, uint32(len(body))), body...)
}
