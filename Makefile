# Task interface for the Subtle Native Core workspace.
# Prerequisites: Rust (edition 2024); for GPU builds the CUDA 12.x toolkit (CUDA_HOME) and an NVIDIA driver;
# DCMTK (storescu, storescp, echoscu) for the end-to-end tests, which are skipped without it.
# All tests live under test/: unit tests in test/unit/<crate>/, end-to-end tests in test/e2e/.

CUDA_HOME ?= /usr/local/cuda-12.8
CUDA_COMPUTE_CAP ?= 86
CUDA_ENV = PATH=$(CUDA_HOME)/bin:$$PATH CUDA_COMPUTE_CAP=$(CUDA_COMPUTE_CAP)
BIN ?= target/release/subtle-core

.PHONY: build build-cuda build-cpu test lint fmt site-check e2e-real-data clean

build:  ## Debug build of every crate, CPU only
	cargo build --workspace

build-cuda:  ## Release build of the service with CUDA; it falls back to the CPU when no GPU is usable
	$(CUDA_ENV) cargo build --release -p subtle-core --features cuda

build-cpu:  ## Release build of the service without CUDA, for machines without an NVIDIA driver
	cargo build --release -p subtle-core

test:  ## Unit and end-to-end tests (no GPU or model needed)
	cargo test --workspace

lint:  ## Formatting check and clippy
	cargo fmt --all --check
	cargo clippy --workspace --all-targets -- -D warnings

fmt:  ## Format the code
	cargo fmt --all

# Check this machine against the minimum requirements, then the configured service, after build-cuda or build-cpu:
# make site-check CONFIG=/etc/subtle/core.toml
site-check:
	LD_LIBRARY_PATH=$(CUDA_HOME)/lib64 $(BIN) site-check --config $(or $(CONFIG),/etc/subtle/core.toml)

# The real model on a real series, after build-cuda or build-cpu:
# make e2e-real-data MODEL=best_spect.pth INPUT=series.dcm WORK=/tmp/e2e DOSE=1/2 DEVICE=auto
e2e-real-data:
	LD_LIBRARY_PATH=$(CUDA_HOME)/lib64 DEVICE=$(or $(DEVICE),auto) \
		test/e2e/supspect_real_data.sh $(MODEL) $(INPUT) $(WORK) $(or $(DOSE),1/2) $(BIN)

clean:
	cargo clean
