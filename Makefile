.PHONY: setup check fmt lint test prove private

setup: ## once per clone
	@tools/install-hook.sh

check: fmt lint test ## what CI runs

fmt:
	cargo fmt --all --check

lint:
	cargo clippy --workspace --all-targets --locked -- -D warnings

test:
	cargo test --workspace --locked

prove: ## the rules of the bolt, for every sequence of events; its own check in CI
	@tools/prover/prove crates/bolt

private: ## every commit on this branch
	@tools/private-check.sh commits origin/main..HEAD
