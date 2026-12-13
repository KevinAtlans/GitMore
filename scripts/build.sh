#!/usr/bin/env bash
# One-shot build & package script for Linux / macOS.
#
# On Windows use build.bat instead: it prepares the MSVC environment, which this
# script cannot do (a POSIX shell has no way to import the VS dev environment).
#
# Usage:
#   ./scripts/build.sh              # release build + tar.gz
#   ./scripts/build.sh debug        # debug build
#   NO_TESTS=1 ./scripts/build.sh   # skip unit tests
#   NO_ARCHIVE=1 ./scripts/build.sh # stage only, no tarball

set -euo pipefail

PROFILE="${1:-release}"
case "$PROFILE" in
  release|debug) ;;
  *) echo "unknown profile: $PROFILE (expected release|debug)" >&2; exit 2 ;;
esac

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

step() { printf '\n==> %s\n' "$1"; }
note() { printf '    [info] %s\n' "$1"; }
ok()   { printf '    [ok]   %s\n' "$1"; }
fail() { printf '\n[FAILED] %s\n' "$1" >&2; shift; for l in "$@"; do printf '         %s\n' "$l" >&2; done; exit 1; }

case "$(uname -s)" in
  MINGW*|MSYS*|CYGWIN*)
    fail "this script is for Linux/macOS." \
         "On Windows run: build.bat" \
         "(a POSIX shell cannot import the MSVC dev environment)"
    ;;
esac

step "Checking Rust toolchain"
if ! command -v cargo >/dev/null 2>&1; then
  if [ -x "$HOME/.cargo/bin/cargo" ]; then
    PATH="$HOME/.cargo/bin:$PATH"
  else
    fail "cargo not found." "Install Rust: https://rustup.rs"
  fi
fi
ok "$(cargo --version)"
ok "$(rustc --version)"

# 平台后缀：与 Windows 脚本保持一致，便于跨平台发布同一套命名。
TRIPLE="$(rustc -vV | awk '/^host:/ {print $2}')"
ARCH=x64
case "$TRIPLE" in
  aarch64*) ARCH=arm64 ;;
  i686*)    ARCH=x86 ;;
  armv7*)   ARCH=arm ;;
esac
case "$TRIPLE" in
  *darwin*) PLATFORM="macos-$ARCH" ;;
  *linux*)  PLATFORM="linux-$ARCH" ;;
  *)        PLATFORM="$TRIPLE" ;;
esac
ok "target: $TRIPLE ($PLATFORM)"

# 依赖的系统库缺失时，链接阶段才会报错；这里提前提示常见 Linux 依赖。
case "$TRIPLE" in
  *linux*)
    note "Linux build needs: libxkbcommon-dev libxcb-render0-dev libssl-dev (keyring/secret-service)"
    ;;
esac

PKG_NAME="$(awk -F'"' '/^[[:space:]]*name[[:space:]]*=/ {print $2; exit}' "$REPO_ROOT/Cargo.toml")"
PKG_VERSION="$(awk -F'"' '/^[[:space:]]*version[[:space:]]*=/ {print $2; exit}' "$REPO_ROOT/Cargo.toml")"
[ -n "$PKG_NAME" ] && [ -n "$PKG_VERSION" ] || fail "cannot read name/version from Cargo.toml"
note "package: $PKG_NAME $PKG_VERSION"

step "Building"
BUILD_ARGS=(build)
if [ "$PROFILE" = "release" ]; then BUILD_ARGS+=(--release); fi
if [ -f "$REPO_ROOT/Cargo.lock" ]; then BUILD_ARGS+=(--locked); fi
( cd "$REPO_ROOT" && cargo "${BUILD_ARGS[@]}" ) \
  || fail "cargo build failed." "Scroll up for the first compiler error; that is the one to fix."

if [ "${NO_TESTS:-0}" != "1" ]; then
  step "Running tests"
  TEST_ARGS=(test)
  if [ "$PROFILE" = "release" ]; then TEST_ARGS+=(--release); fi
  ( cd "$REPO_ROOT" && cargo "${TEST_ARGS[@]}" ) || fail "cargo test failed."
else
  note "tests skipped (NO_TESTS=1)"
fi

step "Staging package"
OUT_DIR="$REPO_ROOT/target/$PROFILE"
EXE="$PKG_NAME"
[ -f "$OUT_DIR/$EXE" ] || fail "executable not found: $OUT_DIR/$EXE" \
  "Check that Cargo.toml still declares a binary target with this name."

FOLDER="$PKG_NAME-$PKG_VERSION-$PLATFORM"
STAGE="$REPO_ROOT/dist/$FOLDER"
rm -rf "$STAGE"
mkdir -p "$STAGE"
cp "$OUT_DIR/$EXE" "$STAGE/"
for extra in config.toml.example README.md; do
  if [ -f "$REPO_ROOT/$extra" ]; then cp "$REPO_ROOT/$extra" "$STAGE/"; fi
done

COMMIT="$(git -C "$REPO_ROOT" rev-parse --short HEAD 2>/dev/null || echo unknown)"
DIRTY=""
if [ -n "$(git -C "$REPO_ROOT" status --porcelain 2>/dev/null)" ]; then DIRTY="-dirty"; fi

{
  echo "name: $PKG_NAME"
  echo "version: $PKG_VERSION"
  echo "commit: $COMMIT$DIRTY"
  echo "target: $TRIPLE"
  echo "profile: $PROFILE"
  echo "rustc: $(rustc -V)"
  echo "built_at: $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "built_on: $(uname -srm)"
} > "$STAGE/VERSION.txt"
ok "staged: $STAGE"

ARCHIVE=""
if [ "${NO_ARCHIVE:-0}" != "1" ]; then
  step "Creating archive"
  # 用 tar.gz 而不是 zip：Linux/macOS 上 zip 不保证存在，tar 一定有。
  ARCHIVE="$REPO_ROOT/dist/$FOLDER.tar.gz"
  rm -f "$ARCHIVE"
  ( cd "$REPO_ROOT/dist" && tar -czf "$ARCHIVE" "$FOLDER" )
  ok "archive: $ARCHIVE"
else
  note "archive skipped (NO_ARCHIVE=1)"
fi

step "Summary"
BYTES="$(wc -c < "$OUT_DIR/$EXE" | tr -d ' ')"
printf '    exe        %s  (%s MB)\n' "$OUT_DIR/$EXE" "$(awk -v b="$BYTES" 'BEGIN{printf "%.2f", b/1048576}')"
printf '    commit     %s%s\n' "$COMMIT" "$DIRTY"
if [ -n "$ARCHIVE" ]; then
  printf '    archive    %s\n' "$ARCHIVE"
  if command -v sha256sum >/dev/null 2>&1; then
    printf '    sha256     %s\n' "$(sha256sum "$ARCHIVE" | awk '{print $1}')"
  elif command -v shasum >/dev/null 2>&1; then
    printf '    sha256     %s\n' "$(shasum -a 256 "$ARCHIVE" | awk '{print $1}')"
  fi
fi
printf '\nDone.\n'
