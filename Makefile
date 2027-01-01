.PHONY: setup check fmt lint test prove private chart

setup: ## once per clone
	@tools/install-hook.sh

check: fmt lint test ## what CI runs

fmt:
	cargo fmt --all --check

lint:
	cargo clippy --workspace --all-targets --locked -- -D warnings

test:
	cargo test --workspace --locked

prove: ## the rules of the bolt and of the PIN, for every sequence of events; its own check in CI
	@tools/prover/prove crates/bolt crates/pin

private: ## every commit on this branch
	@tools/private-check.sh commits origin/main..HEAD

KUBECONFORM ?= kubeconform
chart: ## the chart for a cluster; needs helm and kubeconform
	helm lint --strict charts/house -f examples/cluster-values.yaml
	helm template tide-cottage charts/house -f examples/cluster-values.yaml | \
	  $(KUBECONFORM) -strict -summary -kubernetes-version 1.34.1
	@! helm template tide-cottage charts/house -f examples/cluster-values.yaml --set replicas=2 >/dev/null 2>&1 || \
	  { echo "It took a number of replicas, and two copies break Apple Home." >&2; exit 1; }
	@! helm template tide-cottage charts/house -f examples/cluster-values.yaml --set zwaveLights.podLabels=null >/dev/null 2>&1 || \
	  { echo "It lets in a whole namespace, without the labels of one pod." >&2; exit 1; }
