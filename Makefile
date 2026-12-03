PYTHON ?= python3
CARGO ?= cargo

.PHONY: install ui engine server run app sidecar bundle test clean

# npm for the window; the Python requirements are for the plugin backend, the CLI and the tests —
# the desktop app itself is the Rust engine in src-sidecar/ and needs none of it.
install:
	npm install
	npm --prefix ui install
	$(PYTHON) -m pip install -r backend/requirements-dev.txt

ui:
	npm --prefix ui run build

engine:
	cargo run --manifest-path src-sidecar/Cargo.toml

# The single-tenant web build: the same engine, with the login gate switched on. No Python in the path.
server: ui
	DBDESK_SERVER=1 DBDESK_UI_DIR=$(CURDIR)/ui/dist PORT=$${PORT:-8080} \
		$(CARGO) run --release --manifest-path src-sidecar/Cargo.toml

run: engine

app:
	npm run app

sidecar: ui
	scripts/build-sidecar.sh

bundle: ui
	npm run bundle

test: ui
	$(PYTHON) -m unittest discover -s tests -v

clean:
	rm -rf ui/dist dist-sidecar build-sidecar src-tauri/target src-tauri/sidecar
