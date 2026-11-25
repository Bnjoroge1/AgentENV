//go:build linux

package main

import (
	"errors"
	"fmt"
	"net"
	"os"
	"sync"
	"sync/atomic"
	"time"

	"golang.org/x/sys/unix"
)

// vsockDialTimeout bounds one connect to the host broker. Keep it in step with
// upstreamDialTimeout in relay.go so both directions fail alike.
const vsockDialTimeout = 5 * time.Second

// vsockAddr identifies one endpoint of a guest vsock connection.
type vsockAddr struct {
	cid  uint32
	port uint32
}

func (a vsockAddr) Network() string { return "vsock" }

func (a vsockAddr) String() string { return fmt.Sprintf("%d:%d", a.cid, a.port) }

// vsockConn is an AF_VSOCK stream owned by Go's netpoller. The descriptor is
// switched to non-blocking mode and wrapped in os.File, so a Read or Write that
// cannot make progress parks the goroutine instead of pinning an OS thread.
// Deadlines therefore use the runtime poller (an expired deadline fails
// immediately), and os.File.Close coordinates with in-flight operations before
// the descriptor can be recycled.
//
// There is deliberately no CloseWrite: Firecracker does not propagate a
// one-sided shutdown, and the relay closes the whole pair on first EOF.
type vsockConn struct {
	file      *os.File
	local     vsockAddr
	remote    vsockAddr
	closed    atomic.Bool
	closeOnce sync.Once
	closeErr  error
}

func newVsockConn(fd int, local, remote vsockAddr) (*vsockConn, error) {
	if err := unix.SetNonblock(fd, true); err != nil {
		_ = unix.Close(fd)
		return nil, &net.OpError{Op: "set-nonblock", Net: "vsock", Err: err}
	}
	file := os.NewFile(uintptr(fd), "vsock")
	if file == nil {
		_ = unix.Close(fd)
		return nil, &net.OpError{Op: "wrap", Net: "vsock", Err: os.ErrInvalid}
	}
	return &vsockConn{file: file, local: local, remote: remote}, nil
}

func closedError(op string) error {
	return &net.OpError{Op: op, Net: "vsock", Err: net.ErrClosed}
}

func normalizeFileError(op string, err error) error {
	if err == nil {
		return nil
	}
	if errors.Is(err, os.ErrClosed) {
		return closedError(op)
	}
	return err
}

func (c *vsockConn) Read(buffer []byte) (int, error) {
	if c.closed.Load() {
		return 0, closedError("read")
	}
	read, err := c.file.Read(buffer)
	if err != nil && c.closed.Load() {
		return read, closedError("read")
	}
	return read, normalizeFileError("read", err)
}

func (c *vsockConn) Write(buffer []byte) (int, error) {
	if c.closed.Load() {
		return 0, closedError("write")
	}
	written, err := c.file.Write(buffer)
	if err != nil && c.closed.Load() {
		return written, closedError("write")
	}
	return written, normalizeFileError("write", err)
}

func (c *vsockConn) Close() error {
	c.closeOnce.Do(func() {
		c.closed.Store(true)
		// Wake a poller-parked Read/Write before the poller drops the fd.
		if raw, err := c.file.SyscallConn(); err == nil {
			_ = raw.Control(func(fd uintptr) {
				_ = unix.Shutdown(int(fd), unix.SHUT_RDWR)
			})
		}
		c.closeErr = c.file.Close()
	})
	return c.closeErr
}

func (c *vsockConn) LocalAddr() net.Addr  { return c.local }
func (c *vsockConn) RemoteAddr() net.Addr { return c.remote }

func (c *vsockConn) SetDeadline(deadline time.Time) error {
	if c.closed.Load() {
		return closedError("set-deadline")
	}
	err := c.file.SetDeadline(deadline)
	if err != nil && c.closed.Load() {
		return closedError("set-deadline")
	}
	return normalizeFileError("set-deadline", err)
}

func (c *vsockConn) SetReadDeadline(deadline time.Time) error {
	if c.closed.Load() {
		return closedError("set-read-deadline")
	}
	err := c.file.SetReadDeadline(deadline)
	if err != nil && c.closed.Load() {
		return closedError("set-read-deadline")
	}
	return normalizeFileError("set-read-deadline", err)
}

func (c *vsockConn) SetWriteDeadline(deadline time.Time) error {
	if c.closed.Load() {
		return closedError("set-write-deadline")
	}
	err := c.file.SetWriteDeadline(deadline)
	if err != nil && c.closed.Load() {
		return closedError("set-write-deadline")
	}
	return normalizeFileError("set-write-deadline", err)
}

