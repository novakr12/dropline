.PHONY: fmt lint test check run

fmt:
	cargo fmt --all

lint:
	cargo clippy --workspace --all-targets --locked -- -D warnings

test:
	cargo test --workspace --locked

check: fmt lint test

run:
	cargo run --locked
