#!/usr/bin/env bash
# Gera os ícones a partir de assets/crab.svg (ImageMagick). Rode de novo se o SVG mudar.
#   assets/crab.ico               ícone do crab.exe
#   assets/crab-256.png           README e notificações
#   assets/icons/<estado>-<n>.rgba bandeja: RGBA cru, n x n
# Estados: on (conectado, colorido), off (sem conexão, cinza), pair (pareando, ponto âmbar).
set -euo pipefail
cd "$(dirname "$0")/../assets"
svg=crab.svg
render() { magick -background none -density "$(( $1 * 3 ))" "$svg" -resize "${1}x${1}" "$2"; }
render 256 crab-256.png
magick -background none -density 768 "$svg" -define icon:auto-resize=256,64,48,32,24,16 crab.ico
for n in 16 24 32 48 64; do
  render "$n" "/tmp/crab-$n.png"
  magick "/tmp/crab-$n.png" -depth 8 "RGBA:icons/on-$n.rgba"
  magick "/tmp/crab-$n.png" -colorspace Gray -channel A -evaluate multiply 0.75 +channel \
    -depth 8 "RGBA:icons/off-$n.rgba"
  r=$(( n * 17 / 100 > 2 ? n * 17 / 100 : 2 ))
  magick "/tmp/crab-$n.png" -fill '#F5A623' -stroke '#7a4f0e' -strokewidth "$(( n / 32 + 1 ))" \
    -draw "circle $(( n - r - 1 )),$(( n - r - 1 )) $(( n - 1 )),$(( n - r - 1 ))" \
    -depth 8 "RGBA:icons/pair-$n.rgba"
  rm -f "/tmp/crab-$n.png"
done
ls -la . icons
