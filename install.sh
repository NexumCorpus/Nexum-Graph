#!/usr/bin/env sh
set -eu

DEFAULT_RELEASE_BASE_URL="https://github.com/NexumCorpus/Nexum-Graph/releases"
DEFAULT_API_URL="https://api.github.com/repos/NexumCorpus/Nexum-Graph/releases/latest"

VERSION=""
INSTALL_DIR="${HOME}/.local/bin"
FORCE=0

usage() {
    cat <<'EOF'
Install Nexum Graph from GitHub Releases.

Usage:
  install.sh [--version X.Y.Z] [--install-dir PATH] [--force]

Options:
  --version X.Y.Z      Install a specific release instead of the latest release.
  --install-dir PATH   Install nex and nex-lsp into PATH.
  --force              Overwrite existing binaries in the install directory.
  -h, --help           Show this help.
EOF
}

fail() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

need_command() {
    command -v "$1" >/dev/null 2>&1 || fail "missing required command: $1"
}

download_file() {
    url="$1"
    destination="$2"
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL -H 'User-Agent: nexum-graph-installer' "$url" -o "$destination"
        return
    fi
    if command -v wget >/dev/null 2>&1; then
        wget -qO "$destination" "$url"
        return
    fi
    fail "missing downloader: install curl or wget"
}

normalize_version() {
    value="$1"
    normalized=$(printf '%s' "$value" | sed -E 's/^v([0-9]+\.[0-9]+\.[0-9]+)$/\1/;t;s/^([0-9]+\.[0-9]+\.[0-9]+)$/\1/;t;d')
    [ -n "$normalized" ] || fail "expected version like 0.1.0 or v0.1.0, got: $value"
    printf '%s\n' "$normalized"
}

fetch_latest_version() {
    release_base_url="${NEXUM_GRAPH_RELEASE_BASE_URL:-$DEFAULT_RELEASE_BASE_URL}"
    api_url="${NEXUM_GRAPH_API_URL:-$DEFAULT_API_URL}"

    if [ "$release_base_url" != "$DEFAULT_RELEASE_BASE_URL" ] && [ -z "${NEXUM_GRAPH_API_URL:-}" ]; then
        fail "version is required when NEXUM_GRAPH_RELEASE_BASE_URL is overridden"
    fi

    response_file="$1"
    download_file "$api_url" "$response_file"
    tag=$(sed -nE 's/.*"tag_name"[[:space:]]*:[[:space:]]*"v([0-9]+\.[0-9]+\.[0-9]+)".*/\1/p' "$response_file" | head -n 1)
    [ -n "$tag" ] || fail "could not determine latest release version from $api_url"
    printf '%s\n' "$tag"
}

resolve_target() {
    os_name=$(uname -s)
    arch_name=$(uname -m)

    case "$os_name" in
        Linux) os_part="unknown-linux-gnu" ;;
        Darwin) os_part="apple-darwin" ;;
        *) fail "unsupported operating system: $os_name" ;;
    esac

    case "$arch_name" in
        x86_64|amd64) arch_part="x86_64" ;;
        arm64|aarch64) arch_part="aarch64" ;;
        *) fail "unsupported architecture: $arch_name" ;;
    esac

    target="${arch_part}-${os_part}"
    case "$target" in
        x86_64-unknown-linux-gnu|x86_64-apple-darwin|aarch64-apple-darwin)
            printf '%s\n' "$target"
            ;;
        *)
            fail "unsupported platform: $target"
            ;;
    esac
}

archive_name_for_target() {
    version="$1"
    target="$2"
    printf 'nexum-graph-v%s-%s.tar.gz\n' "$version" "$target"
}

expected_checksum() {
    checksum_file="$1"
    asset_name="$2"
    checksum=$(awk -v name="$asset_name" '$2 == name { print $1 }' "$checksum_file")
    [ -n "$checksum" ] || fail "missing checksum entry for $asset_name"
    printf '%s\n' "$checksum"
}

actual_checksum() {
    file_path="$1"
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$file_path" | awk '{ print $1 }'
        return
    fi
    if command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$file_path" | awk '{ print $1 }'
        return
    fi
    fail "missing checksum tool: install sha256sum or shasum"
}

check_destination() {
    if [ -L "$1" ] || { [ -e "$1" ] && [ ! -f "$1" ]; }; then
        fail "expected a regular file at $1"
    fi
    if [ -e "$1" ] && [ "$FORCE" -ne 1 ]; then
        fail "refusing to overwrite $1 without --force"
    fi
}

while [ $# -gt 0 ]; do
    case "$1" in
        --version)
            [ $# -ge 2 ] || fail "--version requires a value"
            VERSION=$(normalize_version "$2")
            shift 2
            ;;
        --install-dir)
            [ $# -ge 2 ] || fail "--install-dir requires a value"
            INSTALL_DIR="$2"
            shift 2
            ;;
        --force)
            FORCE=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            fail "unknown argument: $1"
            ;;
    esac
