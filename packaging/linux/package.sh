#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
APP_ID="pi-coding-agent-desktop"
BINARY="${1:-${ROOT_DIR}/target/release/${APP_ID}}"
OUT_DIR="${2:-${ROOT_DIR}/dist}"
FORMATS="${PACKAGE_FORMATS:-deb,rpm,arch}"

if [[ "${BINARY}" != /* ]]; then
  BINARY="${ROOT_DIR}/${BINARY}"
fi
if [[ "${OUT_DIR}" != /* ]]; then
  OUT_DIR="${ROOT_DIR}/${OUT_DIR}"
fi
if [[ ! -f "${BINARY}" ]]; then
  echo "Release binary not found: ${BINARY}" >&2
  exit 1
fi
if ! command -v nfpm >/dev/null 2>&1; then
  echo "nfpm is required to build Linux packages" >&2
  exit 1
fi

VERSION="$(
  awk -F'"' '
    /^\[package\]/ { in_package = 1; next }
    /^\[/ { in_package = 0 }
    in_package && /^version[[:space:]]*=/ { print $2; exit }
  ' "${ROOT_DIR}/Cargo.toml"
)"
if [[ -z "${VERSION}" ]]; then
  echo "Unable to read package version from Cargo.toml" >&2
  exit 1
fi

sed_escape() {
  printf '%s' "$1" | sed -e 's/[\\&|]/\\&/g'
}

WORK_DIR="$(mktemp -d)"
trap 'rm -rf "${WORK_DIR}"' EXIT
NFPM_CONFIG="${WORK_DIR}/nfpm.yaml"
sed \
  -e "s|@@VERSION@@|$(sed_escape "${VERSION}")|g" \
  -e "s|@@BINARY@@|$(sed_escape "${BINARY}")|g" \
  -e "s|@@ROOT_DIR@@|$(sed_escape "${ROOT_DIR}")|g" \
  "${ROOT_DIR}/packaging/linux/nfpm.yaml" > "${NFPM_CONFIG}"
mkdir -p "${OUT_DIR}"

IFS=',' read -ra requested <<< "${FORMATS}"
for format in "${requested[@]}"; do
  case "${format// /}" in
    deb)
      packager="deb"
      target="${OUT_DIR}/${APP_ID}-${VERSION}-linux-x86_64.deb"
      ;;
    rpm)
      packager="rpm"
      target="${OUT_DIR}/${APP_ID}-${VERSION}-linux-x86_64.rpm"
      ;;
    arch|archlinux)
      packager="archlinux"
      target="${OUT_DIR}/${APP_ID}-${VERSION}-linux-x86_64.pkg.tar.zst"
      ;;
    *)
      echo "Unknown package format: ${format}" >&2
      exit 1
      ;;
  esac
  nfpm package \
    --config "${NFPM_CONFIG}" \
    --packager "${packager}" \
    --target "${target}"
done

echo "Linux packages written to ${OUT_DIR}"
