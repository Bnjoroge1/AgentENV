package main

import (
	"errors"
	"io"
	"net"
	"os"
	"path/filepath"
	"sync/atomic"
	"testing"
	"time"
)

func tcpPair(t *testing.T) (net.Conn, net.Conn) {
	t.Helper()
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("listen: %v", err)
	}
	defer listener.Close()

	accepted := make(chan net.Conn, 1)
	acceptErr := make(chan error, 1)
	go func() {
		connection, err := listener.Accept()
		if err != nil {
			acceptErr <- err
			return
		}
		accepted <- connection
	}()

	dialer := net.Dialer{Timeout: 2 * time.Second}
	client, err := dialer.Dial("tcp", listener.Addr().String())
	if err != nil {
		t.Fatalf("dial: %v", err)
	}
	select {
	case server := <-accepted:
		return client, server
	case err := <-acceptErr:
		t.Fatalf("accept: %v", err)
	}
	return nil, nil
}

func closeWrite(t *testing.T, connection net.Conn) {
	t.Helper()
	tcp, ok := connection.(*net.TCPConn)
	if !ok {
		t.Fatalf("expected *net.TCPConn, got %T", connection)
	}
	if err := tcp.CloseWrite(); err != nil {
		t.Fatalf("CloseWrite: %v", err)
	}
}

func eventually(t *testing.T, condition func() bool, timeout time.Duration) {
	t.Helper()
	deadline := time.Now().Add(timeout)
	for time.Now().Before(deadline) {
		if condition() {
			return
		}
		time.Sleep(5 * time.Millisecond)
	}
	t.Fatal("condition not reached in time")
}

// The first direction to end must free the connection budget immediately even
// when the opposite direction never ends (Firecracker never signals it), and
// the pair must be closed once the drain grace expires.
func TestRelayFreesSlotOnFirstEOFAndClosesAfterGrace(t *testing.T) {
	client, relayClient := tcpPair(t)
	relayUpstream, upstream := tcpPair(t)
	defer upstream.Close()

	relayed := newServer(1, 0, 200*time.Millisecond)
	released := make(chan time.Time, 1)
	started := time.Now()
	go relayed.relay(relayClient, relayUpstream, func() { released <- time.Now() })

	client.Close()
	select {
	case at := <-released:
		if elapsed := at.Sub(started); elapsed > 150*time.Millisecond {
			t.Fatalf("slot released after %s, want promptly on first EOF", elapsed)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("slot was never released")
	}

	// The upstream stayed open, so only the grace can close it.
	if err := upstream.SetReadDeadline(time.Now().Add(2 * time.Second)); err != nil {
		t.Fatalf("deadline: %v", err)
	}
	if _, err := upstream.Read(make([]byte, 1)); err == nil {
		t.Fatal("upstream still open after the drain grace")
	}
}

// While one direction has ended, the opposite direction still gets the grace to
// finish (e.g. a response written just before the peer half-closes).
func TestRelayDrainsOppositeDirectionDuringGrace(t *testing.T) {
	client, relayClient := tcpPair(t)
	relayUpstream, upstream := tcpPair(t)

	relayed := newServer(4, 0, 2*time.Second)
	done := make(chan struct{})
	go func() {
		relayed.relay(relayClient, relayUpstream, func() {})
		close(done)
	}()

	if _, err := client.Write([]byte("hello")); err != nil {
		t.Fatalf("client write: %v", err)
	}
	closeWrite(t, client)

	request := make([]byte, 5)
	if _, err := io.ReadFull(upstream, request); err != nil {
		t.Fatalf("upstream read: %v", err)
	}
	if string(request) != "hello" {
		t.Fatalf("upstream got %q", request)
	}

	if _, err := upstream.Write([]byte("world")); err != nil {
		t.Fatalf("upstream write: %v", err)
	}
	closeWrite(t, upstream)

	response := make([]byte, 5)
	if _, err := io.ReadFull(client, response); err != nil {
		t.Fatalf("client read: %v", err)
	}
	if string(response) != "world" {
		t.Fatalf("client got %q", response)
	}

	select {
	case <-done:
	case <-time.After(2 * time.Second):
		t.Fatal("relay did not finish after both directions ended")
	}
}

func testServeListener(t *testing.T, relayed *server, dial func() (net.Conn, error)) net.Listener {
	t.Helper()
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("listen: %v", err)
	}
	go func() { _ = relayed.serve(listener, dial) }()
	return listener
}

// max-conns=2 and three sequential clients that fully close must all be
// admitted: each closed client frees its slot on first EOF.
func TestServeReusesSlotsForSequentialClosedClients(t *testing.T) {
	relayed := newServer(2, 0, 100*time.Millisecond)
	var dials atomic.Int32
	dial := func() (net.Conn, error) {
		dials.Add(1)
		relaySide, peer := net.Pipe()
		// Drain the upstream so the relay never blocks writing the client's
		// byte before it observes the client's EOF.
		go func() {
			_, _ = io.Copy(io.Discard, peer)
			_ = peer.Close()
		}()
		return relaySide, nil
	}
	listener := testServeListener(t, relayed, dial)
	defer listener.Close()

	for index := 1; index <= 3; index++ {
		connection, err := net.Dial("tcp", listener.Addr().String())
		if err != nil {
			t.Fatalf("dial %d: %v", index, err)
		}
		if _, err := connection.Write([]byte("x")); err != nil {
			t.Fatalf("write %d: %v", index, err)
		}
		_ = connection.Close()
		eventually(t, func() bool {
			return int(dials.Load()) >= index && len(relayed.sem) == 0
		}, 2*time.Second)
	}
	if got := dials.Load(); got != 3 {
		t.Fatalf("upstream dials = %d, want 3 (a slot leaked)", got)
	}
}

