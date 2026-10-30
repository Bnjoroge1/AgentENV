SHELL := /usr/bin/env bash
.SHELLFLAGS := -eu -o pipefail -c
.DEFAULT_GOAL := build

TOOLS_VERSION ?= 0.1.1
ENVD_REF ?= 2026.17
ENVD_UPSTREAM_REPO ?= https://github.com/e2b-dev/infra.git
HOST_MACHINE := $(shell uname -m)
ifeq ($(HOST_MACHINE),x86_64)
DEFAULT_ARCH := amd64
else ifeq ($(HOST_MACHINE),amd64)
DEFAULT_ARCH := amd64
else ifeq ($(HOST_MACHINE),aarch64)
DEFAULT_ARCH := arm64
else ifeq ($(HOST_MACHINE),arm64)
DEFAULT_ARCH := arm64
else
DEFAULT_ARCH := amd64
endif
ARCH ?= $(DEFAULT_ARCH)
ifeq ($(filter $(ARCH),amd64 arm64),)
$(error unsupported ARCH '$(ARCH)' (expected amd64 or arm64))
endif
PLATFORM := linux/$(ARCH)
PUBLISH_PLATFORMS ?= linux/amd64,linux/arm64
IMAGE ?= agentenv-tools:$(TOOLS_VERSION)
DOCKER ?= docker
# Must match the Dockerfile's default GO_VERSION (relay and envd stages).
RELAY_GO_IMAGE ?= golang:1.25.9-bookworm

.PHONY: build publish push check-buildx check-tools-version check-publish-image relay-test build-docker

check-buildx:
	@"$(DOCKER)" buildx version >/dev/null 2>&1 || { \
		echo "docker buildx is required to build the tools image." >&2; \
		echo "Install Docker Buildx or use a Docker version that includes it." >&2; \
		exit 1; \
	}

check-tools-version:
	@[[ "$(TOOLS_VERSION)" =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-((0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*)(\.(0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*))*))?$$ ]] || { \
		echo "TOOLS_VERSION must be SemVer without build metadata (for example 1.2.3 or 1.2.3-custom.1), got '$(TOOLS_VERSION)'." >&2; \
		exit 1; \
	}

# Registry-side immutable tags provide enforcement; the inspect below is only a preflight.
check-publish-image:
	@case "$(IMAGE)" in \
		*/*) ;; \
		*) \
			echo "IMAGE must include a registry/repository for publish, got '$(IMAGE)'." >&2; \
			echo "Example: make publish IMAGE=ghcr.io/kvcache-ai/agentenv-tools:$(TOOLS_VERSION)" >&2; \
			exit 1; \
		;; \
	esac
	@case "$(IMAGE)" in \
		*:$(TOOLS_VERSION)) ;; \
		*) \
			echo "IMAGE tag must match TOOLS_VERSION $(TOOLS_VERSION), got '$(IMAGE)'." >&2; \
			exit 1; \
		;; \
	esac
	@! "$(DOCKER)" buildx imagetools inspect "$(IMAGE)" >/dev/null 2>&1 || { \
		echo "Refusing to overwrite published tools drive $(IMAGE). Bump TOOLS_VERSION." >&2; \
		exit 1; \
	}

build: check-buildx check-tools-version
	"$(DOCKER)" buildx build \
		--platform "$(PLATFORM)" \
		--target artifact \
		--build-arg "TOOLS_VERSION=$(TOOLS_VERSION)" \
		--build-arg "ENVD_REF=$(ENVD_REF)" \
		--build-arg "ENVD_UPSTREAM_REPO=$(ENVD_UPSTREAM_REPO)" \
		-t "$(IMAGE)" \
		--load \
		.
publish: check-buildx check-tools-version check-publish-image
	"$(DOCKER)" buildx build \
		--platform "$(PUBLISH_PLATFORMS)" \
		--target artifact \
		--build-arg "TOOLS_VERSION=$(TOOLS_VERSION)" \
		--build-arg "ENVD_REF=$(ENVD_REF)" \
		--build-arg "ENVD_UPSTREAM_REPO=$(ENVD_UPSTREAM_REPO)" \
		-t "$(IMAGE)" \
		--push \
		.

# Run the relay's Go unit tests in the same toolchain image used to build it.
relay-test:
	"$(DOCKER)" run --rm \
		--user "$$(id -u):$$(id -g)" \
		-e HOME=/tmp \
		-e GOCACHE=/tmp/gocache \
		-v "$(CURDIR)/vsock-relay":/src \
		-w /src \
		"$(RELAY_GO_IMAGE)" \
		sh -c 'go vet ./... && go test ./...'

# Build the drive without Buildx. Classic `docker build` cannot export a local
# directory, so build the artifact stage and copy /tools.ext4 out of it.
build-docker: check-tools-version
	mkdir -p "$(OUTPUT_DIR)"
	DOCKER_BUILDKIT=1 "$(DOCKER)" build \
		--platform "$(PLATFORM)" \
		--target artifact \
		--build-arg "TOOLS_VERSION=$(TOOLS_VERSION)" \
		--build-arg "ENVD_REF=$(ENVD_REF)" \
		--build-arg "ENVD_UPSTREAM_REPO=$(ENVD_UPSTREAM_REPO)" \
		-t "$(IMAGE)-artifact" \
		.
	@cid="$$($(DOCKER) create "$(IMAGE)-artifact")"; \
	trap '$(DOCKER) rm -f "$$cid" >/dev/null 2>&1 || true' EXIT; \
	$(DOCKER) cp "$$cid:/tools.ext4" "$(OUTPUT_PATH)"; \
	$(DOCKER) rm -f "$$cid" >/dev/null
	@echo "Wrote $(OUTPUT_PATH)"
push:
	@echo "'make push' is no longer supported; use 'make publish' for a multi-platform release." >&2
	@exit 1
