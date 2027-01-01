# The program and nothing else: no shell, no package manager, no root. How to run it in a cluster is in
# charts/house/README.md.
#
#   docker build -t house .
#
# The same for the program that runs beside Z-Wave JS UI: docs/design.md, "Lights and plugs on Z-Wave, without MQTT".
#
#   docker build -t zwave-lights --target zwave-lights .

# The same version as in rust-toolchain.toml, which the build checks. Alpine, because what it builds
# needs nothing from the system that it runs on.
FROM rust:1.100.1-alpine3.24@sha256:8dff9d92dbf2ec89a5f1dca2cc9f1e8fff245268023e8697a1c219c5c175f31d AS build
WORKDIR /src
COPY . .
# With this, rustup doesn't fetch clippy and rustfmt, which rust-toolchain.toml asks for too.
ENV RUSTUP_TOOLCHAIN=$RUST_VERSION
RUN grep -qx "channel = \"$RUST_VERSION\"" rust-toolchain.toml || \
  { echo "The Dockerfile has Rust $RUST_VERSION, and rust-toolchain.toml another." >&2; exit 1; }
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/src/target \
  cargo build --release --locked -p house && cp target/release/house /house

FROM build AS build-lights
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/src/target \
  cargo build --release --locked -p zwave-lights && cp target/release/zwave-lights /zwave-lights

FROM scratch AS zwave-lights
COPY --from=build-lights /zwave-lights /zwave-lights
USER 65532:65532
ENTRYPOINT ["/zwave-lights"]

# Certificates for TLS and the time zones are in the program.
FROM scratch AS house
COPY --from=build /house /house
USER 65532:65532
ENTRYPOINT ["/house"]
