#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
target="$root/typst-wasm/target/wasm32-unknown-unknown/release/typstdrive_wasm.wasm"
out="$root/src/lib/wasm/generated"

cargo build --manifest-path "$root/typst-wasm/Cargo.toml" --target wasm32-unknown-unknown --release
rm -rf "$out"
mkdir -p "$out"
wasm-bindgen "$target" --target web --out-dir "$out" --out-name typstdrive_wasm
if command -v wasm-opt >/dev/null 2>&1; then
	wasm-opt -Oz "$out/typstdrive_wasm_bg.wasm" -o "$out/typstdrive_wasm_bg.wasm.opt"
	mv "$out/typstdrive_wasm_bg.wasm.opt" "$out/typstdrive_wasm_bg.wasm"
fi
printf '// @ts-nocheck\n' | cat - "$out/typstdrive_wasm.js" > "$out/typstdrive_wasm.js.tmp"
mv "$out/typstdrive_wasm.js.tmp" "$out/typstdrive_wasm.js"
