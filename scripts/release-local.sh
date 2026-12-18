#!/bin/sh
# Build the voice core release (`voice-core-abi<N>`, the library nvim_zulip downloads) on this Mac and upload it, instead of waiting for .github/workflows/voice-core.yml.
# 🧑 "speed up shipping: build and upload release binaries locally instead of waiting on GitHub CI"
#
# Usage: scripts/release-local.sh [--dry-run] [--no-web-gate]
#   --dry-run      build and run every gate, upload nothing
#   --no-web-gate  do not require the web-tests workflow to have passed on HEAD
#
# What it does, mirroring voice-core.yml:
#   1. builds the three assets with the same names as the workflow:
#        aarch64-apple-darwin-libvoice_core.dylib, x86_64-apple-darwin-libvoice_core.dylib (native/cross on Apple silicon),
#        x86_64-unknown-linux-gnu-libvoice_core.so (cargo-zigbuild; the core has no native dependencies, so zig's linker suffices)
#   2. gate: `cargo test --release` in zulip-voice/core, then nvim_zulip's main branch `tests/all.sh && tests/e2e/all.sh` against the new
#      aarch64 dylib (the workflow runs these against the Linux .so; the Linux .so is not run here), and the web-tests workflow run for
#      the last commit touching zulip-voice/** must have succeeded (it builds the core to wasm itself); the script waits for it.
#   3. `gh release upload voice-core-abi<N> ... --clobber`, and writes the commit into the release notes ("built from <sha>").
# Builds HEAD (in a temporary worktree; uncommitted edits are ignored), which must be pushed to origin/main; rustup targets x86_64-apple-darwin and x86_64-unknown-linux-gnu;
#   zig + cargo-zigbuild (`cargo install cargo-zigbuild`; zig from a ziglang.org tarball, since Homebrew builds LLVM from source on older macOS); nvim, ffmpeg, python3, curl, timeout; gh logged in.
#
# Interaction with CI: voice-core.yml still runs on push. Its publish job reads the sha in the release notes and skips the upload when
# that commit already contains the commit CI built (`git merge-base --is-ancestor`), so CI never clobbers a newer (or the same) local upload;
# if CI built a newer commit, it uploads as before.
#
# amh binaries (`latest`, binaries.yml) stay CI-only: amh links native-tls (OpenSSL) so a Linux cross-build here is not simple, and
# that workflow takes about 1.5 minutes anyway.
set -eu
dry=0; web_gate=1
for a in "$@"; do
    case $a in
    --dry-run) dry=1 ;;
    --no-web-gate) web_gate=0 ;;
    *) echo "unknown option $a"; exit 2 ;;
    esac
done
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
start=$(date +%s)

git fetch -q origin main
sha=$(git rev-parse HEAD)
git merge-base --is-ancestor "$sha" origin/main || { echo "HEAD $sha is not on origin/main: push first"; exit 1; }
for tool in cargo cargo-zigbuild zig nvim ffmpeg python3 curl timeout gh git; do command -v $tool >/dev/null || { echo "needs $tool"; exit 1; }; done

abi=$(sed -n 's/^pub const ABI: u32 = \([0-9]*\);/\1/p' zulip-voice/core/src/ffi.rs)
[ -n "$abi" ] || { echo "cannot read ABI from zulip-voice/core/src/ffi.rs"; exit 1; }
tag=voice-core-abi$abi
dist=$(mktemp -d)
echo "== $tag from $sha into $dist"

# Build from a pristine worktree of HEAD, so uncommitted edits in this checkout never reach a release; reuse this checkout's target dir as cache.
wt=$(mktemp -d)/src
git worktree add -q --detach "$wt" "$sha"
trap 'git -C "$root" worktree remove --force "$wt"' EXIT
export CARGO_TARGET_DIR="$root/zulip-voice/core/target"
# Ignore rustflags from ~/.cargo/config.toml (e.g. `-C target-cpu=native`, which breaks the x86_64 build and makes the arm64 one non-portable), like CI.
export CARGO_ENCODED_RUSTFLAGS=""
core=$CARGO_TARGET_DIR
(
    cd "$wt/zulip-voice/core"
    cargo test --release
    cargo build --release --target aarch64-apple-darwin
    cargo build --release --target x86_64-apple-darwin
    cargo zigbuild --release --target x86_64-unknown-linux-gnu.2.35   # glibc of ubuntu-22.04, where CI builds it
)
cp $core/aarch64-apple-darwin/release/libvoice_core.dylib "$dist/aarch64-apple-darwin-libvoice_core.dylib"
cp $core/x86_64-apple-darwin/release/libvoice_core.dylib "$dist/x86_64-apple-darwin-libvoice_core.dylib"
cp $core/x86_64-unknown-linux-gnu/release/libvoice_core.so "$dist/x86_64-unknown-linux-gnu-libvoice_core.so"
file "$dist"/*
built=$(date +%s)

nv=$(mktemp -d)
git clone -q --depth 1 https://github.com/SichangHe/nvim_zulip "$nv/nvim_zulip"
echo "== nvim suite against the new core"
(cd "$nv/nvim_zulip" && ZULIP_VOICE_CORE_LIB="$dist/aarch64-apple-darwin-libvoice_core.dylib" sh -c 'tests/all.sh && tests/e2e/all.sh')
rm -rf "$nv"
gated=$(date +%s)

if [ $web_gate -eq 1 ]; then
    # web-tests runs only on pushes touching zulip-voice/**, so the run that covers HEAD is the one of the last such commit.
    wsha=$(git log -1 --format=%H "$sha" -- zulip-voice .github/workflows/web-tests.yml)
    echo "== web-tests run for $wsha"
    while :; do
        line=$(gh run list -w web-tests.yml --commit "$wsha" --event push -L 1 --json status,conclusion --jq '.[0] | "\(.status) \(.conclusion)"')
        case $line in
        "completed success") break ;;
        completed*) echo "web-tests for $wsha: $line"; exit 1 ;;
        "") echo "no web-tests run for $wsha: use --no-web-gate if that is expected"; exit 1 ;;
        *) echo "web-tests: $line, waiting"; sleep 30 ;;
        esac
    done
fi

echo "times: build $((built - start))s, nvim gate $((gated - built))s, total $(( $(date +%s) - start ))s"
[ $dry -eq 1 ] && { echo "dry run: not uploading $dist/*"; exit 0; }
gh release view $tag >/dev/null 2>&1 || gh release create $tag --title "voice core, ABI $abi" --notes "Native library of zulip-voice/core for nvim_zulip." --prerelease
gh release upload $tag "$dist"/* --clobber
gh release edit $tag --notes "Native library of zulip-voice/core for nvim_zulip, built from $sha by scripts/release-local.sh."
echo "uploaded $tag from $sha"
