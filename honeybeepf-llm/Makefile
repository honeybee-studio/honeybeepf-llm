.PHONY: build build-release build-linux test clean package deploy help setup fmt fmt-check lint lint-fix

# Default target
help:
	@echo "HoneybeePF Build Commands"
	@echo ""
	@echo "Usage: make <target>"
	@echo ""
	@echo "Targets:"
	@echo "  build          Build debug version (local platform)"
	@echo "  build-release  Build release version (local platform)"
	@echo "  build-linux    Build for Linux (requires Docker on macOS)"
	@echo "  test           Run the tests CI runs (workspace with k8s, xtask)"
	@echo "  clean          Clean build artifacts"
	@echo "  package        Create distribution package"
	@echo "  deploy         Deploy to remote host (set HOST=user@server)"
	@echo "  fmt            Format code"
	@echo "  fmt-check      Check code formatting (CI)"
	@echo "  lint           Run clippy as CI does (Linux only)"
	@echo "  lint-fix       Run clippy auto-fix on the same crates (Linux only)"
	@echo ""
	@echo "Examples:"
	@echo "  make build-release"
	@echo "  make build-linux"
	@echo "  make deploy HOST=root@192.168.1.100"
	@echo "  make package"

# Build commands
build:
	cargo build -p honeybeepf-llm

build-release:
	cargo build --release -p honeybeepf-llm

# Linux build (uses Docker/cross on non-Linux)
build-linux:
ifeq ($(shell uname -s),Linux)
	cargo build --release -p honeybeepf-llm
else
	@echo "Building for Linux using Docker..."
	@docker run --rm -v $(PWD):/workspace -w /workspace \
		rust:latest \
		bash -c "rustup install nightly && \
			rustup component add rust-src --toolchain nightly && \
			cargo install bpf-linker --version 0.10.3 --locked && \
			cargo build --release -p honeybeepf-llm"
endif

# Test: the commands CI runs; +nightly because build.rs builds the eBPF programs with -Z.
test:
	cargo +nightly test --locked --features honeybeepf-llm/k8s
	cargo +nightly test --locked -p xtask

# Clean
clean:
	cargo clean
	rm -rf dist/

# Package
package: build-release
	cargo xtask package

# Deploy (requires HOST variable)
deploy:
ifndef HOST
	$(error HOST is required. Usage: make deploy HOST=user@server)
endif
	cargo xtask deploy --host $(HOST) --release

# Install dependencies (for CI/local dev)
setup:
	rustup install nightly
	rustup component add rust-src --toolchain nightly
	cargo install bpf-linker --version 0.10.3 --locked

# Format code
fmt:
	cargo fmt --all

# Check formatting (for CI)
fmt-check:
	cargo fmt --all -- --check

# Lint: the clippy commands CI runs (Linux only: the agent builds the eBPF programs)
lint:
	cargo clippy --locked -p honeybeepf-llm-core --all-targets -- -D warnings -W clippy::too_many_lines
	cargo +nightly clippy --locked -p honeybeepf-llm -p xtask --features honeybeepf-llm/k8s --all-targets -- -D warnings -W clippy::too_many_lines

# Lint with auto-fix on the same crates
lint-fix:
	cargo +nightly clippy --fix -p honeybeepf-llm -p honeybeepf-llm-core -p xtask --features honeybeepf-llm/k8s --all-targets --allow-dirty --allow-staged
