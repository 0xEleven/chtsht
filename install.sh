#!/bin/sh
# chtsht one-line installer & updater (no git clone or Rust toolchain required).
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/0xEleven/chtsht/main/install.sh | sh
# Optional env vars:
#   CHTSHT_VERSION=v1.1.0       Install a specific release tag instead of latest
#   CHTSHT_INSTALL_DIR=/path    Override install directory (default: ~/.local/bin)

set -eu

REPO="0xEleven/chtsht"
INSTALL_DIR="${CHTSHT_INSTALL_DIR:-$HOME/.local/bin}"

need_cmd() {
    if ! command -v "$1" >/dev/null 2>&1; then
        echo "Error: required command '$1' not found." >&2
        exit 1
    fi
}

detect_target() {
    os="$(uname -s)"
    arch="$(uname -m)"

    case "$os" in
        Linux)  os_part="unknown-linux-gnu" ;;
        Darwin) os_part="apple-darwin" ;;
        *)
            echo "Error: unsupported OS '$os'. Try: cargo install --git https://github.com/$REPO.git" >&2
            exit 1
            ;;
    esac

    case "$arch" in
        x86_64|amd64)  arch_part="x86_64" ;;
        aarch64|arm64) arch_part="aarch64" ;;
        *)
            echo "Error: unsupported architecture '$arch'. Try: cargo install --git https://github.com/$REPO.git" >&2
            exit 1
            ;;
    esac

    echo "${arch_part}-${os_part}"
}

verify_sha256() {
    file="$1"
    expected="$2"
    if command -v sha256sum >/dev/null 2>&1; then
        actual="$(sha256sum "$file" | awk '{print $1}')"
    elif command -v shasum >/dev/null 2>&1; then
        actual="$(shasum -a 256 "$file" | awk '{print $1}')"
    else
        echo "Warning: neither sha256sum nor shasum found; skipping checksum verification." >&2
        return 0
    fi

    if [ "$actual" != "$expected" ]; then
        echo "Error: SHA-256 checksum mismatch!" >&2
        echo "  expected: $expected" >&2
        echo "  actual:   $actual" >&2
        exit 1
    fi
}

main() {
    need_cmd curl
    need_cmd tar

    target="$(detect_target)"

    if [ -n "${CHTSHT_VERSION:-}" ]; then
        tag="$CHTSHT_VERSION"
        case "$tag" in
            v*) ;;
            *) tag="v$tag" ;;
        esac
    else
        echo "Checking latest chtsht release..."
        tag="$(curl -fsSL "https://api.github.com/repos/$REPO/releases/latest" \
            | sed -n 's/.*"tag_name":[[:space:]]*"\([^"]*\)".*/\1/p' \
            | head -n 1)"
        if [ -z "$tag" ]; then
            echo "Error: could not resolve latest release tag from GitHub." >&2
            echo "Fallback (requires Rust): cargo install --git https://github.com/$REPO.git --force" >&2
            exit 1
        fi
    fi

    archive="chtsht-${tag}-${target}.tar.gz"
    base_url="https://github.com/$REPO/releases/download/${tag}"

    tmpdir="$(mktemp -d)"
    trap 'rm -rf "$tmpdir"' EXIT INT TERM

    echo "Downloading ${archive}..."
    curl -fsSL "${base_url}/${archive}" -o "${tmpdir}/${archive}"

    if curl -fsSL "${base_url}/SHA256SUMS.txt" -o "${tmpdir}/SHA256SUMS.txt" 2>/dev/null; then
        expected="$(awk -v f="${archive}" '$2 == f || $2 == "*" f { print $1; exit }' "${tmpdir}/SHA256SUMS.txt")"
        if [ -n "$expected" ]; then
            verify_sha256 "${tmpdir}/${archive}" "$expected"
            echo "SHA-256 checksum verified."
        fi
    fi

    tar -xzf "${tmpdir}/${archive}" -C "$tmpdir"
    bin_path="$(find "$tmpdir" -type f -name chtsht | head -n 1)"
    if [ -z "$bin_path" ]; then
        echo "Error: extracted archive did not contain 'chtsht' binary." >&2
        exit 1
    fi

    mkdir -p "$INSTALL_DIR"
    tmp_dest="${INSTALL_DIR}/.chtsht.install.tmp"
    cp "$bin_path" "$tmp_dest"
    chmod 755 "$tmp_dest"
    mv -f "$tmp_dest" "${INSTALL_DIR}/chtsht"

    echo "Installed chtsht ${tag} -> ${INSTALL_DIR}/chtsht"

    if [ -f "${XDG_CONFIG_HOME:-$HOME/.config}/chtsht/repos.toml" ]; then
        "${INSTALL_DIR}/chtsht" sources merge-defaults >/dev/null 2>&1 || true
    fi

    case ":${PATH}:" in
        *":${INSTALL_DIR}:"*) ;;
        *)
            echo ""
            echo "Note: ${INSTALL_DIR} is not in your PATH. Add it with:"
            echo "  export PATH=\"${INSTALL_DIR}:\$PATH\""
            ;;
    esac

    echo "Done! In the future you can update anytime with: chtsht update"
}

main "$@"
