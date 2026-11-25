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
	"math"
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
	defaultHostCID = 2
	// The device allows 1023 connections; stay below it so a burst of plain
	// TCP traffic on the same device still has room.
	defaultMaxConns = 768
	// Of defaultMaxConns, reserve this many for host -> guest (--serve). The
	// control plane only needs a handful of envd connections per sandbox, so a
	// quarter of the device budget is already generous, and the rest is left
	// to guest -> host traffic, which the guest itself drives.
	defaultServeMaxConns = 192
	guestPortLimit       = 1 << 30

	// exitVsockUnsupported is sysexits EX_TEMPFAIL: the probe found no
	// AF_VSOCK support. pivot-init treats any non-zero probe result as
	// unsupported and fails the boot closed.
	exitVsockUnsupported = 75
	// exitVsockRequired is sysexits EX_CONFIG: required mode was requested
	// and the kernel cannot honour it.
	exitVsockRequired = 78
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
	maxConns := flags.Int("max-conns", defaultMaxConns, "total concurrent relayed connections, both directions")
	serveMaxConns := flags.Int("serve-max-conns", defaultServeMaxConns,
		"of --max-conns, connections reserved for host->guest (--serve) mappings")
	idleTimeout := flags.Duration("idle-timeout", 0, "close connections idle for longer than this (0 disables)")
	drainGrace := flags.Duration("drain-grace", 250*time.Millisecond,
		"after either direction ends, how long the opposite direction may finish before both close")
	probeOnly := flags.Bool("probe-only", false,
		"probe AF_VSOCK and exit 0 when supported, 75 when not")
	requireVsock := flags.Bool("require-vsock", false,
		"write the failure to /dev/console and exit 78 instead of parking when AF_VSOCK is unavailable")
	if err := flags.Parse(os.Args[1:]); err != nil {
		os.Exit(2)
	}
	if *probeOnly {
		if err := probeVsock(); err != nil {
			log.Printf("AF_VSOCK is unavailable on this kernel (%v)", err)
			os.Exit(exitVsockUnsupported)
		}
		return
	}
	if *maxConns <= 0 || *maxConns > 1023 {
		log.Fatalf("--max-conns must be in 1..1023, got %d", *maxConns)
	}
	if *hostCID > math.MaxUint32 {
		log.Fatalf("--host-cid must fit in a uint32, got %d", *hostCID)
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
			// A guest without vsock access (no AF_VSOCK family, or no
			// virtio-vsock device bound) must not leave runsv in a restart
			// loop: it parks, or fails closed when vsock is required.
			unavailable(err, *requireVsock)
			return
		}
		log.Fatalf("probing AF_VSOCK: %v", err)
	}

	// Partition the device budget between the two directions that are actually
	// configured, so a deployment with only one of them keeps the whole budget.
	if len(serveList) > 0 && len(publishList) > 0 &&
		(*serveMaxConns <= 0 || *serveMaxConns >= *maxConns) {
		log.Fatalf("--serve-max-conns must be in 1..%d (below --max-conns), got %d",
			*maxConns, *serveMaxConns)
	}
	inboundConns, outboundConns := splitBudgets(
		*maxConns, *serveMaxConns, len(serveList) > 0, len(publishList) > 0)

	server := newServer(inboundConns, outboundConns, *idleTimeout, *drainGrace)
	listeners, err := start(serveList, publishList, uint32(*hostCID), server)
	if err != nil {
		closeAll(listeners)
		if isUnsupported(err) {
			unavailable(err, *requireVsock)
			return
		}
		log.Fatalf("startup: %v", err)
	}
	log.Printf("ready: %d serve, %d publish mappings, conns=%d (serve %d / publish %d), idle-timeout=%s drain-grace=%s",
		len(serveList), len(publishList), inboundConns+outboundConns,
		inboundConns, outboundConns, *idleTimeout, *drainGrace)

	waitForSignal()
	log.Printf("shutting down")
	closeAll(listeners)
}

// splitBudgets partitions the device connection budget between the two traffic
// directions. A deployment that configures only one direction keeps the whole
// budget rather than leaving the other half unusable.
func splitBudgets(maxConns, serveMaxConns int, hasServes, hasPublishes bool) (inbound, outbound int) {
	switch {
	case !hasServes:
		return 0, maxConns
	case !hasPublishes:
		return maxConns, 0
	default:
		return serveMaxConns, maxConns - serveMaxConns
	}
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
			if err := server.serve(listener, server.inbound, func() (net.Conn, error) {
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
			if err := server.serve(listener, server.outbound, func() (net.Conn, error) {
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

// unavailable handles a kernel without AF_VSOCK. Optional mode logs once and
// parks so runsv does not restart-loop. Required mode fails closed: the same
// line goes to stderr and /dev/console (pivot-init captures stderr to a log
// file, so the console is what makes the failure visible), and the process
// exits 78.
func unavailable(err error, requireVsock bool) {
	message := fmt.Sprintf("AF_VSOCK is unavailable on this kernel (%v)", err)
	if !requireVsock {
		log.Printf("%s; parking", message)
		waitForSignal()
		return
	}
	log.Printf("%s; failing closed", message)
	if console, openErr := os.OpenFile("/dev/console", os.O_WRONLY, 0); openErr == nil {
		_, _ = fmt.Fprintf(console, "aenv-vsock-relay: %s; failing closed\n", message)
		_ = console.Close()
	}
	os.Exit(exitVsockRequired)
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
	seen := make(map[string]uint32, len(values))
	for _, value := range values {
		path, portText, ok := strings.Cut(value, "=")
		if !ok || path == "" {
			return nil, fmt.Errorf("--publish %q: want <unix-path>=<vsock-port>", value)
		}
		if !filepath.IsAbs(path) {
			return nil, fmt.Errorf("--publish %q: Unix socket path must be absolute", value)
		}
		// Two listeners on one path would make the second bind unlink the
		// first listener's socket, leaving a socket that accepts on one
		// listener while another goroutine owns the path. Reject any pair that
		// names the same path after cleaning.
		path = filepath.Clean(path)
		if previousPort, duplicate := seen[path]; duplicate {
			return nil, fmt.Errorf(
				"--publish %q: duplicate Unix socket path %q (already published to vsock port %d)",
				value, path, previousPort,
			)
		}
		port, err := parsePort(portText)
		if err != nil {
			return nil, fmt.Errorf("--publish %q: %w", value, err)
		}
		seen[path] = port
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
