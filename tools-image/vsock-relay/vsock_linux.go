//go:build linux

package main

import (
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"sync"
	"time"

	"golang.org/x/sys/unix"
)

// vsockAddr identifies one endpoint of a guest vsock connection.
type vsockAddr struct {
	cid  uint32
	port uint32
}

func (a vsockAddr) Network() string { return "vsock" }

func (a vsockAddr) String() string { return fmt.Sprintf("%d:%d", a.cid, a.port) }

// vsockConn is a blocking AF_VSOCK stream. Deadlines map to SO_RCVTIMEO and
// SO_SNDTIMEO; Close shuts the socket down before closing so a concurrent Read
// or Write is released.
type vsockConn struct {
	fd        int
	local     vsockAddr
	remote    vsockAddr
	closeOnce sync.Once
	closeErr  error
}

func (c *vsockConn) Read(buffer []byte) (int, error) {
	for {
		read, err := unix.Read(c.fd, buffer)
		if errors.Is(err, unix.EINTR) {
			continue
		}
		if err != nil {
			return 0, wrapDeadline("read", err)
		}
		if read == 0 {
			// The raw syscall returns (0, nil) at EOF; net.Conn implementations
			// must translate that to io.EOF or copy loops spin forever.
			return 0, io.EOF
		}
		return read, nil
	}
}

func (c *vsockConn) Write(buffer []byte) (int, error) {
	written := 0
	for written < len(buffer) {
		count, err := unix.Write(c.fd, buffer[written:])
		if errors.Is(err, unix.EINTR) {
			continue
		}
		if err != nil {
			return written, wrapDeadline("write", err)
		}
		if count == 0 {
			return written, &net.OpError{Op: "write", Net: "vsock", Err: io.ErrShortWrite}
		}
		written += count
	}
	return written, nil
}

func wrapDeadline(op string, err error) error {
	if errors.Is(err, unix.EAGAIN) || errors.Is(err, unix.EWOULDBLOCK) {
		return os.ErrDeadlineExceeded
	}
	return &net.OpError{Op: op, Net: "vsock", Err: err}
}

func (c *vsockConn) Close() error {
	c.closeOnce.Do(func() {
		_ = unix.Shutdown(c.fd, unix.SHUT_RDWR)
		c.closeErr = unix.Close(c.fd)
	})
	return c.closeErr
}

// CloseWrite propagates a half-close to the guest.
func (c *vsockConn) CloseWrite() error {
	return unix.Shutdown(c.fd, unix.SHUT_WR)
}

func (c *vsockConn) LocalAddr() net.Addr  { return c.local }
func (c *vsockConn) RemoteAddr() net.Addr { return c.remote }

func (c *vsockConn) SetDeadline(deadline time.Time) error {
	return errors.Join(c.SetReadDeadline(deadline), c.SetWriteDeadline(deadline))
}

func (c *vsockConn) SetReadDeadline(deadline time.Time) error {
	return setSockTimeout(c.fd, unix.SO_RCVTIMEO, deadline)
}

func (c *vsockConn) SetWriteDeadline(deadline time.Time) error {
	return setSockTimeout(c.fd, unix.SO_SNDTIMEO, deadline)
}

func setSockTimeout(fd, option int, deadline time.Time) error {
	timeout := unix.NsecToTimeval(0)
	if !deadline.IsZero() {
		remaining := time.Until(deadline)
		if remaining < 0 {
			remaining = 0
		}
		timeout = unix.NsecToTimeval(remaining.Nanoseconds())
	}
	return unix.SetsockoptTimeval(fd, unix.SOL_SOCKET, option, &timeout)
}

// vsockListener accepts host-initiated connections on one guest AF_VSOCK port.
type vsockListener struct {
	fd   int
	port uint32
}

func listenVsock(port uint32) (net.Listener, error) {
	fd, err := unix.Socket(unix.AF_VSOCK, unix.SOCK_STREAM|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return nil, err
	}
	if err := unix.Bind(fd, &unix.SockaddrVM{CID: unix.VMADDR_CID_ANY, Port: port}); err != nil {
		_ = unix.Close(fd)
		return nil, err
	}
	// A generous accept queue: a burst of host-initiated connections can
	// arrive faster than this loop schedules goroutines, and a full queue
	// makes Firecracker fail the connection instead of retrying.
	if err := unix.Listen(fd, 1024); err != nil {
		_ = unix.Close(fd)
		return nil, err
	}
	return &vsockListener{fd: fd, port: port}, nil
}

func (l *vsockListener) Accept() (net.Conn, error) {
	for {
		fd, sockaddr, err := unix.Accept4(l.fd, unix.SOCK_CLOEXEC)
		if errors.Is(err, unix.EINTR) {
			continue
		}
		if err != nil {
			return nil, &net.OpError{Op: "accept", Net: "vsock", Err: err}
		}
		remote, ok := sockaddr.(*unix.SockaddrVM)
		if !ok {
			_ = unix.Close(fd)
			continue
		}
		return &vsockConn{
			fd:     fd,
			local:  vsockAddr{cid: unix.VMADDR_CID_ANY, port: l.port},
			remote: vsockAddr{cid: remote.CID, port: remote.Port},
		}, nil
	}
}

func (l *vsockListener) Close() error { return unix.Close(l.fd) }

func (l *vsockListener) Addr() net.Addr {
	return vsockAddr{cid: unix.VMADDR_CID_ANY, port: l.port}
}

// dialVsock connects to the host (or another CID) on port.
func dialVsock(cid, port uint32) (net.Conn, error) {
	fd, err := unix.Socket(unix.AF_VSOCK, unix.SOCK_STREAM|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return nil, err
	}
	if err := unix.Connect(fd, &unix.SockaddrVM{CID: cid, Port: port}); err != nil {
		_ = unix.Close(fd)
		return nil, &net.OpError{Op: "dial", Net: "vsock", Err: err}
	}
	return &vsockConn{
		fd:     fd,
		local:  vsockAddr{cid: unix.VMADDR_CID_ANY, port: 0},
		remote: vsockAddr{cid: cid, port: port},
	}, nil
}

// probeVsock checks that the kernel exposes AF_VSOCK at all.
func probeVsock() error {
	fd, err := unix.Socket(unix.AF_VSOCK, unix.SOCK_STREAM|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return err
	}
	return unix.Close(fd)
}

func isUnsupported(err error) bool {
	return errors.Is(err, unix.EAFNOSUPPORT) ||
		errors.Is(err, unix.EPROTONOSUPPORT) ||
		errors.Is(err, unix.ENODEV) ||
		errors.Is(err, unix.ENOSYS)
}
