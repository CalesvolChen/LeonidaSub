#!/bin/sh
set -eu

REPO="Rakanrkk/LeonidaSub"
YES=0
JSON=0
LANGS=""
PREFIX=""
MODS_FOLDER=""
NO_POLICE=0
UNINSTALL=0
PURGE=0
CHECK=0

usage() {
    cat <<'EOF'
Usage: install.sh [OPTIONS]

Options:
  --yes, -y               Non-interactive mode
  --lang <locale,...>     Community subtitle locales to fetch (e.g. ko,ru,zh-Hant)
  --prefix <dir>          Wine/Proton prefix path
  --mods-folder <dir>     Explicit mods or PengVIn mods folder
  --no-police             Skip police scanner database
  --uninstall             Uninstall LeonidaSub
  --purge                 Also remove settings, logs, and subtitle database (requires --uninstall)
  --check                 Dry-run uninstall without modifying files (requires --uninstall)
  --json                  Emit JSON output from leonidasub-pack
  -h, --help              Show this help
EOF
}

require_cmd() {
    if ! command -v "$1" >/dev/null 2>&1; then
        echo "Required tool not found: $1" >&2
        exit 1
    fi
}

is_sha256() {
    case "$1" in
        *[!0-9a-f]*|'') return 1 ;;
    esac
    [ "${#1}" -eq 64 ]
}

verify_sha256() {
    file="$1"
    sums="$2"
    asset="$3"
    expected="$(awk -v name="$asset" '{ sub(/\r$/, ""); if ($2 == name || $2 == "*" name) { print $1; exit } }' "$sums" | tr -d '\r' | tr 'A-F' 'a-f')"
    [ -n "$expected" ] || { echo "Checksum entry missing for $asset" >&2; exit 1; }
    is_sha256 "$expected" || { echo "Invalid SHA-256 format for $asset in checksum file" >&2; exit 1; }
    if command -v sha256sum >/dev/null 2>&1; then
        actual="$(sha256sum "$file" | awk '{print $1}' | tr -d '\r' | tr 'A-F' 'a-f')"
    elif command -v shasum >/dev/null 2>&1; then
        actual="$(shasum -a 256 "$file" | awk '{print $1}' | tr -d '\r' | tr 'A-F' 'a-f')"
    else
        echo "Neither sha256sum nor shasum found; cannot verify download." >&2
        exit 1
    fi
    is_sha256 "$actual" || { echo "Invalid computed SHA-256 for $asset" >&2; exit 1; }
    [ "$actual" = "$expected" ] || { echo "SHA-256 mismatch for $asset" >&2; exit 1; }
}

while [ $# -gt 0 ]; do
    case "$1" in
        --yes|-y) YES=1 ;;
        --json) JSON=1 ;;
        --no-police) NO_POLICE=1 ;;
        --uninstall) UNINSTALL=1 ;;
        --purge) PURGE=1 ;;
        --check) CHECK=1 ;;
        --lang)
            shift
            [ $# -gt 0 ] && [ -n "$1" ] || { echo "Missing value for --lang" >&2; exit 2; }
            case "$1" in -*) echo "Invalid value for --lang: $1" >&2; exit 2 ;; esac
            LANGS="$1"
            ;;
        --lang=*)
            val="${1#--lang=}"
            [ -n "$val" ] || { echo "Missing value for --lang" >&2; exit 2; }
            case "$val" in -*) echo "Invalid value for --lang: $val" >&2; exit 2 ;; esac
            LANGS="$val"
            ;;
        --prefix)
            shift
            [ $# -gt 0 ] && [ -n "$1" ] || { echo "Missing value for --prefix" >&2; exit 2; }
            case "$1" in -*) echo "Invalid value for --prefix: $1" >&2; exit 2 ;; esac
            PREFIX="$1"
            ;;
        --prefix=*)
            val="${1#--prefix=}"
            [ -n "$val" ] || { echo "Missing value for --prefix" >&2; exit 2; }
            case "$val" in -*) echo "Invalid value for --prefix: $val" >&2; exit 2 ;; esac
            PREFIX="$val"
            ;;
        --mods-folder)
            shift
            [ $# -gt 0 ] && [ -n "$1" ] || { echo "Missing value for --mods-folder" >&2; exit 2; }
            case "$1" in -*) echo "Invalid value for --mods-folder: $1" >&2; exit 2 ;; esac
            MODS_FOLDER="$1"
            ;;
        --mods-folder=*)
            val="${1#--mods-folder=}"
            [ -n "$val" ] || { echo "Missing value for --mods-folder" >&2; exit 2; }
            case "$val" in -*) echo "Invalid value for --mods-folder: $val" >&2; exit 2 ;; esac
            MODS_FOLDER="$val"
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "Unknown option: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
    shift
done

if [ "$UNINSTALL" -eq 0 ]; then
    if [ "$PURGE" -eq 1 ] || [ "$CHECK" -eq 1 ]; then
        echo "--purge and --check require --uninstall" >&2
        exit 2
    fi
else
    if [ -n "$LANGS" ] || [ "$NO_POLICE" -eq 1 ]; then
        echo "--lang and --no-police cannot be combined with --uninstall" >&2
        exit 2
    fi
