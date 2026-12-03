PYTHON ?= python3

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

# The single-tenant web build (`DBDESK_SERVER=1`, login + CSRF) is still the Python backend: the
# Rust engine has no login gate. `make server` runs that one, not the desktop app.
server: ui
	$(PYTHON) backend/app.py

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