// vsockListener accepts host-initiated connections on one guest AF_VSOCK port.
//
// The socket is non-blocking and Accept waits in poll(2) on the listener plus a
// wake pipe, so Close reliably wakes a blocked accept and the descriptors are
// closed exactly once, by whichever side is last to use them.
type vsockListener struct {
	mu       sync.Mutex
	fd       int
	port     uint32
	wakeR    int
	wakeW    int
	active   int
	closed   bool
	closeErr error
}

func listenVsock(port uint32) (net.Listener, error) {
	fd, err := unix.Socket(unix.AF_VSOCK, unix.SOCK_STREAM|unix.SOCK_CLOEXEC|unix.SOCK_NONBLOCK, 0)
	if err != nil {
		return nil, err
	}
	if err := unix.Bind(fd, &unix.SockaddrVM{CID: unix.VMADDR_CID_ANY, Port: port}); err != nil {
		_ = unix.Close(fd)
		return nil, err
	}
	// A generous accept queue: a burst of host-initiated connections can
	// arrive faster than the accept loop schedules goroutines, and a full
	// queue makes Firecracker fail the connection instead of retrying.
	if err := unix.Listen(fd, 1024); err != nil {
		_ = unix.Close(fd)
		return nil, err
	}
	var wake [2]int
	if err := unix.Pipe2(wake[:], unix.O_CLOEXEC|unix.O_NONBLOCK); err != nil {
		_ = unix.Close(fd)
		return nil, err
	}
	return &vsockListener{fd: fd, port: port, wakeR: wake[0], wakeW: wake[1]}, nil
}

func (l *vsockListener) Accept() (net.Conn, error) {
	l.mu.Lock()
	if l.closed {
		l.mu.Unlock()
		return nil, closedError("accept")
	}
	l.active++
	l.mu.Unlock()

	pollDescriptors := []unix.PollFd{
		{Fd: int32(l.fd), Events: unix.POLLIN},
		{Fd: int32(l.wakeR), Events: unix.POLLIN},
	}
	for {
		if _, err := unix.Poll(pollDescriptors, -1); err != nil {
			if errors.Is(err, unix.EINTR) {
				continue
			}
			l.finishAccept()
			return nil, &net.OpError{Op: "accept", Net: "vsock", Err: err}
		}
		if pollDescriptors[1].Revents != 0 {
			l.finishAccept()
			return nil, closedError("accept")
		}
		if pollDescriptors[0].Revents&(unix.POLLIN|unix.POLLERR|unix.POLLHUP) == 0 {
			continue
		}
		fd, sockaddr, err := unix.Accept4(l.fd, unix.SOCK_CLOEXEC|unix.SOCK_NONBLOCK)
		if errors.Is(err, unix.EAGAIN) || errors.Is(err, unix.EINTR) {
			continue
		}
		if err != nil {
			l.finishAccept()
			return nil, &net.OpError{Op: "accept", Net: "vsock", Err: err}
		}
		remote, ok := sockaddr.(*unix.SockaddrVM)
		// --serve listeners exist for the host only. A guest-local process can
		// reach them over the vsock loopback transport (VMADDR_CID_LOCAL or the
		// guest's own CID), which would turn the relay into an unbrokered path
		// to envd and sshd; drop those peers without handing out a connection.
		if !ok || remote.CID != unix.VMADDR_CID_HOST {
			if ok {
				debugf("rejecting vsock peer from CID %d: --serve mappings are host-only", remote.CID)
			}
			_ = unix.Close(fd)
			// finishAccept drops the in-flight marker; re-arm it before polling
			// again so a concurrent Close cannot close the descriptors under us.
			l.finishAccept()
			l.mu.Lock()
			if l.closed {
				l.mu.Unlock()
				return nil, closedError("accept")
			}
			l.active++
			l.mu.Unlock()
			continue
		}
		l.finishAccept()
		connection, err := newVsockConn(
			fd,
			vsockAddr{cid: unix.VMADDR_CID_ANY, port: l.port},
			vsockAddr{cid: remote.CID, port: remote.Port},
		)
		if err != nil {
			return nil, err
		}
		return connection, nil
	}
}

func (l *vsockListener) finishAccept() {
	l.mu.Lock()
	l.active--
	if l.closed && l.active == 0 {
		l.closeDescriptors()
	}
	l.mu.Unlock()
}

