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

// vsockConn is a blocking AF_VSOCK stream with an explicit lifecycle.
//
// The descriptor is closed only after every in-flight syscall has observed the
// closed state and returned, so a descriptor number that the kernel recycles
// after close can never be touched by this connection again. Close is
// idempotent and unblocks concurrent Read/Write with shutdown(2) before
// closing the descriptor.
//
// There is deliberately no CloseWrite: Firecracker does not propagate a
// one-sided shutdown to the peer, and calling shutdown after the peer closed is
// the path that could race a recycled descriptor.
type vsockConn struct {
	mu        sync.Mutex
	cond      *sync.Cond
	fd        int
	closed    bool
	inflight  int
	closeErr  error
	closeDone chan struct{}
	local     vsockAddr
	remote    vsockAddr
}

func newVsockConn(fd int, local, remote vsockAddr) *vsockConn {
	connection := &vsockConn{fd: fd, local: local, remote: remote}
	connection.cond = sync.NewCond(&connection.mu)
	return connection
}

// begin pins the descriptor for one syscall. It must be paired with end.
func (c *vsockConn) begin(op string) (int, error) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.closed {
		return -1, &net.OpError{Op: op, Net: "vsock", Err: net.ErrClosed}
	}
	c.inflight++
	return c.fd, nil
}

func (c *vsockConn) end() {
	c.mu.Lock()
	c.inflight--
	if c.inflight == 0 {
		c.cond.Broadcast()
	}
	c.mu.Unlock()
}

func (c *vsockConn) Read(buffer []byte) (int, error) {
	fd, err := c.begin("read")
	if err != nil {
		return 0, err
	}
	defer c.end()
	for {
		read, err := unix.Read(fd, buffer)
		if errors.Is(err, unix.EINTR) {
			continue
		}
		if err != nil {
			return 0, wrapDeadline("read", err)
		}
		if read == 0 {
			// The raw syscall reports EOF as (0, nil); net.Conn must say io.EOF
			// or copy loops spin forever.
			return 0, io.EOF
		}
		return read, nil
	}
}

func (c *vsockConn) Write(buffer []byte) (int, error) {
	fd, err := c.begin("write")
	if err != nil {
		return 0, err
	}
	defer c.end()
	written := 0
	for written < len(buffer) {
		count, err := unix.Write(fd, buffer[written:])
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

func (c *vsockConn) Close() error {
	c.mu.Lock()
	if c.closed {
		done := c.closeDone
		c.mu.Unlock()
		<-done
		c.mu.Lock()
		err := c.closeErr
		c.mu.Unlock()
		return err
	}
	c.closed = true
	c.closeDone = make(chan struct{})
	done := c.closeDone
	fd := c.fd
	c.mu.Unlock()

	// Unblock in-flight calls; the descriptor stays open until they return.
	_ = unix.Shutdown(fd, unix.SHUT_RDWR)

	c.mu.Lock()
	for c.inflight > 0 {
		c.cond.Wait()
	}
	c.closeErr = unix.Close(fd)
	err := c.closeErr
	c.mu.Unlock()
	close(done)
	return err
}

func (c *vsockConn) LocalAddr() net.Addr  { return c.local }
func (c *vsockConn) RemoteAddr() net.Addr { return c.remote }

func (c *vsockConn) SetDeadline(deadline time.Time) error {
	return errors.Join(c.SetReadDeadline(deadline), c.SetWriteDeadline(deadline))
}

func (c *vsockConn) SetReadDeadline(deadline time.Time) error {
	return c.setSockTimeout("set-read-deadline", unix.SO_RCVTIMEO, deadline)
}

func (c *vsockConn) SetWriteDeadline(deadline time.Time) error {
	return c.setSockTimeout("set-write-deadline", unix.SO_SNDTIMEO, deadline)
}

func (c *vsockConn) setSockTimeout(op string, option int, deadline time.Time) error {
	fd, err := c.begin(op)
	if err != nil {
		return err
	}
	defer c.end()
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

func wrapDeadline(op string, err error) error {
	if errors.Is(err, unix.EAGAIN) || errors.Is(err, unix.EWOULDBLOCK) {
		return os.ErrDeadlineExceeded
	}
	return &net.OpError{Op: op, Net: "vsock", Err: err}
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
		return newVsockConn(
			fd,
			vsockAddr{cid: unix.VMADDR_CID_ANY, port: l.port},
			vsockAddr{cid: remote.CID, port: remote.Port},
		), nil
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
	return newVsockConn(
		fd,
		vsockAddr{cid: unix.VMADDR_CID_ANY, port: 0},
		vsockAddr{cid: cid, port: port},
	), nil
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
