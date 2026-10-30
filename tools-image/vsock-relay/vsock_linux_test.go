//go:build linux

package main

import (
	"errors"
	"net"
	"sync"
	"testing"
	"time"

	"golang.org/x/sys/unix"
)

func socketPair(t *testing.T) (int, int) {
	t.Helper()
	fds, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_STREAM|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		t.Fatalf("socketpair: %v", err)
	}
	return fds[0], fds[1]
}

// After Close the descriptor is closed and its number can be recycled. No
// later Read/Write/deadline call may touch that recycled number; only then is
// it safe for the relay to close connections while the peer keeps a fd open.
func TestClosedVsockConnNeverTouchesRecycledFD(t *testing.T) {
	fd, originalPeer := socketPair(t)
	defer unix.Close(originalPeer)
	connection := newVsockConn(fd, vsockAddr{}, vsockAddr{})
	closedFD := connection.fd
	if err := connection.Close(); err != nil {
		t.Fatalf("close: %v", err)
	}

	// Force the kernel to hand the closed number to an unrelated socket.
	freshA, freshB := socketPair(t)
	var recycled, unrelated int
	switch {
	case freshA == closedFD:
		recycled, unrelated = freshA, freshB
	case freshB == closedFD:
		recycled, unrelated = freshB, freshA
	default:
		_ = unix.Close(freshA)
		_ = unix.Close(freshB)
		t.Skipf("descriptor %d was not recycled (got %d and %d)", closedFD, freshA, freshB)
	}
	defer func() {
		_ = unix.Close(recycled)
		_ = unix.Close(unrelated)
	}()

	timeout := unix.NsecToTimeval((50 * time.Millisecond).Nanoseconds())
	if err := unix.SetsockoptTimeval(recycled, unix.SOL_SOCKET, unix.SO_RCVTIMEO, &timeout); err != nil {
		t.Fatalf("set timeout on unrelated socket: %v", err)
	}

	// A stale read must not consume data that belongs to the unrelated socket.
	if _, err := connection.Read(make([]byte, 8)); !errors.Is(err, net.ErrClosed) {
		t.Fatalf("Read after Close = %v, want net.ErrClosed", err)
	}
	if _, err := connection.Write([]byte("leak")); !errors.Is(err, net.ErrClosed) {
		t.Fatalf("Write after Close = %v, want net.ErrClosed", err)
	}
	if err := connection.SetReadDeadline(time.Now().Add(time.Second)); !errors.Is(err, net.ErrClosed) {
		t.Fatalf("SetReadDeadline after Close = %v, want net.ErrClosed", err)
	}
	if err := connection.SetDeadline(time.Now().Add(time.Second)); !errors.Is(err, net.ErrClosed) {
		t.Fatalf("SetDeadline after Close = %v, want net.ErrClosed", err)
	}
	if err := connection.Close(); err != nil {
		t.Fatalf("second Close: %v", err)
	}

	// The unrelated socket must be fully intact in both directions.
	if _, err := unix.Write(unrelated, []byte("probe")); err != nil {
		t.Fatalf("write unrelated socket: %v", err)
	}
	buffer := make([]byte, 5)
	read, err := unix.Read(recycled, buffer)
	if err != nil || read != 5 || string(buffer[:read]) != "probe" {
		t.Fatalf("unrelated socket data corrupted: n=%d err=%v data=%q", read, err, buffer[:read])
	}
	if err := unix.SetsockoptTimeval(unrelated, unix.SOL_SOCKET, unix.SO_RCVTIMEO, &timeout); err != nil {
		t.Fatalf("set timeout: %v", err)
	}
	if leaked, _ := unix.Read(unrelated, buffer); leaked > 0 {
		t.Fatalf("closed connection wrote %q to the recycled descriptor", buffer[:leaked])
	}
}

// Close racing in-flight Read/Write/deadline calls must be safe: in-flight
// calls are unblocked, the descriptor is not closed underneath them, and every
// later call reports net.ErrClosed. Run with -race.
func TestConcurrentCloseAndIO(t *testing.T) {
	fd, peer := socketPair(t)
	defer unix.Close(peer)
	connection := newVsockConn(fd, vsockAddr{}, vsockAddr{})

	var wait sync.WaitGroup
	stop := make(chan struct{})
	for range 8 {
		wait.Add(1)
		go func() {
			defer wait.Done()
			buffer := make([]byte, 32)
			for {
				select {
				case <-stop:
					return
				default:
				}
				_, _ = connection.Read(buffer)
				_, _ = connection.Write([]byte("x"))
				_ = connection.SetReadDeadline(time.Now().Add(time.Millisecond))
			}
		}()
	}

	time.Sleep(20 * time.Millisecond)
	if err := connection.Close(); err != nil {
		t.Fatalf("close: %v", err)
	}
	close(stop)
	wait.Wait()

	// The peer descriptor is still a valid, open stream socket; a stale Close
	// would have corrupted it.
	if _, err := unix.GetsockoptInt(peer, unix.SOL_SOCKET, unix.SO_TYPE); err != nil {
		t.Fatalf("peer socket invalid after concurrent close: %v", err)
	}
}
