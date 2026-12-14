#!/usr/bin/env bash
# Make the root filesystem for the namespace sandbox tests (SMA-920).
#
# Usage: make-test-rootfs.sh <dir> [owner-uid]
#
# Run it as root on Linux. <dir> must not exist or must be empty. `owner-uid` owns `helper/` and
# defaults to $SUDO_UID. The script prints the path of the directory.
#
# It also mounts a `noexec` tmpfs at <dir>-noexec. A test uses a file there as a bind source.
# To remove everything: umount -R <dir>/usr <dir>/etc <dir>/helper/rw <dir>-noexec
set -euo pipefail

if [[ $# -lt 1 || $# -gt 2 ]]; then
  echo "usage: $0 <dir> [owner-uid]" >&2
  exit 2
fi
owner=${2:-${SUDO_UID:-}}
if [[ ! $owner =~ ^[0-9]+$ ]]; then
  echo "error: give the owner uid, or run the script with sudo" >&2
  exit 2
fi
if [[ $EUID -ne 0 ]]; then
  echo "error: run the script as root" >&2
  exit 1
fi

mkdir -p "$1"
dir=$(realpath "$1")
if [[ -n $(ls -A "$dir") ]]; then
  echo "error: $dir is not empty" >&2
  exit 1
fi

mkdir "$dir"/{usr,etc,workspace,tmp,dev,proc,helper,helper/rw}

# The read-only flag of a recursive bind applies only to the top mount. The sub-mounts are the
# host's own, and the sandbox makes the whole tree read-only.
for name in usr etc; do
  mount --rbind "/$name" "$dir/$name"
  mount --make-rslave "$dir/$name"
  mount -o remount,bind,ro "$dir/$name"
done

# On a merged-usr host these are symlinks into /usr.
for name in bin sbin lib lib64; do
  if [[ -L /$name ]]; then
    cp -P "/$name" "$dir/$name"
  fi
done

# The target of the CA bundle bind.
: > "$dir/helper/ca.pem"
chown "$owner" "$dir/helper" "$dir/helper/ca.pem"
# A writable sub-mount of the image. The sandbox must make it read-only.
mount -t tmpfs -o "size=1m,mode=0755,uid=$owner" tmpfs "$dir/helper/rw"

mkdir -p "$dir-noexec"
mount -t tmpfs -o size=16m,noexec,nosuid,nodev,mode=1777 tmpfs "$dir-noexec"

echo "$dir"
