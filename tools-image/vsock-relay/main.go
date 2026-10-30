// Command aenv-vsock-relay bridges the guest side of Firecracker's
// virtio-vsock device to guest-local endpoints.
//
// Firecracker gives the guest one vsock device with a fixed CID. The relay
// opens ordinary AF_VSOCK sockets on that device and moves bytes to and from
// the guest's loopback:
//
//   - --serve <vsock-port>:<host:port> exposes a guest AF_VSOCK listener that
//     forwards each accepted connection to a guest TCP endpoint (host -> guest
//     traffic, used for envd and the shell/SSH relay).
//   - --publish <unix-path>=<vsock-port> exposes a guest Unix socket that
//     forwards each accepted connection to the host at --host-cid (guest ->
//     host traffic, used for the git mirror, cache proxy, and host services).
//
// Each connection gets its own upstream dial; nothing is multiplexed and no
// upstream stream is kept between requests. The host-side broker, not this
// relay, is the security boundary.
package main

import (
	"flag"
	"fmt"
	"log"
	"net"
	"os"
	"os/signal"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
	"time"
)

const (
	defaultHostCID  = 2
	defaultMaxConns = 768
	guestPortLimit  = 1 << 30
)

type repeatedFlag []string

func (r *repeatedFlag) String() string { return strings.Join(*r, ",") }

func (r *repeatedFlag) Set(value string) error {
	*r = append(*r, value)
	return nil
}

type serveSpec struct {
	vsockPort uint32
	target    string
}

type publishSpec struct {
	path string
	port uint32
}

func main() {
	log.SetFlags(log.LstdFlags | log.Lmicroseconds)
	log.SetPrefix("aenv-vsock-relay: ")

	var serves repeatedFlag
	var publishes repeatedFlag
	flags := flag.NewFlagSet("aenv-vsock-relay", flag.ExitOnError)
	flags.Var(&serves, "serve", "guest AF_VSOCK port to guest TCP target (<vsock-port>:<host:port>, repeatable)")
	flags.Var(&publishes, "publish", "guest Unix socket to host vsock (<unix-path>=<vsock-port>, repeatable)")
	hostCID := flags.Uint("host-cid", defaultHostCID, "host CID for published sockets")
	maxConns := flags.Int("max-conns", defaultMaxConns, "maximum concurrent relayed connections")
	idleTimeout := flags.Duration("idle-timeout", 0, "close connections idle for longer than this (0 disables)")
	drainGrace := flags.Duration("drain-grace", 250*time.Millisecond,
		"after either direction ends, how long the opposite direction may finish before both close")
	if err := flags.Parse(os.Args[1:]); err != nil {
		os.Exit(2)
	}
	if *maxConns <= 0 || *maxConns > 1023 {
		log.Fatalf("--max-conns must be in 1..1023, got %d", *maxConns)
	}
	if *idleTimeout < 0 {
		log.Fatalf("--idle-timeout must not be negative, got %s", *idleTimeout)
	}
	if *drainGrace < 0 {
		log.Fatalf("--drain-grace must not be negative, got %s", *drainGrace)
	}

	serveList, err := parseServes(serves)
	if err != nil {
		log.Fatalf("%v", err)
	}
	publishList, err := parsePublishes(publishes)
	if err != nil {
		log.Fatalf("%v", err)
	}
	if len(serveList) == 0 && len(publishList) == 0 {
		log.Printf("no --serve or --publish mappings; parking")
		waitForSignal()
		return
	}

	if err := probeVsock(); err != nil {
		if isUnsupported(err) {
			// A guest kernel without AF_VSOCK must not leave runsv in a
			// restart loop: log once and stay parked until termination.
			log.Printf("AF_VSOCK is unavailable on this kernel (%v); parking", err)
			waitForSignal()
			return
		}
		log.Fatalf("probing AF_VSOCK: %v", err)
	}

	server := newServer(*maxConns, *idleTimeout, *drainGrace)
	listeners, err := start(serveList, publishList, uint32(*hostCID), server)
	if err != nil {
		closeAll(listeners)
		if isUnsupported(err) {
			log.Printf("AF_VSOCK is unavailable on this kernel (%v); parking", err)
			waitForSignal()
			return
		}
		log.Fatalf("startup: %v", err)
	}
	log.Printf("ready: %d serve, %d publish mappings, max-conns=%d idle-timeout=%s drain-grace=%s",
		len(serveList), len(publishList), *maxConns, *idleTimeout, *drainGrace)

	waitForSignal()
	log.Printf("shutting down")
	closeAll(listeners)
}