func (l *vsockListener) closeDescriptors() {
	if l.fd >= 0 {
		_ = unix.Close(l.fd)
		l.fd = -1
	}
	if l.wakeR >= 0 {
		_ = unix.Close(l.wakeR)
		l.wakeR = -1
	}
	if l.wakeW >= 0 {
		_ = unix.Close(l.wakeW)
		l.wakeW = -1
	}
}

func (l *vsockListener) Close() error {
	l.mu.Lock()
	defer l.mu.Unlock()
	if l.closed {
		return l.closeErr
	}
	l.closed = true
	if l.wakeW >= 0 {
		_, _ = unix.Write(l.wakeW, []byte{0})
	}
	if l.active == 0 {
		l.closeDescriptors()
	}
	return nil
}

func (l *vsockListener) Addr() net.Addr {
	return vsockAddr{cid: unix.VMADDR_CID_ANY, port: l.port}
}

// dialVsock connects to the host (or another CID) on port. The socket is
// non-blocking from creation; completion is waited for with a bounded poll(2)
// on writability, so a stalled host listener cannot pin a thread past the
// deadline. The fd is then handed to the netpoller via newVsockConn.
func dialVsock(cid, port uint32) (net.Conn, error) {
	fd, err := unix.Socket(unix.AF_VSOCK, unix.SOCK_STREAM|unix.SOCK_CLOEXEC|unix.SOCK_NONBLOCK, 0)
	if err != nil {
		return nil, err
	}
	err = unix.Connect(fd, &unix.SockaddrVM{CID: cid, Port: port})
	if err != nil && !errors.Is(err, unix.EINPROGRESS) && !errors.Is(err, unix.EAGAIN) {
		_ = unix.Close(fd)
		return nil, &net.OpError{Op: "dial", Net: "vsock", Err: err}
	}
	if err != nil {
		deadline := time.Now().Add(vsockDialTimeout)
		for {
			remaining := time.Until(deadline)
			if remaining <= 0 {
				_ = unix.Close(fd)
				return nil, &net.OpError{Op: "dial", Net: "vsock", Err: os.ErrDeadlineExceeded}
			}
			timeout := int(remaining / time.Millisecond)
			if timeout > 1000 {
				timeout = 1000
			}
			pollDescriptor := []unix.PollFd{{Fd: int32(fd), Events: unix.POLLOUT}}
			ready, pollErr := unix.Poll(pollDescriptor, timeout)
			if errors.Is(pollErr, unix.EINTR) {
				continue
			}
			if pollErr != nil {
				_ = unix.Close(fd)
				return nil, &net.OpError{Op: "dial", Net: "vsock", Err: pollErr}
			}
			if ready > 0 {
				break
			}
		}
		soErr, sockErr := unix.GetsockoptInt(fd, unix.SOL_SOCKET, unix.SO_ERROR)
		if sockErr != nil {
			_ = unix.Close(fd)
			return nil, &net.OpError{Op: "dial", Net: "vsock", Err: sockErr}
		}
		if soErr != 0 {
			_ = unix.Close(fd)
			return nil, &net.OpError{Op: "dial", Net: "vsock", Err: unix.Errno(soErr)}
		}
	}
	connection, err := newVsockConn(
		fd,
		vsockAddr{cid: unix.VMADDR_CID_ANY, port: 0},
		vsockAddr{cid: cid, port: port},
	)
	if err != nil {
		return nil, err
	}
	return connection, nil
}

// probeVsock checks that this guest can actually reach the host. The family
// alone is not enough: with virtio-vsock loaded but no device attached,
// socket(AF_VSOCK) and bind both succeed and only the first dial fails with
// ENODEV, which would leave the published sockets present but dead.
func probeVsock() error {
	fd, err := unix.Socket(unix.AF_VSOCK, unix.SOCK_STREAM|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return err
	}
	_ = unix.Close(fd)
	return probeVsockDevice(virtioVsockDriverDir)
}

// isUnsupported reports errors that mean "this guest cannot do vsock", which
// parking turns into a quiet no-op instead of a runsv restart loop.
func isUnsupported(err error) bool {
	return errors.Is(err, errNoVsockDevice) ||
		errors.Is(err, unix.EAFNOSUPPORT) ||
		errors.Is(err, unix.EPROTONOSUPPORT) ||
		errors.Is(err, unix.ENODEV) ||
		errors.Is(err, unix.ENOSYS)
}
