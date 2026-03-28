#!/usr/bin/env bash
set -euo pipefail

SRC_DIR="src"
OUT_DIR="src-expanded"

rm -rf "$OUT_DIR"

for file in $(find "$SRC_DIR" -name '*.rs' -type f); do
    rel="${file#$SRC_DIR/}"
    out="$OUT_DIR/$rel"
    mkdir -p "$(dirname "$out")"

    mod="${rel%.rs}"
    mod="${mod//\//::}"
    if [ "$mod" = "main" ] || [ "$mod" = "lib" ]; then
        cargo expand 2>/dev/null > "$out"
    else
        cargo expand "$mod" 2>/dev/null > "$out"
    fi

    echo "expanded $file -> $out"
done
