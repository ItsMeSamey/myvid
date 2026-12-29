#!/bin/bash
# Caller provides pinned already built binaries and shared MyWM harness.
# No host display, user home, audio hardware, GPU or external network.
set -euo pipefail
umask 077
[[ $# == 9 || $# == 10 ]] || { echo "usage: $0 player player-sha mywm mywm-sha private_headless.py helper-sha weston-prefix product|qa-memory label [initial-5xx]" >&2; exit 2; }
base=$(realpath "$(dirname "$0")/..")
player=$(realpath "$1");p_sha=$2;wm=$(realpath "$3");w_sha=$4
helper=$(realpath "$5");h_sha=$6;weston=$(realpath "$7");mode=$8;label=$9
fault=0
if [[ $# == 10 ]];then shift 9;[[ $1 == initial-5xx ]];fault=1;fi
# This existing verified Weston prefix is the shared headless fixture.
weston_sha=ee07c1a47c7e10fbb4d35ed1b64e0d4882feddb0f292271a026b376675b13331
[[ $mode == product || $mode == qa-memory ]]
[[ $label =~ ^[A-Za-z0-9-]{1,64}$ && $p_sha =~ ^[0-9a-f]{64}$ && $w_sha =~ ^[0-9a-f]{64}$ && $h_sha =~ ^[0-9a-f]{64}$ ]]
check() { [[ -f $1 && ! -L $1 && $(sha256sum "$1"|cut -d' ' -f1) == "$2" ]]; }
check "$player" "$p_sha";check "$wm" "$w_sha";check "$helper" "$h_sha";check "$weston/bin/weston" "$weston_sha"
[[ -x $player && -x $wm && -x $weston/bin/weston ]]
out="$base/qualification/ambient-product"
mkdir -p "$out"
root="$out/$label";mkdir -m700 "$root"
printf '{"player":"%s","mywm":"%s","helper":"%s","weston":"%s"}\n' "$p_sha" "$w_sha" "$h_sha" "$weston_sha" >"$root/pins.json"
parent_mnt=$(readlink /proc/self/ns/mnt);parent_pid=$(readlink /proc/self/ns/pid)
exec bwrap --unshare-all --new-session --die-with-parent --clearenv --cap-drop ALL --tmpfs / \
 --ro-bind /usr /usr --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
 --dev /dev --proc /proc --tmpfs /dev/shm --tmpfs /run --tmpfs /tmp --dir /etc \
 --ro-bind /etc/fonts /etc/fonts --ro-bind /etc/passwd /etc/passwd \
 --ro-bind /etc/group /etc/group --ro-bind /etc/nsswitch.conf /etc/nsswitch.conf --ro-bind /etc/machine-id /etc/machine-id \
 --dir /work --bind "$root" /work/run --dir /inputs --ro-bind "$weston" /weston \
 --ro-bind "$player" /inputs/myvid --ro-bind "$wm" /inputs/mywm --ro-bind "$helper" /inputs/private_headless.py \
 --ro-bind "$base/tests/ambient_queue_product.py" /inputs/driver.py \
 --setenv HOME /work/run --setenv PATH /usr/bin --setenv LC_ALL C.UTF-8 --setenv TMPDIR /work/run \
 --setenv MYWM_TEST_PARENT_MNT_NS "$parent_mnt" --setenv MYWM_TEST_PARENT_PID_NS "$parent_pid" \
 --setenv MYVID_QUEUE_PRODUCT_MODE "$mode" --setenv MYVID_QUEUE_INITIAL_5XX "$fault" --chdir /work/run \
 -- /usr/bin/python3 -B /inputs/driver.py
