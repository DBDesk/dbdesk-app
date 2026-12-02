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

# The Python backend is still what the Hermes plugin and `dbdesk` CLI run.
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
