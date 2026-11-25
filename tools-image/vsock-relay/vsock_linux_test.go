//go:build linux

package main

import (
	"errors"
	"net"
	"os"
	"strconv"
	"strings"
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
	connection, err := newVsockConn(fd, vsockAddr{}, vsockAddr{})
	if err != nil {
		t.Fatalf("newVsockConn: %v", err)
	}
	closedFD := fd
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
	connection, err := newVsockConn(fd, vsockAddr{}, vsockAddr{})
	if err != nil {
		t.Fatalf("newVsockConn: %v", err)
	}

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

// SR-05: an already-expired deadline must fail immediately, not wait forever
// (a zero timeval used to mean "no timeout").
func TestPastDeadlineFailsImmediately(t *testing.T) {
	fd, peer := socketPair(t)
	defer unix.Close(peer)
	connection, err := newVsockConn(fd, vsockAddr{}, vsockAddr{})
	if err != nil {
		t.Fatalf("newVsockConn: %v", err)
	}
	defer connection.Close()
	if err := connection.SetReadDeadline(time.Now().Add(-time.Second)); err != nil {
		t.Fatalf("set deadline: %v", err)
	}
	started := time.Now()
	if _, err := connection.Read(make([]byte, 1)); !errors.Is(err, os.ErrDeadlineExceeded) {
		t.Fatalf("read = %v, want os.ErrDeadlineExceeded", err)
	}
	if elapsed := time.Since(started); elapsed > 100*time.Millisecond {
		t.Fatalf("expired deadline took %s", elapsed)
	}
}

// SR-02: idle connections must park in the runtime poller, not pin one OS
// thread each.
func threadCount(t *testing.T) int {
	t.Helper()
	data, err := os.ReadFile("/proc/self/status")
	if err != nil {
		t.Fatalf("read status: %v", err)
	}
	for _, line := range strings.Split(string(data), "\n") {
		if strings.HasPrefix(line, "Threads:") {
			value, err := strconv.Atoi(strings.TrimSpace(strings.TrimPrefix(line, "Threads:")))
			if err != nil {
				t.Fatalf("parse threads: %v", err)
			}
			return value
		}
	}
	t.Fatal("Threads line not found")
	return 0
}

func TestIdleConnectionsDoNotPinThreads(t *testing.T) {
	baseline := threadCount(t)
	const connections = 180
	readers := make([]*vsockConn, 0, connections)
	peers := make([]int, 0, connections)
	for range connections {
		fd, peer := socketPair(t)
		connection, err := newVsockConn(fd, vsockAddr{}, vsockAddr{})
		if err != nil {
			t.Fatalf("newVsockConn: %v", err)
		}
		readers = append(readers, connection)
		peers = append(peers, peer)
		go func(connection *vsockConn) {
			buffer := make([]byte, 1)
			_, _ = connection.Read(buffer)
		}(connection)
	}
	time.Sleep(200 * time.Millisecond)
	idle := threadCount(t)
	if idle > baseline+40 {
		t.Fatalf("threads with %d idle connections = %d (baseline %d); blocked reads are pinning threads",
			connections, idle, baseline)
	}
	for _, connection := range readers {
		_ = connection.Close()
	}
	for _, peer := range peers {
		_ = unix.Close(peer)
	}
}

// --serve listeners exist for the host only: a guest-local peer arriving over
// the vsock loopback transport must be dropped, not handed to the relay.
func TestVsockListenerRejectsGuestLocalPeers(t *testing.T) {
	listener, err := listenVsock(5997)
	if err != nil {
		t.Skipf("AF_VSOCK listen unavailable here: %v", err)
	}
	defer listener.Close()

	accepted := make(chan net.Conn, 1)
	go func() {
		connection, err := listener.Accept()
		if err == nil {
			accepted <- connection
		}
	}()

	client, err := dialVsock(unix.VMADDR_CID_LOCAL, 5997)
	if err != nil {
		t.Skipf("vsock loopback unavailable here: %v", err)
	}
	defer client.Close()

	_ = client.SetReadDeadline(time.Now().Add(2 * time.Second))
	if _, err := client.Read(make([]byte, 1)); err == nil || errors.Is(err, os.ErrDeadlineExceeded) {
		t.Fatalf("guest-local peer was not dropped: read error %v", err)
	}
	select {
	case connection := <-accepted:
		_ = connection.Close()
		t.Fatal("guest-local peer was accepted")
	case <-time.After(100 * time.Millisecond):
	}
}

// Close must wake a blocked Accept and every later Accept must report
// net.ErrClosed.
func TestListenerCloseWakesAccept(t *testing.T) {
	listener, err := listenVsock(5999)
	if err != nil {
		t.Skipf("AF_VSOCK listen unavailable here: %v", err)
	}
	accepted := make(chan error, 1)
	go func() {
		_, err := listener.Accept()
		accepted <- err
	}()
	time.Sleep(20 * time.Millisecond)
	if err := listener.Close(); err != nil {
		t.Fatalf("close: %v", err)
	}
	select {
	case err := <-accepted:
		if !errors.Is(err, net.ErrClosed) {
			t.Fatalf("blocked Accept returned %v, want net.ErrClosed", err)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("Close did not wake Accept")
	}
	if _, err := listener.Accept(); !errors.Is(err, net.ErrClosed) {
		t.Fatalf("Accept after Close = %v, want net.ErrClosed", err)
	}
}
