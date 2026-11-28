#!/usr/bin/env bash
# End-to-end timing of the armv7 release binary under qemu, shaped like an old
# Kobo: one CPU, 256 MB, slow link. Runs three scenarios against
# examples/bench_server.rs and prints wall time, peak memory and --report-times.
#
#   scripts/bench-kobo.sh [label]          build, then cold / unchanged / warm
#   NO_BUILD=1 scripts/bench-kobo.sh ...   reuse the existing armv7 build
#
# Tunables (environment): FEEDS ARTICLES IMAGES LATENCY_MS BYTES_PER_S
# REDIRECT_PCT NEW_ARTICLES, and CONCURRENCY="feeds articles images" to pin the
# [concurrency] table ("auto" leaves detection to feedbook).
#
# Needs podman with qemu-arm registered in binfmt_misc (the cross setup has it).
# What this does not model: TLS handshakes, HTTP/2, FAT/eMMC write speed, and
# real Cortex-A8/A9 timing (qemu is not cycle accurate; treat numbers as
# relative, and calibrate against one run on a device when possible).
set -euo pipefail
export MSYS_NO_PATHCONV=1

LABEL=${1:-run}
TARGET=armv7-unknown-linux-musleabihf
FEEDS=${FEEDS:-5} ARTICLES=${ARTICLES:-20} IMAGES=${IMAGES:-2}
LATENCY_MS=${LATENCY_MS:-60} BYTES_PER_S=${BYTES_PER_S:-2000000}
REDIRECT_PCT=${REDIRECT_PCT:-10} NEW_ARTICLES=${NEW_ARTICLES:-5}
CONCURRENCY=${CONCURRENCY:-auto}
ENGINE=${CROSS_CONTAINER_ENGINE:-podman}
IMAGE=docker.io/library/busybox:1.37
POD=feedbook-bench

cd "$(dirname "$0")/.."
ROOT=$(pwd -W 2>/dev/null || pwd)
BIN="$ROOT/target/$TARGET/release"
WORK="$ROOT/target/bench-kobo"
mkdir -p "$WORK"

if [ -z "${NO_BUILD:-}" ]; then
    CROSS_CONTAINER_ENGINE=$ENGINE cross build --release --target $TARGET --bins --examples
fi

{
    echo '[defaults]'
    echo 'outfolder = "/data/out"'
    echo 'dbpath = "/data/db"'
    echo "limit = $ARTICLES"
    echo 'kobo = true'
    echo 'max_image_width = 460'
    echo 'report_times = true'
    if [ "$CONCURRENCY" != auto ]; then
        set -- $CONCURRENCY
        printf '\n[concurrency]\nfeeds = %s\narticles = %s\nimages = %s\n' "$1" "$2" "$3"
    fi
    for f in $(seq 0 $((FEEDS - 1))); do
        printf '\n[[feeds]]\nurl = "http://127.0.0.1/feed/%s.xml"\nname = "Bench %s"\n' "$f" "$f"
    done
} > "$WORK/feedbook.toml"

cleanup() {
    $ENGINE pod rm -f $POD >/dev/null 2>&1 || true
    $ENGINE volume rm -f $POD-data >/dev/null 2>&1 || true
}
trap cleanup EXIT
cleanup
$ENGINE pod create --name $POD >/dev/null
$ENGINE volume create $POD-data >/dev/null

# CPU pinning uses taskset (rootless podman has no cpuset controller): the
# server gets CPU 1, the binary under test CPU 0, so it sees a single core.
$ENGINE run -d --pod $POD --name $POD-server -v "$BIN:/b:ro" $IMAGE \
    taskset 2 /b/examples/bench_server --port 80 --feeds "$FEEDS" --articles "$ARTICLES" --images "$IMAGES" \
    --latency-ms "$LATENCY_MS" --bytes-per-s "$BYTES_PER_S" --redirect-pct "$REDIRECT_PCT" >/dev/null
until $ENGINE logs $POD-server 2>/dev/null | grep -q 'ready on'; do sleep 1; done
$ENGINE logs $POD-server

in_pod() {
    $ENGINE run --rm --pod $POD --memory 256m \
        -v "$BIN:/b:ro" -v "$WORK:/w:ro" -v $POD-data:/data $IMAGE "$@"
}

scenario() {
    local name=$1 log="$WORK/$LABEL-$1.log"
    in_pod sh -c 'cd /data && time -v taskset 1 /b/feedbook --config /w/feedbook.toml' > "$log" 2>&1 || true
    echo
    echo "== $LABEL / $name =="
    grep -E 'Elapsed \(wall clock\)|Maximum resident set size|Exit status' "$log" | sed 's/^[ \t]*//'
    grep -E 'feeds? (updated|skipped|error)' "$log" || true
    echo "requests: $(in_pod wget -qO- http://127.0.0.1/_ctl/stats)"
    echo "epubs:    $(in_pod sh -c 'ls /data/out 2>/dev/null | wc -l; du -sk /data/out 2>/dev/null | cut -f1' | tr '\n' ' ')(count, KB)"
    echo "full log: $log"
}

scenario cold
scenario unchanged
in_pod wget -qO- "http://127.0.0.1/_ctl/advance?n=$NEW_ARTICLES" >/dev/null
scenario warm