// start opens every listener and starts its accept loop. A partial failure
// returns the listeners opened so far so the caller can close them.
func start(
	serves []serveSpec,
	publishes []publishSpec,
	hostCID uint32,
	server *server,
) ([]net.Listener, error) {
	var listeners []net.Listener
	for _, spec := range serves {
		// The closure captures the per-iteration value (Go 1.22+).
		target := spec.target
		listener, err := listenVsock(spec.vsockPort)
		if err != nil {
			return listeners, fmt.Errorf("serve %d: %w", spec.vsockPort, err)
		}
		listeners = append(listeners, listener)
		go func() {
			if err := server.serve(listener, func() (net.Conn, error) {
				return net.DialTimeout("tcp", target, upstreamDialTimeout)
			}); err != nil {
				// runsv supervises this process; exiting makes a broken
				// listener a visible restart instead of a silent outage.
				log.Fatalf("serve %d accept loop failed: %v", spec.vsockPort, err)
			}
		}()
	}
	for _, spec := range publishes {
		port := spec.port
		listener, err := listenUnix(spec.path)
		if err != nil {
			return listeners, fmt.Errorf("publish %s: %w", spec.path, err)
		}
		listeners = append(listeners, listener)
		go func() {
			if err := server.serve(listener, func() (net.Conn, error) {
				return dialVsock(hostCID, port)
			}); err != nil {
				log.Fatalf("publish %s accept loop failed: %v", spec.path, err)
			}
		}()
	}
	return listeners, nil
}

func closeAll(listeners []net.Listener) {
	for _, listener := range listeners {
		_ = listener.Close()
	}
}

func waitForSignal() {
	signals := make(chan os.Signal, 1)
	signal.Notify(signals, syscall.SIGTERM, syscall.SIGINT)
	<-signals
}

func parseServes(values []string) ([]serveSpec, error) {
	specs := make([]serveSpec, 0, len(values))
	for _, value := range values {
		portText, target, ok := strings.Cut(value, ":")
		if !ok || target == "" {
			return nil, fmt.Errorf("--serve %q: want <vsock-port>:<host:port>", value)
		}
		port, err := parsePort(portText)
		if err != nil {
			return nil, fmt.Errorf("--serve %q: %w", value, err)
		}
		if _, _, err := net.SplitHostPort(target); err != nil {
			return nil, fmt.Errorf("--serve %q: upstream target: %w", value, err)
		}
		specs = append(specs, serveSpec{vsockPort: port, target: target})
	}
	return specs, nil
}

func parsePublishes(values []string) ([]publishSpec, error) {
	specs := make([]publishSpec, 0, len(values))
	for _, value := range values {
		path, portText, ok := strings.Cut(value, "=")
		if !ok || path == "" {
			return nil, fmt.Errorf("--publish %q: want <unix-path>=<vsock-port>", value)
		}
		if !filepath.IsAbs(path) {
			return nil, fmt.Errorf("--publish %q: Unix socket path must be absolute", value)
		}
		port, err := parsePort(portText)
		if err != nil {
			return nil, fmt.Errorf("--publish %q: %w", value, err)
		}
		specs = append(specs, publishSpec{path: path, port: port})
	}
	return specs, nil
}

func parsePort(text string) (uint32, error) {
	value, err := strconv.ParseUint(text, 10, 32)
	if err != nil {
		return 0, fmt.Errorf("vsock port %q is not a uint32", text)
	}
	if value == 0 || value >= guestPortLimit {
		return 0, fmt.Errorf("vsock port %d is outside the usable range 1..%d", value, guestPortLimit)
	}
	return uint32(value), nil
}
