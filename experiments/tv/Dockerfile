# Our two example programs, and pyatv with the pretend Apple TV from its own tests. Everything is fetched here, so that
# the check itself needs no network. Nothing of pyatv is kept in this repo.
FROM rust:1.100.1-slim-trixie@sha256:ad7ede69a91f2774ba938f9beeb7971568f056854f269b7be7b27cfb4d72062e AS ours
COPY . /src
WORKDIR /src
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/target \
  rm rust-toolchain.toml && export CARGO_TARGET_DIR=/target \
  && nice -n 15 cargo build -j 4 --locked -q -p tv --examples \
  && cp /target/debug/examples/tv /target/debug/examples/pretend_tv /

FROM python:3.14-slim-trixie@sha256:6d1ef73b35eb9aa9e2e268517bc82e2e8ec7a74dbac397b46c70b020331084d0
# One of pyatv's packages, for sound, has to be compiled on ARM.
RUN apt-get update -q && apt-get install -qy --no-install-recommends g++ && rm -rf /var/lib/apt/lists/*
# Version 0.18.0, of 2026-06-19. The package has no tests in it, so this is the source.
ADD --checksum=sha256:d9b5abf378d9027a514dd33308ba22bb1dc31731040a063a1f922e0cdc06c773 \
  https://codeload.github.com/postlund/pyatv/tar.gz/d88abc960e188d3cd2498d19117e75d7711d8600 /pyatv.tgz
RUN mkdir /pyatv && tar -xzf /pyatv.tgz -C /pyatv --strip-components 1 \
  && pip install -q --no-cache-dir --root-user-action ignore --uploaded-prior-to P7D -r /pyatv/requirements/requirements.txt
COPY --from=ours /tv /pretend_tv /usr/local/bin/
COPY experiments/tv/check.py /check/
ENV PYTHONPATH=/pyatv PYTHONUNBUFFERED=1 PYTHONDONTWRITEBYTECODE=1
CMD ["python", "/check/check.py"]
