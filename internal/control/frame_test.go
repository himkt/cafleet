package control

import (
	"bytes"
	"encoding/binary"
	"net"
	"strings"
	"testing"
	"time"
)

const (
	frameRustErrorBody = `{"protocol_version":3,"error":"failed"}`
	frameRustErrorWire = "\x00\x00\x00\x27" + frameRustErrorBody
	frameRustReplyBody = `{"protocol_version":3,"result":{"kind":"submission","submission":{"status":"uncertain","input_id":13,"stage":"partial","output_seq":null,"reason":"short write","delivery":{"status":"uncertain","method":"profile","reason":null}}}}`
)

func TestControlDecoderPreservesFirstHeaderObservationAndFrameBytes(t *testing.T) {
	var decoder Decoder
	start := time.Now()
	first, second, third := []byte(frameRustErrorWire), controlFixtureWire(frameRustReplyBody), []byte(frameRustErrorWire)
	if frames, err := decoder.Feed(first[:2], start); err != nil || len(frames) != 0 {
		t.Fatalf("partial header emitted %v, error %v", frames, err)
	}
	batch := bytes.Join([][]byte{first[2:], second, third[:1]}, nil)
	next := start.Add(10 * time.Millisecond)
	frames, err := decoder.Feed(batch, next)
	if err != nil || len(frames) != 2 {
		t.Fatalf("coalesced reads emitted %d frames, error %v", len(frames), err)
	}
	clear(batch)
	assertControlFrame(t, frames[0], frameRustErrorBody, start)
	assertControlFrame(t, frames[1], frameRustReplyBody, next)
	assertControlError(t, decoder.Finish(), "truncated control frame")
	tail, err := decoder.Feed(third[1:], next.Add(10*time.Millisecond))
	if err != nil || len(tail) != 1 {
		t.Fatalf("finished header emitted %d frames, error %v", len(tail), err)
	}
	assertControlFrame(t, tail[0], frameRustErrorBody, next)
	assertControlFrame(t, frames[1], frameRustReplyBody, next)
	if err := decoder.Finish(); err != nil {
		t.Fatalf("EOF after complete frames: %v", err)
	}
}

func TestControlFrameUsesInclusiveUTF8ByteLimit(t *testing.T) {
	const prefix = `{"protocol_version":3,"error":"界`
	const suffix = `"}`
	body := prefix + strings.Repeat("x", 65536-len(prefix)-len(suffix)) + suffix
	var decoder Decoder
	encoded, err := EncodeFrame([]byte(body))
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(encoded, controlFixtureWire(body)) {
		t.Fatalf("maximum body was rewritten or misframed: got %d wire bytes", len(encoded))
	}
	observed := time.Now()
	frames, err := decoder.Feed(encoded, observed)
	if err != nil || len(frames) != 1 {
		t.Fatalf("maximum body emitted %d frames, error %v", len(frames), err)
	}
	assertControlFrame(t, frames[0], body, observed)
	tooLong := strings.Replace(body, "界", "界x", 1)
	bad, err := EncodeFrame([]byte(tooLong))
	assertControlError(t, err, "control frame exceeds size limit")
	if len(bad) != 0 {
		t.Fatal("oversized body emitted wire bytes")
	}
	for _, size := range []uint32{65537, ^uint32(0)} {
		var decoder Decoder
		header := binary.BigEndian.AppendUint32(nil, size)
		for _, value := range header[:3] {
			if frames, err := decoder.Feed([]byte{value}, observed); err != nil || len(frames) != 0 {
				t.Fatalf("size %d: partial header emitted %v, error %v", size, frames, err)
			}
		}
		frames, err := decoder.Feed(header[3:], observed)
		assertControlError(t, err, "control frame exceeds size limit")
		if len(frames) != 0 {
			t.Fatalf("size %d: oversized header emitted %d frames", size, len(frames))
		}
	}
}

func TestControlCodecPreservesRustEnvelopeAndRejectsAmbiguousJSON(t *testing.T) {
	encoded, err := EncodeFrame([]byte(frameRustErrorBody))
	if err != nil || string(encoded) != frameRustErrorWire {
		t.Fatalf("Rust error reply encoded as %q, error %v", encoded, err)
	}
	const large = `{"protocol_version":3,"identity":{"owner_epoch":18446744073709551615},"value":null}`
	fields, err := DecodeBody([]byte(large))
	if err != nil || string(fields["identity"]) != `{"owner_epoch":18446744073709551615}` || string(fields["value"]) != "null" {
		t.Fatalf("large integer or explicit null changed: %s, error %v", fields, err)
	}
	const badVersion = "control frame requires integer protocol_version 3"
	const badJSON = "malformed or duplicate control JSON fields"
	for _, tc := range []struct{ name, body, errorText string }{
		{"non-object", `[3]`, badVersion},
		{"missing version", `{"result":null}`, badVersion},
		{"wrong version", `{"protocol_version":2}`, badVersion},
		{"string version", `{"protocol_version":"3"}`, badVersion},
		{"decimal version", `{"protocol_version":3.0}`, badVersion},
		{"exponent version", `{"protocol_version":3e0}`, badVersion},
		{"duplicate version", `{"protocol_version":3,"protocol_version":3}`, badJSON},
		{"escaped nested duplicate", `{"protocol_version":3,"result":[{"id":1,"\u0069d":2}]}`, badJSON},
		{"invalid UTF-8", `{"protocol_version":3,"error":"` + "\xff" + `"}`, badJSON},
		{"unpaired surrogate", `{"protocol_version":3,"error":"\uD800"}`, badJSON},
		{"incomplete object", `{"protocol_version":3`, badJSON},
		{"second JSON value", `{"protocol_version":3} {}`, badJSON},
	} {
		t.Run(tc.name, func(t *testing.T) {
			body := []byte(tc.body)
			fields, err := DecodeBody(body)
			assertControlError(t, err, tc.errorText)
			if len(fields) != 0 {
				t.Fatal("invalid JSON exposed decoded fields")
			}
			encoded, err := EncodeFrame(body)
			assertControlError(t, err, tc.errorText)
			if len(encoded) != 0 {
				t.Fatal("invalid JSON emitted wire bytes")
			}
		})
	}
}

