FROM ubuntu:24.04
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      ca-certificates curl e2fsprogs python3 iproute2 iptables jq sudo umoci zstd \
      cryptsetup-bin lvm2 util-linux procps nftables kmod netbase \
    && apt-get clean && rm -rf /var/lib/apt/lists/*
# The harness runs with --network none; it starts its own loopback OCI
# registry, API server, and Firecracker guests inside this container.