done

need_command tar
[ -n "$INSTALL_DIR" ] || fail "install directory cannot be empty"
case "$INSTALL_DIR" in -*) INSTALL_DIR="./$INSTALL_DIR" ;; esac

tmp_dir=$(mktemp -d 2>/dev/null || mktemp -d -t nexum-graph-install)
stage=""
replacing=0
cleanup() {
    status=$?
    trap - EXIT HUP INT TERM
    keep=0
    if [ "$replacing" -eq 1 ]; then
        # A successful rename removed the staged file. Restore just those names.
        for name in nex nex-lsp; do
            [ -e "$stage/$name" ] && continue
            if [ -f "$stage/old-$name" ]; then
                mv -f "$stage/old-$name" "$INSTALL_DIR/$name" || keep=1
            else
                rm -f "$INSTALL_DIR/$name" || keep=1
            fi
        done
    fi
    if [ "$keep" -eq 1 ]; then
        printf 'error: rollback incomplete. Recover the previous binaries from %s\n' "$stage" >&2
    elif [ -n "$stage" ]; then
        rm -rf "$stage"
    fi
    rm -rf "$tmp_dir"
    exit "$status"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

release_base_url=${NEXUM_GRAPH_RELEASE_BASE_URL:-$DEFAULT_RELEASE_BASE_URL}
release_base_url=$(printf '%s' "$release_base_url" | sed 's:/*$::')

if [ -z "$VERSION" ]; then
    VERSION=$(fetch_latest_version "$tmp_dir/latest-release.json")
fi

VERSION=$(normalize_version "$VERSION")
TAG="v$VERSION"
TARGET=$(resolve_target)
ARCHIVE_NAME=$(archive_name_for_target "$VERSION" "$TARGET")

CHECKSUM_URL="$release_base_url/download/$TAG/SHA256SUMS.txt"
ARCHIVE_URL="$release_base_url/download/$TAG/$ARCHIVE_NAME"

CHECKSUM_FILE="$tmp_dir/SHA256SUMS.txt"
ARCHIVE_FILE="$tmp_dir/$ARCHIVE_NAME"
EXTRACT_DIR="$tmp_dir/extract"

mkdir -p "$EXTRACT_DIR"
download_file "$CHECKSUM_URL" "$CHECKSUM_FILE"
download_file "$ARCHIVE_URL" "$ARCHIVE_FILE"

EXPECTED_CHECKSUM=$(expected_checksum "$CHECKSUM_FILE" "$ARCHIVE_NAME")
ACTUAL_CHECKSUM=$(actual_checksum "$ARCHIVE_FILE")
[ "$EXPECTED_CHECKSUM" = "$ACTUAL_CHECKSUM" ] || fail "checksum mismatch for $ARCHIVE_NAME"

tar -xzf "$ARCHIVE_FILE" -C "$EXTRACT_DIR"
BUNDLE_ROOT=$(find "$EXTRACT_DIR" -mindepth 1 -maxdepth 1 -type d | head -n 1)
[ -n "$BUNDLE_ROOT" ] || fail "release archive did not contain a bundle directory"

mkdir -p "$INSTALL_DIR"
# A single staging directory serializes installers and keeps renames local.
(umask 077; mkdir "$INSTALL_DIR/.nex-install") ||
    fail "cannot stage install. Check for an active or interrupted install in $INSTALL_DIR/.nex-install"
stage="$INSTALL_DIR/.nex-install"
for name in nex nex-lsp; do
    [ -f "$BUNDLE_ROOT/$name" ] && [ ! -L "$BUNDLE_ROOT/$name" ] ||
        fail "missing or invalid binary in archive: $name"
    check_destination "$INSTALL_DIR/$name"
done

for name in nex nex-lsp; do
    cp "$BUNDLE_ROOT/$name" "$stage/$name"
    chmod 755 "$stage/$name"
    reported=$("$stage/$name" --version </dev/null) || fail "$name --version failed"
    [ "$reported" = "$name $VERSION" ] || fail "expected '$name $VERSION', got '$reported'"
    if [ -f "$INSTALL_DIR/$name" ]; then
        cp -p "$INSTALL_DIR/$name" "$stage/old-$name"
    fi
done

replacing=1
for name in nex nex-lsp; do
    check_destination "$INSTALL_DIR/$name"
    mv -f "$stage/$name" "$INSTALL_DIR/$name"
done
replacing=0

printf 'Installed nex and nex-lsp v%s to %s\n' "$VERSION" "$INSTALL_DIR"

case ":${PATH:-}:" in
    *":$INSTALL_DIR:"*) ;;
    *)
        printf 'Add %s to PATH, for example:\n' "$INSTALL_DIR"
        printf '  export PATH="%s:$PATH"\n' "$INSTALL_DIR"
        ;;
esac