func TestControlReadReplyDistinguishesEOFAndRejectsUnexpectedBytes(t *testing.T) {
	for _, tc := range []struct{ name, wire, errorText string }{
		{"complete", frameRustErrorWire, ""},
		{"clean EOF before reply", "", "control endpoint disconnected before reply"},
		{"header EOF", frameRustErrorWire[:2], "truncated control frame"},
		{"body EOF", frameRustErrorWire[:len(frameRustErrorWire)-1], "truncated control frame"},
		{"complete trailing frame", frameRustErrorWire + frameRustErrorWire, "unexpected multiple control replies"},
		{"partial trailing frame", frameRustErrorWire + frameRustErrorWire[:2], "truncated control frame"},
		{"malformed payload", string(controlFixtureWire(`{"protocol_version":3} []`)), "malformed or duplicate control JSON fields"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			reader, writer := net.Pipe()
			defer reader.Close()
			defer writer.Close()
			go func() {
				defer writer.Close()
				if tc.wire != "" {
					writer.Write([]byte(tc.wire))
				}
			}()
			frame, err := ReadReply(reader, time.Now().Add(time.Second))
			if tc.errorText != "" {
				assertControlError(t, err, tc.errorText)
				if len(frame.Body) != 0 {
					t.Fatal("invalid reply returned a payload")
				}
				return
			}
			if err != nil || string(frame.Body) != frameRustErrorBody || frame.AdmittedAt.IsZero() {
				t.Fatalf("valid reply returned %+v, error %v", frame, err)
			}
		})
	}
}

func TestControlReadReplyKeepsOriginalDeadline(t *testing.T) {
	for _, tc := range []struct {
		name   string
		budget time.Duration
		wire   string
	}{
		{"already expired", -time.Millisecond, ""},
		{"stalled after fragmented header", 100 * time.Millisecond, frameRustErrorWire[:2]},
	} {
		t.Run(tc.name, func(t *testing.T) {
			reader, writer := net.Pipe()
			defer reader.Close()
			defer writer.Close()
			if tc.wire != "" {
				go writer.Write([]byte(tc.wire))
			}
			guard := time.AfterFunc(time.Second, func() { reader.Close() })
			defer guard.Stop()
			connection := &controlObservedConn{Conn: reader}
			deadline := time.Now().Add(tc.budget)
			frame, err := ReadReply(connection, deadline)
			assertControlError(t, err, "operation exceeded its deadline")
			if len(frame.Body) != 0 {
				t.Fatal("deadline-exceeded reply returned a payload")
			}
			if tc.budget < 0 {
				if connection.reads != 0 {
					t.Fatal("read began after the deadline expired")
				}
				return
			}
			if connection.bytesRead != len(tc.wire) || connection.reads < 2 || len(connection.deadlines) == 0 {
				t.Fatalf("did not observe a bounded read after the partial header: %+v", connection)
			}
			for _, actual := range connection.deadlines {
				if !actual.Equal(deadline) {
					t.Fatalf("read deadline changed by %v", actual.Sub(deadline))
				}
			}
		})
	}
}

type controlObservedConn struct {
	net.Conn
	deadlines []time.Time
	reads     int
	bytesRead int
}

func (conn *controlObservedConn) SetReadDeadline(deadline time.Time) error {
	if !deadline.IsZero() {
		conn.deadlines = append(conn.deadlines, deadline)
	}
	return conn.Conn.SetReadDeadline(deadline)
}

func (conn *controlObservedConn) SetDeadline(deadline time.Time) error {
	if !deadline.IsZero() {
		conn.deadlines = append(conn.deadlines, deadline)
	}
	return conn.Conn.SetDeadline(deadline)
}

func (conn *controlObservedConn) Read(buffer []byte) (int, error) {
	conn.reads++
	count, err := conn.Conn.Read(buffer)
	conn.bytesRead += count
	return count, err
}

func controlFixtureWire(body string) []byte {
	return append(binary.BigEndian.AppendUint32(nil, uint32(len(body))), body...)
}

func assertControlFrame(t *testing.T, frame AdmittedFrame, body string, observedAt time.Time) {
	t.Helper()
	if !bytes.Equal(frame.Body, []byte(body)) || !frame.AdmittedAt.Equal(observedAt) {
		t.Fatalf("frame body or admission time differs: got %d bytes at %v, want %d at %v",
			len(frame.Body), frame.AdmittedAt, len(body), observedAt)
	}
}

func assertControlError(t *testing.T, err error, want string) {
	t.Helper()
	if err == nil || err.Error() != want {
		t.Fatalf("error = %v, want %q", err, want)
	}
}
