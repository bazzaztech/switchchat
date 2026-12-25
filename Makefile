# switchchat — build scaffolding (design.md §9).
#
# VERSION is the source of truth; `git describe` appends -dirty when the
# tree is unclean, mirroring CoveSync. Cross targets build only when the
# rustup target is installed (no rustup on this box → host only).

VERSION := $(shell cat VERSION)
DESCRIBE := $(shell git describe --tags --dirty 2>/dev/null || echo $(VERSION))
# Cross-compile matrix (design.md §9). Host build always runs; each
# cross target runs only if its rustup target is installed.
CROSS_TARGETS := aarch64-apple-darwin x86_64-apple-darwin \
	aarch64-unknown-linux-gnu x86_64-unknown-linux-gnu

.PHONY: build test check fmt clippy release tag clean

build:
	cargo build

test:
	cargo test

check: fmt clippy test

fmt:
	cargo fmt --check

clippy:
	cargo clippy --all-targets -- -D warnings

# Host release + any installed cross targets. Artifacts land in dist/.
release:
	cargo build --release
	cp target/release/switchchat dist/switchchat-$(DESCRIBE)-host
	@for t in $(CROSS_TARGETS); do \
		if command -v rustup >/dev/null 2>&1 && rustup target list --installed 2>/dev/null | grep -qx $$t; then \
			echo "building $$t"; \
			cargo build --release --target $$t && cp target/$$t/release/switchchat dist/switchchat-$(DESCRIBE)-$$t; \
		else \
			echo "skip $$t (rustup target not installed)"; \
		fi; \
	done

tag:
	git tag $(DESCRIBE)
	@echo "tagged $(DESCRIBE) — push with: git push origin $(DESCRIBE)"

clean:
	cargo clean
