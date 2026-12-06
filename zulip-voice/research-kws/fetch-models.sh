#!/usr/bin/env bash
# Downloads the two public sherpa-onnx keyword-spotter models the web build bundles, checking pinned sha256 (CI: .github/workflows/web-tests.yml).
set -euo pipefail
cd "$(dirname "$0")"
BASE=https://github.com/k2-fsa/sherpa-onnx/releases/download/kws-models
while read -r sum name; do
  [ -f "$name/tokens.txt" ] && continue
  curl -fsSL --retry 3 -o "$name.tar.bz2" "$BASE/$name.tar.bz2"
  echo "$sum  $name.tar.bz2" | sha256sum -c -
  tar xjf "$name.tar.bz2"; rm "$name.tar.bz2"
done <<'LIST'
f170013b4716e41b62b9bfd809687c207cef798ef9bc6534d524e17af9b6561a sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01
b2f7c89690dc8ce4c6ed6afeab7cd800c36ad1421fb6b6302b4a4b194cf7f35f sherpa-onnx-kws-zipformer-wenetspeech-3.3M-2024-01-01
LIST
