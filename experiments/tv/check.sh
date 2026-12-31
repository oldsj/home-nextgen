#!/usr/bin/env bash
# Checks crates/tv against pyatv, which knows real Apple TVs: our client with pyatv's pretend TV, and pyatv with ours.
# All in one container without a network. It ends with YES or NO, and takes about 10 seconds after the first build.
#
#   experiments/tv/check.sh
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
repo=$here/../..
git -C "$repo" ls-files -co --exclude-standard | tar --no-xattrs -C "$repo" -cf - -T - |
  docker build -q -t tv-check -f experiments/tv/Dockerfile - >/dev/null
docker run --rm --init --network none --cpus 2 --memory 512m tv-check
