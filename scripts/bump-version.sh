#!/usr/bin/env bash
# Troca a versão no Cargo.toml e no Cargo.lock. O próximo push no main que passar na CI
# vira a release vX.Y.Z. Uso: scripts/bump-version.sh 0.2.0
set -euo pipefail
cd "$(dirname "$0")/.."
new="${1:?uso: scripts/bump-version.sh X.Y.Z}"
[[ "$new" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "versão inválida: $new" >&2; exit 1; }
old=$(scripts/version.sh)
sed -i "0,/^version = \"$old\"$/s//version = \"$new\"/" Cargo.toml
sed -i "/^name = \"crab\"$/{n;s/^version = \".*\"/version = \"$new\"/}" Cargo.lock
echo "$old -> $new"
git status --short
echo "Faça o commit e o push no main: a CI publica v$new quando os testes e os builds passarem."
