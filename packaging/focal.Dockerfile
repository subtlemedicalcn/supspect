# Build environment for the CPU package: Ubuntu 20.04's glibc 2.31, so the binary runs on Ubuntu 20.04 and later.
FROM ubuntu:20.04
ENV DEBIAN_FRONTEND=noninteractive RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo PATH=/usr/local/cargo/bin:$PATH
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends build-essential ca-certificates curl >/dev/null \
    && apt-get clean \
    && curl -sSf https://sh.rustup.rs | sh -s -- -y -q --profile minimal --default-toolchain stable \
    && chmod -R a+w /usr/local/cargo /usr/local/rustup
