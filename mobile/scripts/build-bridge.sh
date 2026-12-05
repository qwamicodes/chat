#!/bin/sh
# Build the Rust bridge for iPhone and the simulator, as ChatBridge.xcframework.
# Run before opening the Xcode project, and again whenever mobile/bridge changes.
#
# cargo regenerates bridge/include/chat_bridge.h from src/lib.rs (bridge/build.rs,
# cbindgen), so the header that goes into the xcframework always matches the library.
# If that changes the committed header, this says so loudly: commit it with the Rust
# change. `--check` (for CI) fails instead when the committed header was stale.
set -eu
cd "$(dirname "$0")/.."
check=0
if [ "${1:-}" = "--check" ]; then check=1; fi

header=bridge/include/chat_bridge.h
before=$(cat "$header")

export IPHONEOS_DEPLOYMENT_TARGET=17.0
rustup target add aarch64-apple-ios aarch64-apple-ios-sim >/dev/null
(cd bridge && cargo build --release --target aarch64-apple-ios && cargo build --release --target aarch64-apple-ios-sim)

if [ "$(cat "$header")" != "$before" ]; then
  echo "" >&2
  echo "!!! $header was out of date with bridge/src/lib.rs and has been regenerated." >&2
  echo "!!! Commit the new header along with your Rust change." >&2
  git diff --stat -- "$header" >&2 || true
  echo "" >&2
  if [ "$check" = 1 ]; then exit 1; fi
fi

rm -rf ChatBridge.xcframework
xcodebuild -create-xcframework \
  -library bridge/target/aarch64-apple-ios/release/libchat_bridge.a -headers bridge/include \
  -library bridge/target/aarch64-apple-ios-sim/release/libchat_bridge.a -headers bridge/include \
  -output ChatBridge.xcframework

# The Xcode project's "Check ChatBridge header" phase compares these slices against
# bridge/include; make sure what we just packaged is the generated header.
for slice in ios-arm64 ios-arm64-simulator; do
  if ! cmp -s "$header" "ChatBridge.xcframework/$slice/Headers/chat_bridge.h"; then
    echo "error: ChatBridge.xcframework/$slice/Headers/chat_bridge.h differs from $header" >&2
    exit 1
  fi
done
echo "Built mobile/ChatBridge.xcframework"
