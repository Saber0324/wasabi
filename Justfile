bin     := "wasabi"
dest    := "/usr/local/bin/wasabi"
service := "sudo systemctl --user --machine=wasabi@.host"

# List the recipes.
default:
    @just --list

# Build the release binary.
build:
    cargo build --release

# Build and install the binary. 
setup *args: build
  {{justfile_directory()}}/target/release/{{bin}} setup {{args}}

# Restart the service so it runs the installed binary.
restart:
    {{service}} restart wasabi.service

# Build, install and restart.
deploy: build && restart
      sudo install -m 0755 {{justfile_directory()}}/target/release/{{bin}} {{dest}}


# Format the code.
fmt:
    cargo fmt

# Formatting, lints and tests, as a pre-commit check.
check:
    cargo fmt --check
    cargo clippy --all-targets -- -D warnings
    cargo test

# Build the Debian package (needs podman).
deb:
    sh packaging/build-deb.sh

# Show the last lines of the service log.
logs:
    sudo journalctl _SYSTEMD_USER_UNIT=wasabi.service _UID=$(id -u wasabi) -n 40 --no-pager

# Unit and integration tests.
test *args:
    cargo test --no-fail-fast {{args}}

# Live suite against the running service (hostile programs; see scripts/live.py).
live *args:
    python3 scripts/live.py {{args}}
