#!/usr/bin/env bash
# Port and build the latest guest kernel series: merge the preloop nestedvirt
# base profile with the preloop fragments, check that every requested option
# survived, write the series defconfig and full .config, and optionally build.
#
# This is the recorded recipe for 6.18 and the build entry point for it. It is
# not part of a normal build: kernel/build.sh takes the committed defconfig as
# its starting point.
#
# Inputs live next to this script:
#   configs/preloop-nestedvirt-<series>.baseconfig   nested virt profile (full .config)
#   configs/preloop-base-x86_64.fragment             base settings carried into 6.18
#   configs/preloop-x86_64-<series>.fragment         runner-parity delta
#   patches/<series>/*.patch                         applied in name order
#
# A line in the series fragment that Kconfig drops is an error. Lines in the
# base fragment are reported as a count, not fatal: it predates 6.18 and a few
# renamed or removed symbols (crypto/CRC libraries, CRYPTO_FIPS,
# KPROBES_ON_FTRACE, MODULE_COMPRESS_NONE, PCI_MSI_IRQ_DOMAIN) no longer exist.
# The generated defconfig is the authoritative record of what they became.
#
# After generating, the script checks the result against the committed full
# .config and defconfig before writing anything, ignoring the toolchain-derived
# lines that olddefconfig rewrites. A missing record fails unless --allow-new is
# set (a first port). The check proves reproducibility on the generating
# toolchain; another toolchain can differ in other toolchain-derived lines and
# fails the check, which is the safe direction.
#
# Prerequisites: curl, xz, gcc, make, flex, bison, bc, libelf-dev, libssl-dev,
# pahole >= 1.22 (BTF). Usage:
#   kernel/merge-series.sh [--build] [--allow-new] [version]
# VERSION defaults to 6.18.0. --build runs `make vmlinux`, writes
# vmlinux.bin/modules.builtin/modules.builtin.modinfo into $OUT, and applies
# the same artifact checks as kernel/build.sh.
#
# WORK defaults to $ROOT/kernel-build, which .gitignore excludes.
set -euo pipefail

BUILD=false
ALLOW_NEW=false
ARGS=()
while [ "$#" -gt 0 ]; do
	case $1 in
	--build)
		BUILD=true
		shift
		;;
	--allow-new)
		ALLOW_NEW=true
		shift
		;;
	--help | -h)
		sed -n '2,50p' "$0"
		exit 0
		;;
	-*)
		echo "unknown option: $1" >&2
		exit 2
		;;
	*)
		ARGS+=("$1")
		shift
		;;
	esac
done

VERSION=${ARGS[0]:-6.18.0}
MAJOR=${VERSION%%.*}
case $VERSION in
*.*.*) SERIES=${VERSION%.*} ;;
*) SERIES=$VERSION ;;
esac

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/.." && pwd)
WORK=${WORK:-$ROOT/kernel-build}
OUT=${OUT:-$WORK/out}
JOBS=${JOBS:-$(nproc)}

base_profile=$HERE/configs/preloop-nestedvirt-x86_64-$SERIES.baseconfig
base_fragment=$HERE/configs/preloop-base-x86_64.fragment
series_fragment=$HERE/configs/preloop-x86_64-$SERIES.fragment
localversion_expected=$(sed -n 's/^CONFIG_LOCALVERSION="\(.*\)"$/\1/p' "$series_fragment")
committed=$HERE/configs/preloop-x86_64-$VERSION$localversion_expected.config
committed_defconfig=$HERE/configs/preloop-x86_64-$VERSION.defconfig
for f in "$base_profile" "$base_fragment" "$series_fragment"; do
	[ -f "$f" ] || { echo "missing $f" >&2; exit 1; }
done

mkdir -p "$WORK" "$OUT"
cd "$WORK"
# Snapshot the committed records before this run writes anything, so the checks
# below compare against the previous record and a failed run never overwrites
# it.
prior_config=$OUT/prior.config
prior_defconfig=$OUT/prior.defconfig
rm -f "$prior_config" "$prior_defconfig"
if [ -f "$committed" ]; then
	cp "$committed" "$prior_config"
fi
if [ -f "$committed_defconfig" ]; then
	cp "$committed_defconfig" "$prior_defconfig"
fi

# kernel.org names a series' initial release linux-<series>.tar.xz
# (linux-6.18.tar.xz), while later releases are linux-<version>.tar.xz.
case $VERSION in
*.0) tarball=linux-$SERIES.tar.xz ;;
*) tarball=linux-$VERSION.tar.xz ;;
esac
base=https://cdn.kernel.org/pub/linux/kernel/v$MAJOR.x
[ -f "$tarball" ] || curl -fsSLO "$base/$tarball"
curl -fsSL "$base/sha256sums.asc" | grep " $tarball\$" | sha256sum -c -

