#!/usr/bin/env bash
set -euo pipefail

VERSION=""
CHECKSUMS=""
OUT_DIR=""

usage() {
  cat <<EOF
Usage: $0 --version <semver> --checksums <SHA256SUMS.txt> --out-dir <dir>

Renders Homebrew Casks/baixar.rb and Formula/baixar.rb from templates using
the SHA-256 hashes generated during a GitHub Release build.
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --version)
      VERSION="${2#v}"
      shift 2
      ;;
    --checksums)
      CHECKSUMS="$2"
      shift 2
      ;;
    --out-dir)
      OUT_DIR="$2"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Unknown argument: $1" >&2
      usage >&2
      exit 1
      ;;
  esac
done

if [[ -z "$VERSION" || -z "$CHECKSUMS" || -z "$OUT_DIR" ]]; then
  echo "Missing required arguments." >&2
  usage >&2
  exit 1
fi

if [[ ! -f "$CHECKSUMS" ]]; then
  echo "Checksums file not found: $CHECKSUMS" >&2
  exit 1
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
TMPL_ROOT="${REPO_ROOT}/packaging/homebrew"

lookup_sha() {
  local filename="$1"
  local hash
  hash="$(awk -v target="$filename" '{
    file = $2
    sub(/^\*/, "", file)
    if (file == target) {
      print $1
      exit
    }
  }' "$CHECKSUMS")"
  if [[ -z "$hash" ]]; then
    echo "Missing SHA-256 entry for ${filename} in ${CHECKSUMS}" >&2
    exit 1
  fi
  printf '%s' "$hash"
}

SHA_MACOS_APP_ARM64="$(lookup_sha "Baixar-v${VERSION}-macos-arm64.app.zip")"
SHA_MACOS_APP_X86_64="$(lookup_sha "Baixar-v${VERSION}-macos-x86_64.app.zip")"
SHA_MACOS_BIN_ARM64="$(lookup_sha "baixar-v${VERSION}-macos-arm64.tar.gz")"
SHA_MACOS_BIN_X86_64="$(lookup_sha "baixar-v${VERSION}-macos-x86_64.tar.gz")"
SHA_LINUX_BIN_X86_64="$(lookup_sha "baixar-v${VERSION}-linux-x86_64.tar.gz")"

mkdir -p "${OUT_DIR}/Casks" "${OUT_DIR}/Formula"

render_template() {
  local src="$1"
  local dst="$2"
  sed \
    -e "s|{{VERSION}}|${VERSION}|g" \
    -e "s|{{SHA256_MACOS_APP_ARM64}}|${SHA_MACOS_APP_ARM64}|g" \
    -e "s|{{SHA256_MACOS_APP_X86_64}}|${SHA_MACOS_APP_X86_64}|g" \
    -e "s|{{SHA256_MACOS_BIN_ARM64}}|${SHA_MACOS_BIN_ARM64}|g" \
    -e "s|{{SHA256_MACOS_BIN_X86_64}}|${SHA_MACOS_BIN_X86_64}|g" \
    -e "s|{{SHA256_LINUX_BIN_X86_64}}|${SHA_LINUX_BIN_X86_64}|g" \
    "$src" > "$dst"
}

render_template "${TMPL_ROOT}/Casks/baixar.rb.tmpl" "${OUT_DIR}/Casks/baixar.rb"
render_template "${TMPL_ROOT}/Formula/baixar.rb.tmpl" "${OUT_DIR}/Formula/baixar.rb"

echo "Rendered Homebrew files for Baixar v${VERSION} -> ${OUT_DIR}"
