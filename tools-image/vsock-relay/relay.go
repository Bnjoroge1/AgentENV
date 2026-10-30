package main

import (
	"errors"
	"fmt"
	"log"
	"net"
	"os"
	"path/filepath"
	"sync"
	"sync/atomic"
	"time"
)

const (
	upstreamDialTimeout = 5 * time.Second
	// Firecracker's virtio-vsock packet limit is 64 KiB; matching it keeps the
	// relay to one syscall pair per device packet.
	copyBufferBytes = 64 * 1024
)

var relayDebug = os.Getenv("AENV_VSOCK_RELAY_DEBUG") == "1"

func debugf(format string, arguments ...any) {
	if relayDebug {
		log.Printf(format, arguments...)
	}
}

// server owns the relay's connection budget and moves bytes between an
// accepted guest-side connection and a freshly dialled upstream connection.
type server struct {
	maxConns    int
	idleTimeout time.Duration
	sem         chan struct{}
}

func newServer(maxConns int, idleTimeout time.Duration) *server {
	return &server{
		maxConns:    maxConns,
		idleTimeout: idleTimeout,
		sem:         make(chan struct{}, maxConns),
	}
}

func (s *server) acquire() bool {
	select {
	case s.sem <- struct{}{}:
		return true
	default:
		return false
	}
}

func (s *server) release() {
	<-s.sem
}

// serve accepts connections from listener and relays each one to an upstream
// connection created by dial. Connections beyond maxConns are accepted and
// immediately closed: the guest must never be able to stall the accept loop.
// It returns nil only when the listener is closed.
func (s *server) serve(listener net.Listener, dial func() (net.Conn, error)) error {
	for {
		client, err := listener.Accept()
		if err != nil {
			if errors.Is(err, net.ErrClosed) {
				return nil
			}
			var netErr net.Error
			if errors.As(err, &netErr) && netErr.Timeout() {
				continue
			}
			return err
		}
		debugf("accepted %s", client.RemoteAddr())
		if !s.acquire() {
			_ = client.Close()
			continue
		}
		go func() {
			defer s.release()
			upstream, err := dial()
			if err != nil {
				debugf("upstream dial for %s failed: %v", client.RemoteAddr(), err)
				_ = client.Close()
				return
			}
			s.relay(client, upstream)
		}()
	}
}

// relay copies both directions independently and propagates half-closes. The
// connection pair lives until both directions end or the idle timeout fires.
func (s *server) relay(a, b net.Conn) {
	defer a.Close()
	defer b.Close()

	var lastActivity atomic.Int64
	lastActivity.Store(time.Now().UnixNano())
	done := make(chan struct{})
	if s.idleTimeout > 0 {
		go closeWhenIdle(a, b, s.idleTimeout, &lastActivity, done)
	}

	var wg sync.WaitGroup
	wg.Add(2)
	go func() {
		defer wg.Done()
		copyHalf(b, a, &lastActivity)
	}()
	go func() {
		defer wg.Done()
		copyHalf(a, b, &lastActivity)
	}()
	wg.Wait()
	close(done)
}

// copyHalf forwards bytes from src to dst. When src reaches EOF (or fails),
// dst's write side is shut down so protocols that depend on EOF (HTTP bodies,
// git packfiles, shells) terminate instead of hanging.
func copyHalf(dst, src net.Conn, lastActivity *atomic.Int64) {
	buffer := make([]byte, copyBufferBytes)
	for {
		read, readErr := src.Read(buffer)
		if read > 0 {
			if _, writeErr := dst.Write(buffer[:read]); writeErr != nil {
				debugf("copy %s -> %s write ended: %v", src.RemoteAddr(), dst.RemoteAddr(), writeErr)
				break
			}
			lastActivity.Store(time.Now().UnixNano())
		}
		if readErr != nil {
			debugf("copy %s -> %s read ended: %v", src.RemoteAddr(), dst.RemoteAddr(), readErr)
			break
		}
	}
	debugf("copy %s -> %s half-closing destination", src.RemoteAddr(), dst.RemoteAddr())
	if closeWriter, ok := dst.(interface{ CloseWrite() error }); ok {
		_ = closeWriter.CloseWrite()
		return
	}
	_ = dst.Close()
}

func closeWhenIdle(a, b net.Conn, idle time.Duration, lastActivity *atomic.Int64, done <-chan struct{}) {
	interval := idle / 4
	if interval < 50*time.Millisecond {
		interval = 50 * time.Millisecond
	}
	if interval > time.Second {
		interval = time.Second
	}
	ticker := time.NewTicker(interval)
	defer ticker.Stop()
	for {
		select {
		case <-done:
			return
		case <-ticker.C:
			idleFor := time.Since(time.Unix(0, lastActivity.Load()))
			if idleFor >= idle {
				// Closing both ends wakes the two copy loops.
				_ = a.Close()
				_ = b.Close()
				return
			}
		}
	}
}

// listenUnix creates a guest Unix socket for a published host service.
//
// The socket is world-writable (0666) on purpose: the guest may run several
// unrelated uids and the relay does not know them. Guest users are not a
// security boundary - every connection terminates in the host-side broker,
// which authenticates and authorizes the request.
func listenUnix(path string) (net.Listener, error) {
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		return nil, err
	}
	info, err := os.Lstat(path)
	switch {
	case err == nil:
		if info.Mode()&os.ModeSocket == 0 {
			return nil, fmt.Errorf("refusing to replace non-socket %s", path)
		}
		if err := os.Remove(path); err != nil {
			return nil, err
		}
	case errors.Is(err, os.ErrNotExist):
	default:
		return nil, err
	}
	listener, err := net.Listen("unix", path)
	if err != nil {
		return nil, err
	}
	if err := os.Chmod(path, 0o666); err != nil {
		_ = listener.Close()
		return nil, err
	}
	return listener, nil
}
