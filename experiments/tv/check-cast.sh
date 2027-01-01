#!/usr/bin/env bash
# Fetch everything at build time. Only the loopback interface is up during the check.
set -euo pipefail
trap 'echo NO' ERR
cd "$(dirname "$0")/../.."
git ls-files -co --exclude-standard -- .cargo Cargo.toml Cargo.lock crates \
  experiments/tv/{cast.Dockerfile,cast.cjs,cast.py} |
  tar --no-xattrs -cf - -T - |
  docker build -q -t cast-check -f experiments/tv/cast.Dockerfile - >/dev/null
docker run --rm --init --network none --cpus 2 --memory 512m cast-check
echo YES
