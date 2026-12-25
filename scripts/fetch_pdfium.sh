#!/bin/sh
set -eu

PDFIUM_VERSION="chromium/8230"
SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd)
BIN_DIR="$REPO_ROOT/bin"

manifest_entry() {
    case "$1" in
        win-x64) echo "pdfium-win-x64.tgz pdfium.dll bin/pdfium.dll 87e9e231c61305fb571cd18e2fa19f9d95a2f3604bd2214a82153da9bfaebdfa" ;;
        win-arm64) echo "pdfium-win-arm64.tgz pdfium.dll bin/pdfium.dll 30d2aa5c8f29a75bb3cb4c722c41231b4c81eb0712125f1fc36a19d08e6d5fe9" ;;
        linux-x64) echo "pdfium-linux-x64.tgz libpdfium.so lib/libpdfium.so c6574db9540041abed514ec5ab51a764a281b9c36bee764b81397ac39ead63a8" ;;
        linux-arm64) echo "pdfium-linux-arm64.tgz libpdfium.so lib/libpdfium.so 2aa7b6864f8640a3d529ccbb9658c57c43a95eb311e0e6eafcf663dd44ae5842" ;;
        mac-x64) echo "pdfium-mac-x64.tgz libpdfium.dylib lib/libpdfium.dylib 2904d29403216a75542c0aa4e3a93854962f46d1ec5cbbc1dac4dd5a4c817a0d" ;;
        mac-arm64) echo "pdfium-mac-arm64.tgz libpdfium.dylib lib/libpdfium.dylib ff40366e606f1e8fc60a1bc263794f386ec6ce0c891f714d87f2e7c38e324110" ;;
        *) echo "Unsupported platform key: $1" >&2; exit 1 ;;
    esac
}

if [ "${1:-}" = "--verify-manifest" ]; then
    for key in win-x64 win-arm64 linux-x64 linux-arm64 mac-x64 mac-arm64; do
        set -- $(manifest_entry "$key")
        printf '[ok] %s (%s): %s sha256=%s\n' "$key" "$PDFIUM_VERSION" "$1" "$4"
    done
    exit 0
fi

compute_sha256() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print tolower($1)}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | awk '{print tolower($1)}'
    else
        echo "Missing sha256sum or shasum utility" >&2
        exit 1
    fi
}

OS_NAME=$(uname -s)
ARCH_NAME=$(uname -m)

case "$OS_NAME" in
    Linux*) OS_KEY="linux" ;;
    Darwin*) OS_KEY="mac" ;;
    MINGW*|MSYS*|CYGWIN*) OS_KEY="win" ;;
    *) echo "Unsupported OS: $OS_NAME" >&2; exit 1 ;;
esac

case "$ARCH_NAME" in
    x86_64|amd64) ARCH_KEY="x64" ;;
    aarch64|arm64) ARCH_KEY="arm64" ;;
    *) echo "Unsupported architecture: $ARCH_NAME" >&2; exit 1 ;;
esac

PLATFORM_KEY="${OS_KEY}-${ARCH_KEY}"
set -- $(manifest_entry "$PLATFORM_KEY")
ARCHIVE_NAME="$1"
LIB_NAME="$2"
REL_PATH="$3"
EXPECTED_SHA="$4"

mkdir -p "$BIN_DIR"
TARGET_LIB="$BIN_DIR/$LIB_NAME"
STAMP_FILE="$BIN_DIR/$LIB_NAME.sha256"

if [ -f "$TARGET_LIB" ] && [ -f "$STAMP_FILE" ]; then
    RECORDED_SHA=$(tr -d ' \r\n' < "$STAMP_FILE")
    if [ "$RECORDED_SHA" = "$EXPECTED_SHA" ]; then
        printf '[ok] Verified PDFium library already present at %s (%s)\n' "$TARGET_LIB" "$PDFIUM_VERSION"
        exit 0
    fi
fi

TMP_DIR=$(mktemp -d)
trap 'rm -rf "$TMP_DIR"' EXIT INT TERM
ARCHIVE_PATH="$TMP_DIR/$ARCHIVE_NAME"
EXTRACT_DIR="$TMP_DIR/extract"
mkdir -p "$EXTRACT_DIR"

ARCHIVE_URL="https://github.com/bblanchon/pdfium-binaries/releases/download/$PDFIUM_VERSION/$ARCHIVE_NAME"
printf 'Downloading %s ...\n' "$ARCHIVE_URL"
curl -fsSL "$ARCHIVE_URL" -o "$ARCHIVE_PATH"

ACTUAL_SHA=$(compute_sha256 "$ARCHIVE_PATH")
if [ "$ACTUAL_SHA" != "$EXPECTED_SHA" ]; then
    printf 'SHA-256 verification failed for %s: expected %s, got %s\n' "$ARCHIVE_NAME" "$EXPECTED_SHA" "$ACTUAL_SHA" >&2
    exit 1
fi

tar -xzf "$ARCHIVE_PATH" -C "$EXTRACT_DIR"
TMP_TARGET="$TARGET_LIB.tmp"
cp "$EXTRACT_DIR/$REL_PATH" "$TMP_TARGET"
mv "$TMP_TARGET" "$TARGET_LIB"
printf '%s\n' "$EXPECTED_SHA" > "$STAMP_FILE"
printf '[ok] Installed SHA-256 verified %s (%s, %s) -> %s\n' "$LIB_NAME" "$PLATFORM_KEY" "$PDFIUM_VERSION" "$TARGET_LIB"