PROJECT ?= $(CURDIR)
# The dev build keeps its own data, apart from the installed app's
# ~/.codey, and its agent service listens on PORT.
DEV_HOME ?= $(HOME)/.codey-dev
PORT ?= 18022

.PHONY: dev dev-first-run run bundle release release-package release-publish test test-core

# Dev preview that rebuilds and restarts on every change. PROJECT=none
# launches without a folder, as Finder and the Dock do.
dev:
	@CODEY_HOME="$(DEV_HOME)" CODEY_AGL_PORT=$(PORT) scripts/dev.sh "$(PROJECT)"

# The dev preview as a fresh install sees it: empty data (reset on each
# run), opened from the Dock without a folder.
dev-first-run:
	@rm -rf target/first-run-home
	@CODEY_HOME="$(CURDIR)/target/first-run-home" CODEY_AGL_PORT=$(PORT) scripts/dev.sh none

# Build and open the dev app once.
run: bundle
	@open -n target/codey.app --args "$(PROJECT)"

bundle:
	@scripts/bundle.sh

release:
	@scripts/bundle.sh release

release-package:
	@bash scripts/release-mac.sh package

release-publish:
	@bash scripts/release-mac.sh publish

test:
	cargo test --workspace

test-core:
	cargo test -p codey-i18n -p codey-common -p codey-core -p codey-cli
