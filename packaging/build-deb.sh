#!/bin/sh
# Builds the .deb inside a Debian 12 container, so the binary runs on Debian 12 and newer.
set -eu
podman run --rm -v "$PWD":/src -w /src docker.io/library/rust:1-bookworm sh packaging/make-deb.sh
