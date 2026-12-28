#!/usr/bin/env bash
# Builds fathom and puts it in ~/.cargo/bin:  bash ~/utils/fathom/install.sh
set -euo pipefail
cd "$(dirname "$0")"
cargo install --path . --locked
