package control

import (
	"errors"
	"io/fs"
	"net"
	"os"
	"strings"
	"syscall"
	"time"
)

const connectRetryInterval = 5 * time.Millisecond

var (
	errPrivateSocket = errors.New("private control socket identity required")
	errSocketMode    = errors.New("control socket mode is not 0600")
	errWriteClosed   = errors.New("control endpoint disconnected during write")
)

type Client struct {
	conn *net.UnixConn
}

func Connect(path string, deadline time.Time) (*Client, error) {
	return connect(path, deadline, false)
}

func ConnectStarting(path string, deadline time.Time) (*Client, error) {
	return connect(path, deadline, true)
}

func connect(path string, deadline time.Time, starting bool) (*Client, error) {
	dialer := net.Dialer{Deadline: deadline}
	for time.Now().Before(deadline) {
		client, err := connectOnce(path, dialer)
		if err == nil {
			return client, nil
		}
		retry := errors.Is(err, syscall.EAGAIN) || starting &&
			(errors.Is(err, fs.ErrNotExist) || errors.Is(err, syscall.ECONNREFUSED) || err == errSocketMode)
		if !retry {
			if err == errSocketMode {
				return nil, errPrivateSocket
			}
			return nil, deadlineError(err)
		}
		time.Sleep(min(connectRetryInterval, time.Until(deadline)))
	}
	return nil, errDeadline
}

func connectOnce(path string, dialer net.Dialer) (*Client, error) {
	info, err := os.Lstat(path)
	if err != nil {
		return nil, err
	}
	stat, ok := info.Sys().(*syscall.Stat_t)
	if !ok || info.Mode().Type() != os.ModeSocket || stat.Uid != uint32(os.Geteuid()) {
		return nil, errPrivateSocket
	}
	if info.Mode().Perm() != 0o600 {
		return nil, errSocketMode
	}
	// Go interprets a leading @ as an abstract Unix socket address.
	if strings.HasPrefix(path, "@") {
		path = "./" + path
	}
	conn, err := dialer.Dial("unix", path)
	if err != nil {
		return nil, err
	}
	return &Client{conn: conn.(*net.UnixConn)}, nil
}

func (c *Client) Exchange(body []byte, deadline time.Time) (AdmittedFrame, error) {
	if !time.Now().Before(deadline) {
		return AdmittedFrame{}, errDeadline
	}
	frame, err := EncodeFrame(body)
	if err != nil {
		return AdmittedFrame{}, err
	}
	if err := c.writeFrame(frame, deadline); err != nil {
		return AdmittedFrame{}, err
	}
	return ReadReply(c.conn, deadline)
}

// ExchangeRaw leaves payload validation to the caller's protocol.
func (c *Client) ExchangeRaw(body []byte, limit int, deadline time.Time) (AdmittedFrame, error) {
	if !time.Now().Before(deadline) {
		return AdmittedFrame{}, errDeadline
	}
	if limit < len(body) || limit > maxFrameBody {
		return AdmittedFrame{}, errFrameSize
	}
	if err := c.writeFrame(frameBody(body), deadline); err != nil {
		return AdmittedFrame{}, err
	}
	return readRawReply(c.conn, limit, deadline)
}

func (c *Client) writeFrame(frame []byte, deadline time.Time) error {
	if !time.Now().Before(deadline) {
		return errDeadline
	}
	if err := c.conn.SetWriteDeadline(deadline); err != nil {
		return deadlineError(err)
	}
	for len(frame) > 0 {
		if !time.Now().Before(deadline) {
			return errDeadline
		}
		count, err := c.conn.Write(frame)
		if err != nil {
			return deadlineError(err)
		}
		if count == 0 {
			return errWriteClosed
		}
		frame = frame[count:]
	}
	return nil
}

func (c *Client) Close() error {
	return c.conn.Close()
}
