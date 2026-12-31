.PHONY: test lint fmt build docker run
test:
	cargo test --locked
fmt:
	cargo fmt
lint:
	cargo fmt -- --check
	cargo clippy --all-targets -- -D warnings
build:
	cargo build --release --locked
docker:
	docker build -t rust-payment-webhooks:local .
run:
	WEBHOOK_SECRET=local-demo-secret cargo run --locked