// C=2 concurrent, one closes, C+1 is admitted without waiting for the grace.
func TestServeAdmitsNextClientAfterOneConcurrentClose(t *testing.T) {
	relayed := newServer(2, 0, 1*time.Second)
	var dials atomic.Int32
	dial := func() (net.Conn, error) {
		dials.Add(1)
		relaySide, peer := net.Pipe()
		go func() {
			_, _ = io.Copy(io.Discard, peer)
			_ = peer.Close()
		}()
		return relaySide, nil
	}
	listener := testServeListener(t, relayed, dial)
	defer listener.Close()

	first, err := net.Dial("tcp", listener.Addr().String())
	if err != nil {
		t.Fatalf("dial first: %v", err)
	}
	second, err := net.Dial("tcp", listener.Addr().String())
	if err != nil {
		t.Fatalf("dial second: %v", err)
	}
	eventually(t, func() bool { return dials.Load() == 2 }, 2*time.Second)
	first.Close()

	// Wait only for the slot to be freed; the grace for the first pair is 1s.
	eventually(t, func() bool { return len(relayed.sem) == 1 }, 2*time.Second)
	third, err := net.Dial("tcp", listener.Addr().String())
	if err != nil {
		t.Fatalf("dial third: %v", err)
	}
	defer third.Close()
	eventually(t, func() bool { return dials.Load() == 3 }, 2*time.Second)
	second.Close()
}

func TestServeShedsConnectionsBeyondCap(t *testing.T) {
	relayed := newServer(1, 0, 0)
	upstreams := make(chan net.Conn, 4)
	var dials atomic.Int32
	dial := func() (net.Conn, error) {
		dials.Add(1)
		relaySide, peer := net.Pipe()
		upstreams <- peer
		return relaySide, nil
	}

	listener := testServeListener(t, relayed, dial)
	defer listener.Close()

	first, err := net.Dial("tcp", listener.Addr().String())
	if err != nil {
		t.Fatalf("dial first: %v", err)
	}
	defer first.Close()
	var peer net.Conn
	select {
	case peer = <-upstreams:
	case <-time.After(2 * time.Second):
		t.Fatal("first connection was not relayed")
	}
	defer peer.Close()

	second, err := net.Dial("tcp", listener.Addr().String())
	if err != nil {
		t.Fatalf("dial second: %v", err)
	}
	defer second.Close()
	_ = second.SetReadDeadline(time.Now().Add(2 * time.Second))
	if _, err := second.Read(make([]byte, 1)); err == nil {
		t.Fatal("second connection should have been closed")
	} else if errors.Is(err, os.ErrDeadlineExceeded) {
		t.Fatalf("second connection was not shed promptly: %v", err)
	}
	if got := dials.Load(); got != 1 {
		t.Fatalf("upstream dials = %d, want 1", got)
	}
}

func TestIdleTimeoutClosesConnections(t *testing.T) {
	relayed := newServer(2, 100*time.Millisecond, 0)
	upstreams := make(chan net.Conn, 1)
	dial := func() (net.Conn, error) {
		relaySide, peer := net.Pipe()
		upstreams <- peer
		return relaySide, nil
	}

	listener := testServeListener(t, relayed, dial)
	defer listener.Close()

	client, err := net.Dial("tcp", listener.Addr().String())
	if err != nil {
		t.Fatalf("dial: %v", err)
	}
	defer client.Close()
	var peer net.Conn
	select {
	case peer = <-upstreams:
	case <-time.After(2 * time.Second):
		t.Fatal("connection was not relayed")
	}
	defer peer.Close()

	_ = client.SetReadDeadline(time.Now().Add(2 * time.Second))
	if _, err := client.Read(make([]byte, 1)); err == nil {
		t.Fatal("idle connection should have been closed")
	} else if errors.Is(err, os.ErrDeadlineExceeded) {
		t.Fatalf("idle connection was not closed: %v", err)
	}

	_ = peer.SetReadDeadline(time.Now().Add(2 * time.Second))
	if _, err := peer.Read(make([]byte, 1)); err == nil {
		t.Fatal("upstream side should have been closed")
	} else if errors.Is(err, os.ErrDeadlineExceeded) {
		t.Fatalf("upstream side was not closed: %v", err)
	}
}

func TestListenUnixPublishesWorldWritableSocket(t *testing.T) {
	directory := t.TempDir()
	path := filepath.Join(directory, "host", "services.sock")
	listener, err := listenUnix(path)
	if err != nil {
		t.Fatalf("listenUnix: %v", err)
	}
	defer listener.Close()

	info, err := os.Lstat(path)
	if err != nil {
		t.Fatalf("lstat: %v", err)
	}
	if info.Mode()&os.ModeSocket == 0 {
		t.Fatalf("published path is not a socket: %v", info.Mode())
	}
	if got := info.Mode().Perm(); got != 0o666 {
		t.Fatalf("socket mode = %o, want 666", got)
	}

	plain := filepath.Join(directory, "plain")
	if err := os.WriteFile(plain, []byte("keep"), 0o600); err != nil {
		t.Fatalf("write plain file: %v", err)
	}
	if _, err := listenUnix(plain); err == nil {
		t.Fatal("listenUnix must refuse to replace a non-socket")
	}
	if data, err := os.ReadFile(plain); err != nil || string(data) != "keep" {
		t.Fatalf("non-socket was modified: %q, %v", data, err)
	}
}