fi

OS="$(uname -s)"
ARCH="$(uname -m)"
SCRIPT_DIR=""
if [ -n "${0:-}" ] && [ -f "$0" ]; then
    SCRIPT_DIR="$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)"
fi

if [ -n "$PREFIX" ]; then
    export WINEPREFIX="$PREFIX"
fi

PACK_BIN=""
if [ "$UNINSTALL" -eq 1 ]; then
    if [ -n "$SCRIPT_DIR" ] && [ -x "$SCRIPT_DIR/leonidasub-pack" ]; then
        PACK_BIN="$SCRIPT_DIR/leonidasub-pack"
    elif [ -n "$MODS_FOLDER" ] && [ -x "$MODS_FOLDER/leonidasub-pack" ]; then
        PACK_BIN="$MODS_FOLDER/leonidasub-pack"
    elif [ -n "$MODS_FOLDER" ] && [ -x "$MODS_FOLDER/leonidasub/leonidasub-pack" ]; then
        PACK_BIN="$MODS_FOLDER/leonidasub/leonidasub-pack"
    elif command -v leonidasub-pack >/dev/null 2>&1; then
        PACK_BIN="$(command -v leonidasub-pack)"
    fi
else
    if [ -n "$SCRIPT_DIR" ] && [ -x "$SCRIPT_DIR/leonidasub-pack" ] \
        && { [ -f "$SCRIPT_DIR/LeonidaSub.asi" ] || [ -f "$SCRIPT_DIR/pengvin/leonidasub/libleonidasub_pengvin.so" ]; }; then
        PACK_BIN="$SCRIPT_DIR/leonidasub-pack"
    fi
fi

TMP_DIR=""
cleanup() {
    if [ -n "$TMP_DIR" ] && [ -d "$TMP_DIR" ]; then
        rm -rf "$TMP_DIR"
    fi
}
trap cleanup EXIT INT TERM

if [ -z "$PACK_BIN" ]; then
    require_cmd curl
    TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/leonidasub-install.XXXXXX")"
    BASE_URL="${LEONIDASUB_RELEASE_BASE_URL:-https://github.com/${REPO}/releases/latest/download}"
    SUMS_FILE="$TMP_DIR/SHA256SUMS.txt"
    case "$OS:$ARCH" in
        Linux:x86_64)
            require_cmd tar
            ASSET="LeonidaSub-linux-x64.tar.gz"
            curl -fsSL --connect-timeout 15 --max-time 300 --retry 3 --retry-delay 2 "${BASE_URL}/${ASSET}" -o "$TMP_DIR/$ASSET"
            curl -fsSL --connect-timeout 15 --max-time 300 --retry 3 --retry-delay 2 "${BASE_URL}/SHA256SUMS.txt" -o "$SUMS_FILE"
            verify_sha256 "$TMP_DIR/$ASSET" "$SUMS_FILE" "$ASSET"
            tar -xzf "$TMP_DIR/$ASSET" -C "$TMP_DIR"
            PACK_BIN="$TMP_DIR/leonidasub-pack"
            ;;
        Darwin:arm64|Darwin:aarch64)
            require_cmd unzip
            ASSET="LeonidaSub-macos-arm64.zip"
            curl -fsSL --connect-timeout 15 --max-time 300 --retry 3 --retry-delay 2 "${BASE_URL}/${ASSET}" -o "$TMP_DIR/$ASSET"
            curl -fsSL --connect-timeout 15 --max-time 300 --retry 3 --retry-delay 2 "${BASE_URL}/SHA256SUMS.txt" -o "$SUMS_FILE"
            verify_sha256 "$TMP_DIR/$ASSET" "$SUMS_FILE" "$ASSET"
            unzip -q "$TMP_DIR/$ASSET" -d "$TMP_DIR"
            PACK_BIN="$TMP_DIR/leonidasub-pack"
            ;;
        *)
            echo "Unsupported platform for install.sh: ${OS}/${ARCH}" >&2
            exit 1
            ;;
    esac
    chmod +x "$PACK_BIN"
fi

if [ "$UNINSTALL" -eq 1 ]; then
    set -- uninstall
    if [ -n "$MODS_FOLDER" ]; then
        set -- "$@" "$MODS_FOLDER"
    fi
    if [ "$PURGE" -eq 1 ]; then
        set -- "$@" --purge
    fi
    if [ "$CHECK" -eq 1 ]; then
        set -- "$@" --check
    fi
    if [ "$YES" -eq 1 ]; then
        set -- "$@" --yes
    fi
    if [ "$JSON" -eq 1 ]; then
        set -- "$@" --json
    fi
else
    set -- install
    if [ -n "$MODS_FOLDER" ]; then
        set -- "$@" "$MODS_FOLDER"
    fi
    if [ "$YES" -eq 1 ]; then
        set -- "$@" --yes
    fi
    if [ -n "$LANGS" ]; then
        set -- "$@" --lang "$LANGS"
    fi
    if [ "$NO_POLICE" -eq 1 ]; then
        set -- "$@" --no-police
    fi
    if [ "$JSON" -eq 1 ]; then
        set -- "$@" --json
    fi
fi

"$PACK_BIN" "$@"
