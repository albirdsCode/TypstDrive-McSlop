#!/bin/sh
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
find "$root/build" -type f -name '*.wasm' -exec brotli --force --quality=11 {} \;
