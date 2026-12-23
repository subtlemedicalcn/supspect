# Task interface for the Subtle Native Core workspace.
# Prerequisites: Rust (edition 2024); CUDA 12.x toolkit for GPU builds (CUDA_HOME, default /usr/local/cuda-12.8);
# DCMTK (storescu, storescp, echoscu) for the end-to-end tests, which are skipped without it.

CUDA_HOME ?= /usr/local/cuda-12.8
CUDA_COMPUTE_CAP ?= 86
CUDA_ENV = PATH=$(CUDA_HOME)/bin:$$PATH CUDA_COMPUTE_CAP=$(CUDA_COMPUTE_CAP)

.PHONY: build build-cuda test lint fmt e2e-supspect clean

build:  ## Debug build of every crate, CPU only
	cargo build --workspace

build-cuda:  ## Release build of the service with CUDA
	$(CUDA_ENV) cargo build --release -p subtle-core --features cuda

test:  ## Unit and end-to-end tests (no GPU needed)
	cargo test --workspace

lint:  ## Formatting check and clippy
	cargo fmt --all --check
	cargo clippy --workspace --all-targets -- -D warnings

fmt:  ## Format the code
	cargo fmt --all

# Real data on the GPU: make e2e-supspect MODEL=best_spect.pth INPUT=series.dcm WORK=/tmp/e2e DOSE=1/2
e2e-supspect: build-cuda
	LD_LIBRARY_PATH=$(CUDA_HOME)/lib64 scripts/e2e-supspect.sh $(MODEL) $(INPUT) $(WORK) $(or $(DOSE),1/2)

clean:
	cargo clean
