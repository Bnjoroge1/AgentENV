package main

import (
	"errors"
	"os"
	"path/filepath"
	"testing"
)

// A guest with no virtio-vsock device must park instead of publishing sockets
// that fail on first use; a driver directory that cannot be read (some other
// transport) must not park a working relay.
func TestProbeVsockDeviceRequiresABoundDevice(t *testing.T) {
	dir := t.TempDir()
	for _, name := range []string{"bind", "unbind", "uevent"} {
		if err := os.WriteFile(filepath.Join(dir, name), []byte("x"), 0o600); err != nil {
			t.Fatalf("write %s: %v", name, err)
		}
	}
	if err := probeVsockDevice(dir); !errors.Is(err, errNoVsockDevice) {
		t.Fatalf("probeVsockDevice with no device = %v, want errNoVsockDevice", err)
	}

	if err := os.Symlink("/devices/pci0000:00/0000:00:05.0", filepath.Join(dir, "0000:00:05.0")); err != nil {
		t.Fatalf("symlink: %v", err)
	}
	if err := probeVsockDevice(dir); err != nil {
		t.Fatalf("probeVsockDevice with a bound device = %v, want nil", err)
	}

	// A transport this check cannot judge must not park the relay.
	if err := probeVsockDevice(filepath.Join(dir, "missing")); err != nil {
		t.Fatalf("probeVsockDevice without a driver directory = %v, want nil", err)
	}
}
