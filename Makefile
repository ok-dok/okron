PREFIX ?= $(HOME)/.local/bin

.PHONY: build test lint fmt validate install check

build:
	cargo build --release

test:
	cargo test

lint:
	cargo fmt --all -- --check
	cargo clippy --all-targets -- -D warnings

fmt:
	cargo fmt --all

validate:
	openspec validate --all --strict

install:
	PREFIX="$(PREFIX)" ./scripts/install.sh

check: lint test validate
