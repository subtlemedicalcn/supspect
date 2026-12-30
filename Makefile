# Task interface for the Subtle Native Core workspace.
# Prerequisites: Rust (edition 2024); for GPU builds the CUDA 12.x toolkit (CUDA_HOME) and an NVIDIA driver;
# DCMTK (storescu, storescp, echoscu) for the end-to-end tests, which are skipped without it.
# All tests live under test/: unit tests in test/unit/<crate>/, end-to-end tests in test/e2e/.

CUDA_HOME ?= /usr/local/cuda-12.8
CUDA_COMPUTE_CAP ?= 86
CUDA_ENV = PATH=$(CUDA_HOME)/bin:$$PATH CUDA_COMPUTE_CAP=$(CUDA_COMPUTE_CAP)
BIN ?= target/release/subtle-native
CUDA_BIN = target/cuda/release/subtle-native
VERSION ?= $(shell sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
DIST ?= dist

.PHONY: build build-cuda build-cpu build-cpu-focal build-license-tool test e2e-license lint fmt site-check e2e-real-data package package-cpu package-cuda package-model package-keyring bundle clean

build:  ## Debug build of every crate, CPU only
	cargo build --workspace

build-cuda:  ## Release build of the service with CUDA, in target/cuda, finding its CUDA libraries in ../lib
	$(CUDA_ENV) RUSTFLAGS='-C link-arg=-Wl,-rpath,$$ORIGIN/../lib' \
		cargo build --release -p subtle-native --features cuda --target-dir target/cuda

build-cpu:  ## Release build of the service without CUDA, for machines without an NVIDIA driver
	cargo build --release -p subtle-native

# The packaged CPU build runs on Ubuntu 20.04 and later, so it is built in an Ubuntu 20.04 container (needs Docker).
FOCAL_BIN = target/focal/release/subtle-native
build-cpu-focal:  ## Release CPU build against Ubuntu 20.04's glibc, in target/focal
	docker build -q -t subtle-native-focal-build -f packaging/focal.Dockerfile packaging >/dev/null
	docker run --rm -u $$(id -u):$$(id -g) -v $(CURDIR):/src -w /src \
		-v $$HOME/.cargo/registry:/usr/local/cargo/registry \
		subtle-native-focal-build cargo build --release --locked -p subtle-native --target-dir target/focal

build-license-tool:  ## Release build of subtle-nativecore-license, for subtle-portal; never packaged for appliances
	cargo build --release -p subtle-nativecore-license

test:  ## Unit and end-to-end tests (no GPU or model needed)
	cargo test --workspace

e2e-license:  ## Provision, issue, install and revoke, with builds that trust the test root key, in target/test-keys
	cargo build -p subtle-native -p subtle-nativecore-license --features subtle-native/test-keys --target-dir target/test-keys
	test/e2e/license.sh target/test-keys/debug

lint:  ## Formatting check and clippy
	cargo fmt --all --check
	cargo clippy --workspace --all-targets -- -D warnings

fmt:  ## Format the code
	cargo fmt --all

# Check this machine against the minimum requirements, then the configured service, after build-cuda or build-cpu:
# make site-check CONFIG=/etc/subtle/native/config.toml
site-check:
	LD_LIBRARY_PATH=$(CUDA_HOME)/lib64 $(BIN) site-check --config $(or $(CONFIG),/etc/subtle/native/config.toml)

# The real model on a real series, after build-cuda or build-cpu:
# make e2e-real-data MODEL=best_spect.pth INPUT=series.dcm WORK=/tmp/e2e DOSE=1/2 DEVICE=cpu
e2e-real-data:
	LD_LIBRARY_PATH=$(CUDA_HOME)/lib64 DEVICE=$(or $(DEVICE),cpu) \
		test/e2e/supspect_real_data.sh $(MODEL) $(INPUT) $(WORK) $(or $(DOSE),1/2) $(BIN)

# Packages, in $(DIST); fpm builds them.
package: package-cpu package-cuda  ## Both service packages

package-cpu: build-cpu-focal  ## subtle-native, the CPU build, for Ubuntu 20.04 and later
	packaging/build-deb.sh cpu $(FOCAL_BIN) $(VERSION) $(DIST)

package-cuda: build-cuda  ## subtle-native-cuda, the CUDA build with its CUDA libraries
	packaging/build-deb.sh cuda $(CUDA_BIN) $(VERSION) $(DIST) $(CUDA_HOME)/lib64

# make package-model PRODUCT=supspect MODEL=best_spect.pth MODEL_VERSION=1.0.0
package-model:  ## subtle-native-model-$(PRODUCT), from MODEL
	packaging/build-model-deb.sh $(or $(PRODUCT),supspect) $(MODEL_VERSION) $(MODEL) $(DIST)

# make package-keyring KEYRING=subtle-release.asc KEYRING_VERSION=2026.12
package-keyring:  ## subtle-archive-keyring, from the release key's public part in KEYRING
	packaging/build-keyring-deb.sh $(KEYRING) $(or $(KEYRING_VERSION),1) $(DIST)

bundle:  ## The offline bundle from the packages in $(DIST); GPG_KEY=<key id> signs it, as releases must be, with the passphrase from GPG_PASSPHRASE_FILE if set
	packaging/bundle.sh $(VERSION) $(DIST) $(DIST)

clean:
	cargo clean
	rm -rf $(DIST)
