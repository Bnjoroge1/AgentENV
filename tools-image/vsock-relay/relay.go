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
	// Each relayed connection holds two of these, one per direction, for its
	// whole life. With --max-conns at 768 that is 24 MiB of guest RAM at 16 KiB
	// and 96 MiB at 64 KiB; the traffic is RPC and git, not bulk streaming, so
	// the smaller buffer is the right trade.
	copyBufferBytes = 16 * 1024
)

var relayDebug = os.Getenv("AENV_VSOCK_RELAY_DEBUG") == "1"

func debugf(format string, arguments ...any) {
	if relayDebug {
		log.Printf(format, arguments...)
	}
}

// budget bounds one traffic direction. The two directions have separate
// budgets so neither can starve the other: a guest flooding its published
// sockets must not consume the slots the control plane needs to reach envd,
// and a host-side burst of shell sessions must not lock the guest out of the
// host services.
type budget struct {
	limit int
	sem   chan struct{}
}

func newBudget(limit int) *budget {
	return &budget{limit: limit, sem: make(chan struct{}, limit)}
}

func (b *budget) acquire() bool {
	select {
	case b.sem <- struct{}{}:
		return true
	default:
		return false
	}
}

func (b *budget) release() {
	<-b.sem
}

// inUse reports how many connections currently hold a slot.
func (b *budget) inUse() int {
	return len(b.sem)
}

// server moves bytes between an accepted connection and a freshly dialled
// upstream connection, charging each connection to the budget of its
// direction. inbound serves --serve mappings (the host dials in); outbound
// serves --publish mappings (the guest dials out).
type server struct {
	idleTimeout time.Duration
	drainGrace  time.Duration
	inbound     *budget
	outbound    *budget
}

func newServer(inboundConns, outboundConns int, idleTimeout, drainGrace time.Duration) *server {
	return &server{
		idleTimeout: idleTimeout,
		drainGrace:  drainGrace,
		inbound:     newBudget(inboundConns),
		outbound:    newBudget(outboundConns),
	}
}

// serve accepts connections from listener and relays each one to an upstream
// connection created by dial. Each connection is charged to b for its whole
// life; when b is exhausted the connection is accepted and immediately closed,
// so no peer can stall the accept loop. It returns nil only when the listener
// is closed.
func (s *server) serve(listener net.Listener, b *budget, dial func() (net.Conn, error)) error {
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
		if !b.acquire() {
			debugf("shedding %s: the %d-connection budget for this direction is exhausted",
				client.RemoteAddr(), b.limit)
			_ = client.Close()
			continue
		}
		go func() {
			// The slot is held until both directions end: the opposite
			// direction keeps draining for up to drainGrace after the first
			// EOF, and Firecracker counts live device connections, not
			// logical requests.
			defer b.release()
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

// relay copies both directions independently. Firecracker never forwards a
// one-sided shutdown to the other peer, so waiting for both directions before
// closing can block forever; the first direction to end starts drainGrace,
// after which both connections are closed. The idle timeout remains a backstop
// for peers that never close either direction. The caller holds the connection
// budget slot until this returns.
func (s *server) relay(a, b net.Conn) {
	var lastActivity atomic.Int64
	lastActivity.Store(time.Now().UnixNano())
	stopWatchdog := make(chan struct{})
	if s.idleTimeout > 0 {
		go closeWhenIdle(a, b, s.idleTimeout, &lastActivity, stopWatchdog)
	}

	var wg sync.WaitGroup
	wg.Add(2)
	firstClosed := make(chan struct{})
	var first sync.Once
	finished := func() {
		wg.Done()
		first.Do(func() { close(firstClosed) })
	}
	go func() {
		defer finished()
		copyHalf(b, a, &lastActivity)
	}()
	go func() {
		defer finished()
		copyHalf(a, b, &lastActivity)
	}()

	<-firstClosed
	if s.drainGrace > 0 {
		drained := make(chan struct{})
		go func() {
			wg.Wait()
			close(drained)
		}()
		select {
		case <-drained:
		case <-time.After(s.drainGrace):
		}
	}
	_ = a.Close()
	_ = b.Close()
	wg.Wait()
	close(stopWatchdog)
}

// copyHalf forwards bytes from src to dst until the source ends. It does not
// half-close the destination: vsock shutdown is not propagated by Firecracker,
// and relay closes the whole pair on the first EOF instead.
func copyHalf(dst, src net.Conn, lastActivity *atomic.Int64) {
	buffer := make([]byte, copyBufferBytes)
	for {
		read, readErr := src.Read(buffer)
		if read > 0 {
			if _, writeErr := dst.Write(buffer[:read]); writeErr != nil {
				debugf("copy %s -> %s write ended: %v", src.RemoteAddr(), dst.RemoteAddr(), writeErr)
				return
			}
			lastActivity.Store(time.Now().UnixNano())
		}
		if readErr != nil {
			debugf("copy %s -> %s read ended: %v", src.RemoteAddr(), dst.RemoteAddr(), readErr)
			return
		}
	}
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
