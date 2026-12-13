#!/usr/bin/env bash
# Versão do Crab (fonte: Cargo.toml).
cd "$(dirname "$0")/.."
sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1
