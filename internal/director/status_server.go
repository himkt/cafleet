//go:build darwin || linux

package director

import (
	"errors"
	"net"
	"os"
	"slices"
	"syscall"
	"time"

	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/storage"
	"golang.org/x/sys/unix"
)

const (
	statusMaxClients     = 4
	statusClientLifetime = 100 * time.Millisecond
)

type StatusEndpoint struct {
	identity control.StatusIdentity
	database storage.Identity
	listener *net.UnixListener
	path     string
	socket   os.FileInfo
	clients  []statusClient
}

type statusClient struct {
	fd       int
	deadline time.Time
	decoder  control.StatusDecoder
	reply    []byte
}

func BindStatusEndpoint(identity control.StatusIdentity) (*StatusEndpoint, error) {
	namespace, database, path, err := control.StatusEndpointAddress(identity)
	if err != nil {
		return nil, err
	}
	if err := namespace.Initialize(database); err != nil {
		return nil, err
	}
	listener, err := net.ListenUnix("unix", &net.UnixAddr{Name: path, Net: "unix"})
	if err != nil {
		return nil, err
	}
	listener.SetUnlinkOnClose(false)
	endpoint := &StatusEndpoint{identity: identity, database: database, listener: listener, path: path}
	socket, err := os.Lstat(path)
	if err != nil {
		return nil, errors.Join(err, endpoint.Close())
	}
	if !attachmentOwnedSocket(socket) {
		return nil, errors.Join(errors.New("private Director status socket identity required"), endpoint.Close())
	}
	endpoint.socket = socket
	if err := os.Chmod(path, 0o600); err != nil {
		return nil, errors.Join(err, endpoint.Close())
	}
	current, err := os.Lstat(path)
	if err != nil {
		return nil, errors.Join(err, endpoint.Close())
	}
	if !os.SameFile(socket, current) || !attachmentOwnedSocket(current) || current.Mode().Perm() != 0o600 {
		return nil, errors.Join(errors.New("Director status socket changed during bind"), endpoint.Close())
	}
	return endpoint, nil
}

func (endpoint *StatusEndpoint) Service(now time.Time, sample func() control.DirectorDelivery) {
	if endpoint.listener == nil {
		return
	}
	endpoint.clients = slices.DeleteFunc(endpoint.clients, func(client statusClient) bool {
		if now.Before(client.deadline) {
			return false
		}
		_ = unix.Close(client.fd)
		return true
	})
	if fd, err := acceptStatusClient(endpoint.listener); err == nil {
		if len(endpoint.clients) < statusMaxClients {
			endpoint.clients = append(endpoint.clients, statusClient{fd: fd, deadline: now.Add(statusClientLifetime)})
		} else {
			_ = unix.Close(fd)
		}
	}
	for index := 0; index < len(endpoint.clients); {
		client := &endpoint.clients[index]
		if endpoint.advance(client, now, sample) {
			index++
			continue
		}
		_ = unix.Close(client.fd)
		endpoint.clients = slices.Delete(endpoint.clients, index, index+1)
	}
}

func acceptStatusClient(listener *net.UnixListener) (int, error) {
	raw, err := listener.SyscallConn()
	if err != nil {
		return -1, err
	}
	var fd int
	var acceptErr error
	if err := raw.Control(func(listenerFD uintptr) {
		if !syscall.ForkLock.TryRLock() {
			acceptErr = syscall.EAGAIN
			return
		}
		defer syscall.ForkLock.RUnlock()
		fd, _, acceptErr = unix.Accept(int(listenerFD))
		if acceptErr == nil {
			unix.CloseOnExec(fd)
		}
	}); err != nil {
		return -1, err
	}
	if acceptErr != nil {
		return -1, acceptErr
	}
	if err := unix.SetNonblock(fd, true); err != nil {
		return -1, errors.Join(err, unix.Close(fd))
	}
	return fd, nil
}

func (endpoint *StatusEndpoint) advance(client *statusClient, now time.Time, sample func() control.DirectorDelivery) bool {
	if client.reply != nil {
		count, err := unix.Write(client.fd, client.reply)
		if statusSocketRetry(err) {
			return true
		}
		if err != nil || count == 0 {
			return false
		}
		client.reply = client.reply[count:]
		return len(client.reply) != 0
	}
	var buf [4096]byte
	count, err := unix.Read(client.fd, buf[:])
	if statusSocketRetry(err) {
		return true
	}
	if err != nil || count == 0 {
		return false
	}
	body, err := client.decoder.Feed(buf[:count], now)
	if err != nil || body == nil {
		return err == nil
	}
	if err := control.DecodeStatusRequest(body, endpoint.identity, endpoint.database); err != nil {
		return false
	}
	client.reply, err = control.EncodeStatusReply(endpoint.identity, endpoint.database, sample())
	return err == nil
}

func statusSocketRetry(err error) bool {
	return errors.Is(err, syscall.EAGAIN) || errors.Is(err, syscall.EWOULDBLOCK) || errors.Is(err, syscall.EINTR)
}

func (endpoint *StatusEndpoint) Close() error {
	var err error
	for _, client := range endpoint.clients {
		err = errors.Join(err, unix.Close(client.fd))
	}
	endpoint.clients = nil
	if endpoint.listener != nil {
		err = errors.Join(err, endpoint.listener.Close())
		endpoint.listener = nil
	}
	if endpoint.socket != nil {
		current, statErr := os.Lstat(endpoint.path)
		if statErr == nil && attachmentOwnedSocket(current) && os.SameFile(current, endpoint.socket) {
			statErr = os.Remove(endpoint.path)
		}
		if !errors.Is(statErr, os.ErrNotExist) {
			err = errors.Join(err, statErr)
		}
		endpoint.socket = nil
	}
	return err
}
