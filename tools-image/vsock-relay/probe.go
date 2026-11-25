package main

import (
	"errors"
	"fmt"
	"os"
)

// errNoVsockDevice means AF_VSOCK exists but this guest has no device the relay
// could use, so every dial would fail with ENODEV.
var errNoVsockDevice = errors.New("no virtio-vsock device")

// virtioVsockDriverDir holds one symlink per device bound to the virtio-vsock
// driver; the driver's own attributes (bind, unbind, uevent, module) are
// regular files.
const virtioVsockDriverDir = "/sys/bus/virtio/drivers/virtio_vsock"

// probeVsockDevice reports errNoVsockDevice only when the driver directory is
// readable and has no bound device. A missing directory means the guest uses a
// transport this check cannot judge (Hyper-V, loopback only), so it stays
// silent rather than parking a working relay.
func probeVsockDevice(driverDir string) error {
	entries, err := os.ReadDir(driverDir)
	if err != nil {
		return nil
	}
	for _, entry := range entries {
		if entry.Type()&os.ModeSymlink != 0 {
			return nil
		}
	}
	return fmt.Errorf("%w: nothing bound to %s", errNoVsockDevice, driverDir)
}
