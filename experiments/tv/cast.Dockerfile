FROM rust:1.100.1-slim-trixie@sha256:ad7ede69a91f2774ba938f9beeb7971568f056854f269b7be7b27cfb4d72062e AS ours
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/target \
  export CARGO_TARGET_DIR=/target \
  && nice -n 15 cargo build -j 4 --locked -q -p tv --features pretend --example cast --example pretend_cast \
  && cp /target/debug/examples/cast /target/debug/examples/pretend_cast /

# Keep dependencies at least a week old as of January 1, 2027, too.
FROM node:24-trixie-slim@sha256:fc3d17e5f2086c620cceb5410af6a7b1e44e6e3079865fbd991101784c896fe6 AS node
WORKDIR /check
RUN npm install --no-audit --no-fund --ignore-scripts --save-exact --before=2026-12-25T00:00:00Z castv2@0.1.10

FROM python:3.14-slim-trixie@sha256:6d1ef73b35eb9aa9e2e268517bc82e2e8ec7a74dbac397b46c70b020331084d0
WORKDIR /check
RUN apt-get update -q && apt-get install -qy --no-install-recommends openssl libstdc++6 \
  && rm -rf /var/lib/apt/lists/* \
  && pip install -q --no-cache-dir --root-user-action ignore --uploaded-prior-to 2026-12-25T00:00:00Z PyChromecast==14.1.1
COPY --from=node /usr/local/bin/node /usr/local/bin/
COPY --from=node /check/node_modules ./node_modules
COPY --from=ours /cast /pretend_cast /usr/local/bin/
COPY experiments/tv/cast.cjs experiments/tv/cast.py ./
CMD ["timeout", "40", "python", "-u", "cast.py"]
