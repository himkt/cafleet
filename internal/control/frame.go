package control

import (
	"bytes"
	"context"
	"encoding/binary"
	"encoding/json"
	"encoding/json/jsontext"
	jsonv2 "encoding/json/v2"
	"errors"
	"io"
	"net"
	"os"
	"time"
)

const maxFrameBody = 65_536

// Match the nesting limit of the Rust serde_json decoder.
const maxJSONDepth = 127

var (
	errFrameSize     = errors.New("control frame exceeds size limit")
	errTruncated     = errors.New("truncated control frame")
	errMalformedJSON = errors.New("malformed or duplicate control JSON fields")
	errVersion       = errors.New("control frame requires integer protocol_version 3")
	errDisconnected  = errors.New("control endpoint disconnected before reply")
	errMultiple      = errors.New("unexpected multiple control replies")
	errDeadline      = errors.New("operation exceeded its deadline")
)

type AdmittedFrame struct {
	Body       []byte
	AdmittedAt time.Time
}

type Decoder struct {
	header     [4]byte
	headerLen  int
	body       []byte
	admittedAt time.Time
}

func (d *Decoder) Feed(chunk []byte, observedAt time.Time) ([]AdmittedFrame, error) {
	return d.feed(chunk, observedAt, maxFrameBody)
}

func (d *Decoder) feed(chunk []byte, observedAt time.Time, limit int) ([]AdmittedFrame, error) {
	var frames []AdmittedFrame
	for len(chunk) > 0 {
		if d.headerLen == 0 {
			d.admittedAt = observedAt
		}
		count := copy(d.header[d.headerLen:], chunk)
		d.headerLen += count
		chunk = chunk[count:]
		if d.headerLen < len(d.header) {
			break
		}
		length := binary.BigEndian.Uint32(d.header[:])
		if length > uint32(limit) {
			return nil, errFrameSize
		}
		if d.body == nil {
			d.body = make([]byte, 0, length)
		}
		count = min(int(length)-len(d.body), len(chunk))
		d.body = append(d.body, chunk[:count]...)
		chunk = chunk[count:]
		if len(d.body) == int(length) {
			frames = append(frames, AdmittedFrame{Body: d.body, AdmittedAt: d.admittedAt})
			*d = Decoder{}
		}
	}
	return frames, nil
}

func (d *Decoder) Finish() error {
	if d.headerLen != 0 {
		return errTruncated
	}
	return nil
}

func EncodeFrame(body []byte) ([]byte, error) {
	if len(body) > maxFrameBody {
		return nil, errFrameSize
	}
	if _, err := DecodeBody(body); err != nil {
		return nil, err
	}
	return frameBody(body), nil
}

func frameBody(body []byte) []byte {
	frame := make([]byte, 4+len(body))
	binary.BigEndian.PutUint32(frame, uint32(len(body)))
	copy(frame[4:], body)
	return frame
}

func DecodeBody(body []byte) (map[string]json.RawMessage, error) {
	if !validControlJSON(body) {
		return nil, errMalformedJSON
	}
	if jsontext.Value(body).Kind() != '{' {
		return nil, errVersion
	}
	var fields map[string]json.RawMessage
	if err := jsonv2.Unmarshal(body, &fields); err != nil {
		return nil, errMalformedJSON
	}
	if !bytes.Equal(fields["protocol_version"], []byte("3")) {
		return nil, errVersion
	}
	return fields, nil
}

func validControlJSON(body []byte) bool {
	decoder := jsontext.NewDecoder(bytes.NewReader(body))
	for {
		token, err := decoder.ReadToken()
		depth := decoder.StackDepth()
		if err != nil || depth > maxJSONDepth {
			return false
		}
		if token.Kind() == '0' {
			if _, err := token.Float(); err != nil {
				return false
			}
		}
		if depth == 0 {
			_, err := decoder.ReadToken()
			return err == io.EOF
		}
	}
}

func ReadReply(conn net.Conn, deadline time.Time) (AdmittedFrame, error) {
	frame, err := readRawReply(conn, maxFrameBody, deadline)
	if err != nil {
		return AdmittedFrame{}, err
	}
	if _, err := DecodeBody(frame.Body); err != nil {
		return AdmittedFrame{}, err
	}
	return frame, nil
}

func readRawReply(conn net.Conn, limit int, deadline time.Time) (AdmittedFrame, error) {
	if !time.Now().Before(deadline) {
		return AdmittedFrame{}, errDeadline
	}
	if err := conn.SetReadDeadline(deadline); err != nil {
		return AdmittedFrame{}, deadlineError(err)
	}

	var decoder Decoder
	var buffer [4096]byte
	for {
		if !time.Now().Before(deadline) {
			return AdmittedFrame{}, errDeadline
		}
		count, readErr := conn.Read(buffer[:])
		if count > 0 {
			frames, err := decoder.feed(buffer[:count], time.Now(), limit)
			if err != nil {
				return AdmittedFrame{}, err
			}
			if len(frames) > 1 {
				return AdmittedFrame{}, errMultiple
			}
			if len(frames) == 1 {
				if err := decoder.Finish(); err != nil {
					return AdmittedFrame{}, err
				}
				return frames[0], nil
			}
		}
		if readErr == nil {
			continue
		}
		if errors.Is(readErr, io.EOF) {
			if err := decoder.Finish(); err != nil {
				return AdmittedFrame{}, err
			}
			return AdmittedFrame{}, errDisconnected
		}
		return AdmittedFrame{}, deadlineError(readErr)
	}
}

func deadlineError(err error) error {
	if errors.Is(err, os.ErrDeadlineExceeded) || errors.Is(err, context.DeadlineExceeded) {
		return errDeadline
	}
	return err
}
