.PHONY: build bundle

build:
	cargo build --release

bundle:
	./scripts/bundle.sh