srcdir=${tarball%.tar.xz}
rm -rf "$srcdir"
tar -xJf "$tarball"
cd "$srcdir"
for p in "$HERE/patches/$SERIES"/*.patch; do
	[ -e "$p" ] || continue
	patch -p1 --forward < "$p"
done

cp "$base_profile" .config
scripts/kconfig/merge_config.sh -m .config "$base_fragment" "$series_fragment" > "$OUT/merge.log" 2>&1
make -s olddefconfig

# Kconfig silently drops options whose dependencies are unmet. A dropped
# series-fragment line means the parity delta is not what the fragment says.
missing=0
while IFS= read -r line; do
	case $line in
	CONFIG_*=* | "# CONFIG_"*" is not set")
		grep -qxF -- "$line" .config || { echo "not honoured: $line" >&2; missing=1; } ;;
	esac
done < "$series_fragment"
[ "$missing" -eq 0 ] || exit 1

dropped=0
while IFS= read -r line; do
	case $line in
	CONFIG_*=* | "# CONFIG_"*" is not set")
		grep -qxF -- "$line" .config || dropped=$((dropped + 1)) ;;
	esac
done < "$base_fragment"
echo "base fragment lines dropped by $SERIES: $dropped (renamed/removed pre-6.18 symbols; the defconfig records the outcome)"

localversion=$(sed -n 's/^CONFIG_LOCALVERSION="\(.*\)"$/\1/p' .config)
if [ "$localversion" != "$localversion_expected" ]; then
	echo "CONFIG_LOCALVERSION is '$localversion' but the fragment asks for '$localversion_expected'" >&2
	exit 1
fi

# Reproducibility check against the committed record, before anything in the
# repository is written. Toolchain version lines are rewritten by olddefconfig
# on every host, so the nine exact keys below are ignored; any other difference
# is a failure.
toolchain='^(CONFIG_(CC_VERSION_TEXT|GCC_VERSION|CLANG_VERSION|AS_VERSION|LD_VERSION|LLD_VERSION|RUSTC_VERSION|RUSTC_LLVM_VERSION|PAHOLE_VERSION)=)'
if [ -f "$prior_config" ]; then
	if diff -u <(grep -Ev "$toolchain" "$prior_config") <(grep -Ev "$toolchain" .config) > "$OUT/config-diff.txt"; then
		echo "config check: the generated .config reproduces the committed config (toolchain lines ignored)"
	else
		echo "config check FAILED against the committed config; first lines of the diff:" >&2
		head -40 "$OUT/config-diff.txt" >&2
		exit 1
	fi
elif $ALLOW_NEW; then
	echo "config check skipped: no committed config, --allow-new set"
else
	echo "config check FAILED: no committed config at $committed (use --allow-new for a first port)" >&2
	exit 1
fi

make -s savedefconfig
if [ -f "$prior_defconfig" ]; then
	if diff -u "$prior_defconfig" defconfig > "$OUT/defconfig-diff.txt"; then
		echo "defconfig check: the generated defconfig reproduces the committed one"
	else
		echo "defconfig check FAILED against the committed defconfig; first lines:" >&2
		head -40 "$OUT/defconfig-diff.txt" >&2
		exit 1
	fi
elif $ALLOW_NEW; then
	echo "defconfig check skipped: no committed defconfig, --allow-new set"
else
	echo "defconfig check FAILED: no committed defconfig at $committed_defconfig (use --allow-new for a first port)" >&2
	exit 1
fi

cp .config "$committed"
cp defconfig "$committed_defconfig"
echo "wrote configs/preloop-x86_64-$VERSION$localversion.config and configs/preloop-x86_64-$VERSION.defconfig"

if $BUILD; then
	make -j"$JOBS" HOSTCFLAGS=-Wno-error=discarded-qualifiers vmlinux
	objcopy --strip-debug vmlinux "$OUT/vmlinux.bin"
	readelf -S "$OUT/vmlinux.bin" | grep -q '\.BTF' || { echo "vmlinux.bin has no .BTF section" >&2; exit 1; }
	cp modules.builtin modules.builtin.modinfo "$OUT/"
	for m in ublk_drv overlay tun fuse nbd veth bridge; do
		grep -q "/$m\.ko\$" "$OUT/modules.builtin" || { echo "modules.builtin lacks $m.ko" >&2; exit 1; }
	done
	(cd "$OUT" && sha256sum vmlinux.bin modules.builtin modules.builtin.modinfo > SHA256SUMS)
	echo "built $(cat include/config/kernel.release): $OUT/vmlinux.bin"
fi
