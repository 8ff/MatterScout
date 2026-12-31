#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Use the OpenThread revision of Containerfile's OTBR base and its submodules.
set -euo pipefail
umask 077
cd "$(dirname -- "$0")"
src=$PWD
out=$src/../../target/virtual-radio
mkdir -p "$out/bin"
cd "$out"
work=$(mktemp -d "$PWD/build.XXXXXXXX")
trap 'rm -r -- "$work"' EXIT
export TMPDIR=$work GIT_CEILING_DIRECTORIES=$PWD CCACHE_DISABLE=1

install -m 755 "$src/simulate.sh" "$work/simulate"
cc -Wall -Wextra -Werror -O2 -static "$src/uart.c" -lutil -o "$work/uart"
mv -- "$work/uart" "$work/simulate" bin/
if [[ -x bin/ot-rcp && -x bin/ot-cli-mtd &&
      bin/ot-rcp -nt "$src/build.sh" && bin/ot-cli-mtd -nt "$src/build.sh" ]]; then
    echo 'Using cached OpenThread simulators.'
    exit 0
fi

extract() {
    local repo=$1 rev=$2 digest=$3 dest=$4 archive=$2.tar.gz
    if [[ ! -f $archive ]]; then
        curl --fail --silent --show-error --location --retry 2 --max-time 120 \
            "https://codeload.github.com/$repo/tar.gz/$rev" -o "$work/$archive"
        mv -- "$work/$archive" "$archive"
    fi
    printf '%s  %s\n' "$digest" "$archive" | sha256sum --check
    mkdir -p "$dest"
    tar -xzf "$archive" --strip-components=1 --no-same-owner --no-same-permissions -C "$dest"
}

echo 'Building the simulated radios. The first run can take several minutes.'
ot=fa9767c48286cbc10dd7560454ee86c4bc753ba7
extract openthread/openthread "$ot" \
    3040983299af57c27967100bcec99eaeabd1aa89afe35ffa068a283e395bef24 "$work/src"
mbed=$work/src/third_party/mbedtls/repo
extract Mbed-TLS/mbedtls 82e69999f91126589a28b70dd75b69fbcabe2711 \
    49562d7a841503708ab8a8d2ef4939e655dfa3d2363ab8400c2f426684f60492 "$mbed"
extract Mbed-TLS/mbedtls-framework ced31491c5ec907a6be533512f19dc1779230ac1 \
    66c5bea27c94cb0e6838c741593e1832497f386b639d64f0a3c3dbf1d71f9055 "$mbed/framework"
SOURCE_DATE_EPOCH=$(python3 -I -c \
    'import sys, tarfile; print(int(tarfile.open(sys.argv[1]).next().mtime))' "$ot.tar.gz")
export SOURCE_DATE_EPOCH

build_radio() {
    local target=$1 app=$2
    shift 2
    cmake -S "$work/src" -B "$work/$target" -G Ninja -DCMAKE_BUILD_TYPE=Release \
        -DCMAKE_C_FLAGS="-ffile-prefix-map=$work=." -DCMAKE_CXX_FLAGS="-ffile-prefix-map=$work=." \
        -DCMAKE_EXE_LINKER_FLAGS=-static -DOT_PLATFORM=simulation -DOT_PACKAGE_VERSION="${ot:0:7}" \
        -DOT_APP_NCP=OFF -DOT_FTD=OFF -DBUILD_TESTING=OFF "$@"
    cmake --build "$work/$target" --target "$target" --parallel 2
    install -m 755 "$work/$target/examples/apps/$app/$target" "$work/$target.bin"
    mv -- "$work/$target.bin" "bin/$target"
}

build_radio ot-rcp ncp -DOT_APP_CLI=OFF -DOT_APP_RCP=ON -DOT_MTD=OFF
build_radio ot-cli-mtd cli -DOT_APP_CLI=ON -DOT_APP_RCP=OFF -DOT_RCP=OFF \
    -DOT_MTD=ON -DOT_SRP_CLIENT=ON -DOT_ECDSA=ON
