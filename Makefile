.PHONY: ci build test fmt clippy install-local install-mcp

ci:
	./scripts/ci-local.sh

fmt:
	cargo fmt --all

clippy:
	cargo clippy --workspace --all-targets -- -D warnings

test:
	cargo test --workspace

build:
	cargo build --release --bin scheherazade

install-local: build
	mkdir -p "$$HOME/.local/bin"
	cp target/release/scheherazade "$$HOME/.local/bin/scheherazade"
	chmod +x "$$HOME/.local/bin/scheherazade"
	@echo "Installed $$HOME/.local/bin/scheherazade"

install-mcp:
	./scripts/install-mcp.sh
