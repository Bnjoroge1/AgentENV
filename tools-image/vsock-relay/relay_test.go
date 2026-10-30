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

func TestRelayPropagatesHalfCloseBothWays(t *testing.T) {
	client, relayClient := tcpPair(t)
	relayUpstream, upstream := tcpPair(t)

	relayed := newServer(4, 0)
	done := make(chan struct{})
	go func() {
		relayed.relay(relayClient, relayUpstream)
		close(done)
	}()

	if _, err := client.Write([]byte("hello")); err != nil {
		t.Fatalf("client write: %v", err)
	}
	closeWrite(t, client)

	request, err := io.ReadAll(upstream)
	if err != nil {
		t.Fatalf("upstream read: %v", err)
	}
	if string(request) != "hello" {
		t.Fatalf("upstream got %q", request)
	}

	if _, err := upstream.Write([]byte("world")); err != nil {
		t.Fatalf("upstream write: %v", err)
	}
	closeWrite(t, upstream)

	response, err := io.ReadAll(client)
	if err != nil {
		t.Fatalf("client read: %v", err)
	}
	if string(response) != "world" {
		t.Fatalf("client got %q", response)
	}

	select {
	case <-done:
	case <-time.After(5 * time.Second):
		t.Fatal("relay did not finish after both half-closes")
	}
}

func TestServeShedsConnectionsBeyondCap(t *testing.T) {
	relayed := newServer(1, 0)
	upstreams := make(chan net.Conn, 4)
	var dials atomic.Int32
	dial := func() (net.Conn, error) {
		dials.Add(1)
		relaySide, peer := net.Pipe()
		upstreams <- peer
		return relaySide, nil
	}

	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("listen: %v", err)
	}
	defer listener.Close()
	go relayed.serve(listener, dial)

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
	relayed := newServer(2, 100*time.Millisecond)
	upstreams := make(chan net.Conn, 1)
	dial := func() (net.Conn, error) {
		relaySide, peer := net.Pipe()
		upstreams <- peer
		return relaySide, nil
	}

	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("listen: %v", err)
	}
	defer listener.Close()
	go relayed.serve(listener, dial)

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
