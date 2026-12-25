#!/bin/sh
# Install build and runtime dependencies for Agent 206 on Linux and macOS.
#
# Why POSIX sh rather than Rust (see AGENTS.md): this script bootstraps the
# native compiler toolchain, OS libraries, and Rust itself before Cargo can
# compile or execute any Rust tooling in the repository. It uses POSIX sh so it
# runs out of the box on minimal Linux containers (including Alpine/ash) as well
# as full Linux desktops and macOS.

set -eu

SCRIPT_NAME=$(basename "$0")
SCRIPT_DIR=$(CDPATH= cd -- "$(dirname "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd)

# Defaults
HEADLESS=0
SKIP_SYSTEM=0
SKIP_RUST=0
SKIP_DX=0
WITH_CUDA=0
ASSUME_YES=0
DRY_RUN=0
CHECK_ONLY=0
OVERRIDE_OS=""
OVERRIDE_PM=""

# Extract pinned versions from the workspace Cargo.toml so this script does not
# drift from workspace requirements.
read_workspace_versions() {
    cargo_toml="$REPO_ROOT/Cargo.toml"
    RUST_MIN_VERSION="1.100"
    DIOXUS_CLI_VERSION="0.7.9"

    if [ -f "$cargo_toml" ]; then
        parsed_rust=$(sed -n 's/^rust-version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$cargo_toml" | head -n 1)
        if [ -n "$parsed_rust" ]; then
            RUST_MIN_VERSION="$parsed_rust"
        fi
        parsed_dx=$(sed -n 's/^dioxus[[:space:]]*=.*version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$cargo_toml" | head -n 1 | sed 's/^=//')
        if [ -n "$parsed_dx" ]; then
            DIOXUS_CLI_VERSION="$parsed_dx"
        fi
    fi
}

usage() {
    cat <<EOF
Usage: $SCRIPT_NAME [OPTIONS]

Install build and runtime dependencies for Agent 206 on Linux and macOS.

Supported platforms:
  - Linux: Debian, Ubuntu, Mint, Pop!_OS (apt-get)
           Fedora, RHEL, Rocky, AlmaLinux, CentOS Stream (dnf / yum)
           Arch, Manjaro, EndeavourOS (pacman)
           openSUSE Tumbleweed / Leap (zypper)
           Alpine Linux (apk)
           Void Linux (xbps-install)
           Gentoo Linux (emerge)
           NixOS (prints nix-shell / flake guidance)
  - macOS: Xcode Command Line Tools + Rust toolchain + Dioxus CLI

Options:
  --headless        Install only core CLI/gateway/sandbox dependencies
                    (skips desktop GUI libraries and Dioxus CLI)
  --cuda            (Linux) Also install NVIDIA CUDA toolkit (nvcc) for
                    the default 'gpu'/'cuda' embedded Joshua backend
  --skip-system     Skip OS system package installation
  --skip-rust       Skip rustup, Rust toolchain, and wasm32 target setup
  --skip-dx         Skip Dioxus CLI (dx) installation
  -y, --yes         Run non-interactively (accept package manager prompts)
  --dry-run         Print commands that would run without making changes
  --check           Check installed dependencies without installing anything
  --os NAME         Override detected OS (linux or darwin; mainly for dry-run)
  --pm NAME         Override Linux package manager (apt, dnf, pacman, zypper,
                    apk, xbps, emerge, nixos; mainly for dry-run)
  -h, --help        Show this help message and exit

Examples:
  ./scripts/$SCRIPT_NAME                    # Full desktop + CLI + web setup
  ./scripts/$SCRIPT_NAME --headless -y      # Headless CLI/gateway/CI setup
  ./scripts/$SCRIPT_NAME --dry-run          # Preview commands without changes
  ./scripts/$SCRIPT_NAME --check            # Verify current environment
EOF
}

log() {
    printf '[agent206] %s\n' "$*"
}

warn() {
    printf '[agent206] warning: %s\n' "$*" >&2
}

err() {
    printf '[agent206] error: %s\n' "$*" >&2
}

have() {
    command -v "$1" >/dev/null 2>&1
}

run_cmd() {
    if [ "$DRY_RUN" -eq 1 ]; then
        printf '[dry-run]'
        for arg in "$@"; do
            printf ' %s' "$arg"
        done
        printf '\n'
        return 0
    fi
    "$@"
}

run_as_root() {
    if [ "$(id -u)" -eq 0 ]; then
        run_cmd "$@"
    elif have sudo; then
        run_cmd sudo "$@"
    elif have doas; then
        run_cmd doas "$@"
    else
        err "root privileges are required to run: $*"
        err "Re-run as root or install sudo/doas."
        return 1
    fi
}

# Compare two dotted numeric versions: returns 0 if $1 >= $2.
version_ge() {
    v1_major=$(printf '%s' "$1" | cut -d. -f1)
    v1_minor=$(printf '%s' "$1" | cut -d. -f2)
    v2_major=$(printf '%s' "$2" | cut -d. -f1)
    v2_minor=$(printf '%s' "$2" | cut -d. -f2)

    [ -n "$v1_major" ] && [ -n "$v1_minor" ] && [ -n "$v2_major" ] && [ -n "$v2_minor" ] || return 1

    if [ "$v1_major" -gt "$v2_major" ]; then
        return 0
    elif [ "$v1_major" -lt "$v2_major" ]; then
        return 1
    fi
    [ "$v1_minor" -ge "$v2_minor" ]
}

detect_os() {
    if [ -n "$OVERRIDE_OS" ]; then
        case "$OVERRIDE_OS" in
            linux|Linux) printf 'linux' ;;
            darwin|Darwin|macos|macOS) printf 'darwin' ;;
            *)
                err "unsupported --os value: $OVERRIDE_OS (expected linux or darwin)"
                exit 1
                ;;
        esac
        return
    fi

    case "$(uname -s)" in
        Linux*) printf 'linux' ;;
        Darwin*) printf 'darwin' ;;
        MINGW*|MSYS*|CYGWIN*)
            err "Windows detected. Please run scripts/install-deps.ps1 in PowerShell instead."
            exit 1
            ;;
        *)
            err "unsupported operating system: $(uname -s)"
            exit 1
            ;;
    esac
}

detect_linux_pm() {
    if [ -n "$OVERRIDE_PM" ]; then
        case "$OVERRIDE_PM" in
            apt|apt-get) printf 'apt' ;;
            dnf|dnf5|yum) printf 'dnf' ;;
            pacman) printf 'pacman' ;;
            zypper) printf 'zypper' ;;
            apk) printf 'apk' ;;
            xbps|xbps-install) printf 'xbps' ;;
            emerge|gentoo) printf 'emerge' ;;
            nixos|nix) printf 'nixos' ;;
            *)
                err "unsupported --pm value: $OVERRIDE_PM"
                exit 1
                ;;
        esac
        return
    fi

    os_id=""
    os_like=""
    if [ -r /etc/os-release ]; then
        # Parse ID and ID_LIKE safely without sourcing arbitrary shell code.
        os_id=$(sed -n 's/^ID=//p' /etc/os-release | head -n 1 | tr -d '"' | tr '[:upper:]' '[:lower:]')
        os_like=$(sed -n 's/^ID_LIKE=//p' /etc/os-release | head -n 1 | tr -d '"' | tr '[:upper:]' '[:lower:]')
    fi

    if [ "$os_id" = "nixos" ]; then
        printf 'nixos'
        return
    fi

    if have apt-get; then
        printf 'apt'
    elif have dnf; then
        printf 'dnf'
    elif have yum; then
        printf 'dnf'
    elif have pacman; then
        printf 'pacman'
    elif have zypper; then
        printf 'zypper'
    elif have apk; then
        printf 'apk'
    elif have xbps-install; then
        printf 'xbps'
    elif have emerge; then
        printf 'emerge'
    else
        err "could not detect a supported Linux package manager (ID=${os_id:-unknown}, ID_LIKE=${os_like:-unknown})."
        err "Supported: apt-get, dnf/yum, pacman, zypper, apk, xbps-install, emerge, nixos."
        exit 1
    fi
}

is_rhel_family() {
    if [ -r /etc/os-release ]; then
        os_id=$(sed -n 's/^ID=//p' /etc/os-release | head -n 1 | tr -d '"' | tr '[:upper:]' '[:lower:]')
        case "$os_id" in
            rhel|rocky|almalinux|centos|ol) return 0 ;;
        esac
    fi
    return 1
}

install_linux_apt() {
    # Core build tools: C/C++ (cc, ring, libsqlite3-sys, esaxx-rs), make + perl
    # (openssl-src vendored OpenSSL for SQLCipher), pkg-config, git, curl,
    # and bubblewrap (Linux sandbox required by a206-sandbox and tests).
    set -- \
        build-essential \
        pkg-config \
        perl \
        curl \
        ca-certificates \
        git \
        bubblewrap

    if [ "$HEADLESS" -eq 0 ]; then
        # Dioxus desktop (WebKitGTK 4.1, GTK 3, libsoup 3, libxdo, appindicator,
        # librsvg) + GPUI desktop (X11, XCB, xkbcommon + x11, Wayland, fontconfig,
        # freetype, EGL, Vulkan) + libssl-dev (for compiling dioxus-cli).
        set -- "$@" \
            libssl-dev \
            libgtk-3-dev \
            libwebkit2gtk-4.1-dev \
            libsoup-3.0-dev \
            libxdo-dev \
            libayatana-appindicator3-dev \
            librsvg2-dev \
            libx11-dev \
            libxcb1-dev \
            libxcb-render0-dev \
            libxcb-shape0-dev \
            libxcb-xfixes0-dev \
            libxkbcommon-dev \
            libxkbcommon-x11-dev \
            libwayland-dev \
            libfontconfig1-dev \
            libfreetype-dev \
            libegl-dev \
            libvulkan-dev
    fi

    log "Updating apt package indexes..."
    run_as_root apt-get update

    if [ "$WITH_CUDA" -eq 1 ]; then
        if have nvcc; then
            log "nvcc is already installed; skipping nvidia-cuda-toolkit."
        elif [ "$DRY_RUN" -eq 1 ]; then
            set -- "$@" nvidia-cuda-toolkit
        elif LC_ALL=C apt-cache policy nvidia-cuda-toolkit 2>/dev/null | grep -q 'Candidate: [^ (]'; then
            set -- "$@" nvidia-cuda-toolkit
        else
            warn "nvidia-cuda-toolkit is not available in your configured apt repositories."
            warn "Install the NVIDIA CUDA Toolkit manually from https://developer.nvidia.com/cuda-downloads"
        fi
    fi

    log "Installing system packages with apt-get..."
    if [ "$ASSUME_YES" -eq 1 ]; then
        run_as_root apt-get install -y --no-install-recommends "$@"
    else
        run_as_root apt-get install --no-install-recommends "$@"
    fi
}

install_linux_dnf() {
    dnf_bin="dnf"
    if ! have dnf && have yum; then
        dnf_bin="yum"
    fi

    if is_rhel_family; then
        warn "On RHEL/Rocky/AlmaLinux/CentOS Stream, ensure EPEL and CRB repositories are enabled for desktop packages (e.g. libxdo-devel, libappindicator-gtk3-devel)."
    fi

    # Note: Fedora/RHEL splits core Perl modules needed by OpenSSL Configure
    # (FindBin, IPC::Cmd, File::Compare, etc.) into the 'perl' metapackage.
    set -- \
        gcc \
        gcc-c++ \
        make \
        pkgconf-pkg-config \
        perl \
        curl \
        ca-certificates \
        git \
        bubblewrap

    if [ "$HEADLESS" -eq 0 ]; then
        set -- "$@" \
            openssl-devel \
            gtk3-devel \
            webkit2gtk4.1-devel \
            libsoup3-devel \
            libxdo-devel \
            libappindicator-gtk3-devel \
            librsvg2-devel \
            libX11-devel \
            libxcb-devel \
            libxkbcommon-devel \
            libxkbcommon-x11-devel \
            wayland-devel \
            fontconfig-devel \
            freetype-devel \
            mesa-libEGL-devel \
            vulkan-loader-devel
    fi

    log "Installing system packages with $dnf_bin..."
    if [ "$ASSUME_YES" -eq 1 ]; then
        run_as_root "$dnf_bin" install -y "$@"
    else
        run_as_root "$dnf_bin" install "$@"
    fi

    if [ "$WITH_CUDA" -eq 1 ] && ! have nvcc; then
        warn "CUDA toolkit on Fedora/RHEL is distributed via NVIDIA's official repository."
        warn "Install it from https://developer.nvidia.com/cuda-downloads and ensure nvcc is on PATH."
    fi
}

install_linux_pacman() {
    set -- \
        base-devel \
        perl \
        curl \
        ca-certificates \
        git \
        bubblewrap

    if [ "$HEADLESS" -eq 0 ]; then
        set -- "$@" \
            openssl \
            gtk3 \
            webkit2gtk-4.1 \
            libsoup3 \
            xdotool \
            libayatana-appindicator \
            librsvg \
            libx11 \
            libxcb \
            libxkbcommon \
            libxkbcommon-x11 \
            wayland \
            fontconfig \
            freetype2 \
            mesa \
            vulkan-icd-loader \
            vulkan-headers
    fi

    if [ "$WITH_CUDA" -eq 1 ] && ! have nvcc; then
        set -- "$@" cuda
    fi

    log "Installing system packages with pacman..."
    if [ "$ASSUME_YES" -eq 1 ]; then
        run_as_root pacman -Syu --needed --noconfirm "$@"
    else
        run_as_root pacman -Syu --needed "$@"
    fi
}

install_linux_zypper() {
    set -- \
        gcc \
        gcc-c++ \
        make \
        pkg-config \
        perl \
        curl \
        ca-certificates \
        git \
        bubblewrap

    if [ "$HEADLESS" -eq 0 ]; then
        set -- "$@" \
            libopenssl-devel \
            gtk3-devel \
            'pkgconfig(webkit2gtk-4.1)' \
            libsoup-devel \
            xdotool-devel \
            libappindicator3-1 \
            librsvg-devel \
            libX11-devel \
            libxcb-devel \
            libxkbcommon-devel \
            libxkbcommon-x11-devel \
            wayland-devel \
            fontconfig-devel \
            freetype2-devel \
            Mesa-libEGL-devel \
            vulkan-devel
    fi

    log "Installing system packages with zypper..."
    if [ "$ASSUME_YES" -eq 1 ]; then
        run_as_root zypper --non-interactive install --no-recommends "$@"
    else
        run_as_root zypper install --no-recommends "$@"
    fi

    if [ "$WITH_CUDA" -eq 1 ] && ! have nvcc; then
        warn "CUDA toolkit on openSUSE is distributed via NVIDIA's official repository."
        warn "Install it from https://developer.nvidia.com/cuda-downloads and ensure nvcc is on PATH."
    fi
}

install_linux_apk() {
    if [ "$HEADLESS" -eq 0 ]; then
        warn "Alpine desktop packages (webkit2gtk-4.1-dev, libayatana-appindicator, etc.) require the Alpine 'community' repository in /etc/apk/repositories."
    fi

    set -- \
        build-base \
        pkgconf \
        perl \
        curl \
        ca-certificates \
        git \
        bubblewrap

    if [ "$HEADLESS" -eq 0 ]; then
        set -- "$@" \
            openssl-dev \
            gtk+3.0-dev \
            webkit2gtk-4.1-dev \
            libsoup3-dev \
            xdotool-dev \
            libayatana-appindicator \
            librsvg-dev \
            libx11-dev \
            libxcb-dev \
            libxkbcommon-dev \
            wayland-dev \
            fontconfig-dev \
            freetype-dev \
            mesa-dev \
            vulkan-loader-dev
    fi

    log "Installing system packages with apk..."
    run_as_root apk add --no-cache "$@"

    if [ "$WITH_CUDA" -eq 1 ] && ! have nvcc; then
        warn "NVIDIA CUDA toolkit requires glibc and is not supported natively on Alpine (musl)."
    fi
}

install_linux_xbps() {
    set -- \
        base-devel \
        pkg-config \
        perl \
        curl \
        ca-certificates \
        git \
        bubblewrap

    if [ "$HEADLESS" -eq 0 ]; then
        set -- "$@" \
            openssl-devel \
            gtk+3-devel \
            libwebkit2gtk41-devel \
            libsoup3-devel \
            xdotool-devel \
            libayatana-appindicator-devel \
            librsvg-devel \
            libX11-devel \
            libxcb-devel \
            libxkbcommon-devel \
            wayland-devel \
            fontconfig-devel \
            freetype-devel \
            MesaLib-devel \
            vulkan-loader \
            vulkan-loader-devel \
            Vulkan-Headers
    fi

    log "Installing system packages with xbps-install..."
    if [ "$ASSUME_YES" -eq 1 ]; then
        run_as_root xbps-install -Sy "$@"
    else
        run_as_root xbps-install -S "$@"
    fi

    if [ "$WITH_CUDA" -eq 1 ] && ! have nvcc; then
        warn "Install the NVIDIA CUDA Toolkit from https://developer.nvidia.com/cuda-downloads and ensure nvcc is on PATH."
    fi
}

install_linux_emerge() {
    set -- \
        sys-devel/gcc \
        dev-build/make \
        dev-util/pkgconf \
        dev-lang/perl \
        net-misc/curl \
        app-misc/ca-certificates \
        dev-vcs/git \
        sys-apps/bubblewrap

    if [ "$HEADLESS" -eq 0 ]; then
        set -- "$@" \
            dev-libs/openssl \
            x11-libs/gtk+:3 \
            net-libs/webkit-gtk:4.1 \
            net-libs/libsoup:3.0 \
            x11-misc/xdotool \
            dev-libs/libayatana-appindicator \
            gnome-base/librsvg:2 \
            x11-libs/libX11 \
            x11-libs/libxcb \
            x11-libs/libxkbcommon \
            dev-libs/wayland \
            media-libs/fontconfig \
            media-libs/freetype \
            media-libs/mesa \
            media-libs/vulkan-loader \
            dev-util/vulkan-headers
    fi

    if [ "$WITH_CUDA" -eq 1 ] && ! have nvcc; then
        set -- "$@" dev-util/nvidia-cuda-toolkit
    fi

    log "Installing system packages with emerge..."
    if [ "$ASSUME_YES" -eq 1 ]; then
        run_as_root emerge --noreplace "$@"
    else
        run_as_root emerge --noreplace --ask "$@"
    fi
}

print_nixos_guidance() {
    log "NixOS detected: system libraries are managed declaratively rather than installed imperatively."
    cat <<'EOF'

Start a development shell with all required build dependencies:

  nix-shell -p \
    pkg-config perl curl git bubblewrap \
    openssl gtk3 webkitgtk_4_1 libsoup_3 xdotool libayatana-appindicator librsvg \
    xorg.libX11 xorg.libxcb libxkbcommon wayland fontconfig freetype \
    libGL vulkan-loader vulkan-headers rustup

For headless-only builds (no desktop GUI libraries):

  nix-shell -p pkg-config perl curl git bubblewrap rustup

EOF
}

install_macos_system() {
    if xcode-select -p >/dev/null 2>&1; then
        log "Xcode Command Line Tools already installed: $(xcode-select -p)"
    else
        log "Installing Xcode Command Line Tools (provides clang, make, git, macOS SDK)..."
        if [ "$DRY_RUN" -eq 1 ]; then
            run_cmd xcode-select --install
        else
            xcode-select --install || true
            warn "Complete the Xcode Command Line Tools installation prompt, then re-run this script if needed."
            exit 1
        fi
    fi

    if [ "$HEADLESS" -eq 0 ] && ! xcrun --find metal >/dev/null 2>&1; then
        warn "Apple Metal shader compiler ('xcrun --find metal') was not found."
        warn "Debug, headless, and Dioxus builds work with Command Line Tools alone; release builds of the GPUI desktop app (a206-desktop) also need Xcode's Metal Toolchain (install Xcode or run 'xcodebuild -downloadComponent MetalToolchain')."
    fi
}

rustup_host_triple() {
    os_name=$(uname -s)
    arch_name=$(uname -m)
    case "$arch_name" in
        x86_64|amd64) arch_triple="x86_64" ;;
        aarch64|arm64) arch_triple="aarch64" ;;
        i386|i486|i586|i686) arch_triple="i686" ;;
        *) return 1 ;;
    esac
    case "$os_name" in
        Darwin)
            printf '%s-apple-darwin' "$arch_triple"
            ;;
        Linux)
            if ldd --version 2>&1 | grep -qi musl; then
                printf '%s-unknown-linux-musl' "$arch_triple"
            else
                printf '%s-unknown-linux-gnu' "$arch_triple"
            fi
            ;;
        *)
            return 1
            ;;
    esac
}

verify_sha256_file() {
    file_path="$1"
    expected_hex="$2"
    if have sha256sum; then
        actual_hex=$(sha256sum "$file_path" | awk '{print $1}')
    elif have shasum; then
        actual_hex=$(shasum -a 256 "$file_path" | awk '{print $1}')
    elif have openssl; then
        actual_hex=$(openssl dgst -sha256 "$file_path" | awk '{print $NF}')
    else
        err "No SHA-256 verification tool (sha256sum, shasum, or openssl) was found."
        return 1
    fi
    [ "$actual_hex" = "$expected_hex" ]
}

install_rust_toolchain() {
    cargo_bin="${CARGO_HOME:-$HOME/.cargo}/bin"
    if [ -d "$cargo_bin" ]; then
        case ":$PATH:" in
            *":$cargo_bin:"*) ;;
            *) PATH="$cargo_bin:$PATH"; export PATH ;;
        esac
    fi

    if ! have rustup; then
        if ! have curl && [ "$DRY_RUN" -eq 0 ]; then
            err "curl is required to install rustup. Install curl or re-run without --skip-system."
            exit 1
        fi
        rustup_triple=$(rustup_host_triple || true)
        if [ -z "$rustup_triple" ]; then
            err "Unsupported host platform for automated rustup-init checksum verification."
            err "Install Rust manually via your OS package manager or https://rustup.rs/ and re-run with --skip-rust."
            exit 1
        fi
        rustup_base="https://static.rust-lang.org/rustup/dist/$rustup_triple"
        log "Installing rustup ($rustup_triple) with SHA-256 verification..."
        if [ "$DRY_RUN" -eq 1 ]; then
            printf '[dry-run] curl --proto '\''=https'\'' --tlsv1.2 -sSf %s/rustup-init -o <tmp>/rustup-init\n' "$rustup_base"
            printf '[dry-run] curl --proto '\''=https'\'' --tlsv1.2 -sSf %s/rustup-init.sha256 -o <tmp>/rustup-init.sha256\n' "$rustup_base"
            printf '[dry-run] verify sha256 and run <tmp>/rustup-init -y --default-toolchain stable --component rustfmt --component clippy\n'
        else
            rustup_dir=$(mktemp -d)
            trap 'rm -rf "$rustup_dir"' EXIT HUP INT TERM
            curl --proto '=https' --tlsv1.2 -sSf "$rustup_base/rustup-init" -o "$rustup_dir/rustup-init"
            curl --proto '=https' --tlsv1.2 -sSf "$rustup_base/rustup-init.sha256" -o "$rustup_dir/rustup-init.sha256"
            expected_sha=$(awk '{print $1}' "$rustup_dir/rustup-init.sha256")
            if [ -z "$expected_sha" ] || ! verify_sha256_file "$rustup_dir/rustup-init" "$expected_sha"; then
                err "SHA-256 verification failed for rustup-init; aborting installation."
                exit 1
            fi
            chmod +x "$rustup_dir/rustup-init"
            "$rustup_dir/rustup-init" -y --default-toolchain stable --component rustfmt --component clippy
            rm -rf "$rustup_dir"
            trap - EXIT HUP INT TERM
        fi
        case ":$PATH:" in
            *":$cargo_bin:"*) ;;
            *) PATH="$cargo_bin:$PATH"; export PATH ;;
        esac
    else
        log "Ensuring Rust stable toolchain (with rustfmt and clippy) is installed..."
        run_cmd rustup toolchain install stable --component rustfmt --component clippy
    fi

    if [ "$DRY_RUN" -eq 0 ] && have rustc; then
        current_rust=$(rustc +stable --version 2>/dev/null | awk '{print $2}')
        if [ -n "$current_rust" ] && ! version_ge "$current_rust" "$RUST_MIN_VERSION"; then
            log "Installed stable rustc ($current_rust) is older than workspace MSRV ($RUST_MIN_VERSION); updating..."
            run_cmd rustup update stable
        fi
    fi

    # Required for every workspace build: crates/extensions/build.rs compiles the
    # bundled WASM plugins to wasm32-unknown-unknown, and the web client uses it.
    log "Adding wasm32-unknown-unknown target (required for bundled WASM extensions and web client)..."
    run_cmd rustup target add wasm32-unknown-unknown --toolchain stable
}

install_dioxus_cli() {
    if [ "$HEADLESS" -eq 1 ] || [ "$SKIP_DX" -eq 1 ]; then
        return 0
    fi

    if have dx; then
        installed_dx=$(dx --version 2>/dev/null || true)
        case "$installed_dx" in
            *"$DIOXUS_CLI_VERSION"*)
                log "Dioxus CLI ($installed_dx) already matches workspace version $DIOXUS_CLI_VERSION."
                return 0
                ;;
            *)
                log "Installed Dioxus CLI ($installed_dx) differs from workspace version $DIOXUS_CLI_VERSION; installing $DIOXUS_CLI_VERSION..."
                ;;
        esac
    else
        log "Installing Dioxus CLI (dx) v$DIOXUS_CLI_VERSION..."
    fi

    if have cargo-binstall; then
        if [ "$ASSUME_YES" -eq 1 ]; then
            run_cmd cargo binstall --no-confirm "dioxus-cli@$DIOXUS_CLI_VERSION"
        else
            run_cmd cargo binstall "dioxus-cli@$DIOXUS_CLI_VERSION"
        fi
    else
        run_cmd cargo +stable install dioxus-cli --version "$DIOXUS_CLI_VERSION" --locked
    fi
}

check_environment() {
    os="$1"
    missing=0

    log "Checking Agent 206 build dependencies (os=$os, headless=$HEADLESS)..."

    for tool in git perl make; do
        if have "$tool"; then
            printf '  [ok]      %s (%s)\n' "$tool" "$(command -v "$tool")"
        else
            printf '  [missing] %s\n' "$tool"
            missing=1
        fi
    done

    if have cc || have gcc || have clang; then
        printf '  [ok]      C compiler\n'
    else
        printf '  [missing] C compiler (gcc or clang)\n'
        missing=1
    fi

    if have c++ || have g++ || have clang++; then
        printf '  [ok]      C++ compiler\n'
    else
        printf '  [missing] C++ compiler (g++ or clang++)\n'
        missing=1
    fi

    if [ "$os" = "linux" ]; then
        if have pkg-config; then
            printf '  [ok]      pkg-config\n'
        else
            printf '  [missing] pkg-config\n'
            missing=1
        fi

        if have bwrap; then
            printf '  [ok]      bubblewrap (bwrap)\n'
        else
            printf '  [missing] bubblewrap (bwrap)\n'
            missing=1
        fi

        if [ "$HEADLESS" -eq 0 ] && have pkg-config; then
            for pc in gtk+-3.0 webkit2gtk-4.1 libsoup-3.0 librsvg-2.0 x11 xcb xkbcommon xkbcommon-x11 wayland-client fontconfig freetype2 egl vulkan; do
                if pkg-config --exists "$pc" 2>/dev/null; then
                    printf '  [ok]      pkg-config: %s (%s)\n' "$pc" "$(pkg-config --modversion "$pc" 2>/dev/null || printf 'ok')"
                else
                    printf '  [missing] pkg-config: %s\n' "$pc"
                    missing=1
                fi
            done
            if [ -f /usr/include/xdo.h ] || [ -f /usr/local/include/xdo.h ]; then
                printf '  [ok]      libxdo headers (xdo.h)\n'
            else
                printf '  [missing] libxdo headers (xdo.h)\n'
                missing=1
            fi
        elif [ "$HEADLESS" -eq 0 ]; then
            printf '  [missing] desktop pkg-config checks skipped because pkg-config is missing\n'
            missing=1
        fi

        if [ "$WITH_CUDA" -eq 1 ]; then
            if have nvcc; then
                printf '  [ok]      nvcc (%s)\n' "$(command -v nvcc)"
            else
                printf '  [missing] nvcc (NVIDIA CUDA toolkit)\n'
                missing=1
            fi
        fi
    elif [ "$os" = "darwin" ]; then
        if xcode-select -p >/dev/null 2>&1; then
            printf '  [ok]      Xcode Command Line Tools (%s)\n' "$(xcode-select -p)"
        else
            printf '  [missing] Xcode Command Line Tools\n'
            missing=1
        fi
    fi

    cargo_bin="${CARGO_HOME:-$HOME/.cargo}/bin"
    if [ -d "$cargo_bin" ]; then
        case ":$PATH:" in
            *":$cargo_bin:"*) ;;
            *) PATH="$cargo_bin:$PATH"; export PATH ;;
        esac
    fi

    if have rustup && have rustc && have cargo; then
        current_rust=$(rustc +stable --version 2>/dev/null | awk '{print $2}')
        if [ -n "$current_rust" ] && version_ge "$current_rust" "$RUST_MIN_VERSION"; then
            printf '  [ok]      rustc stable %s (MSRV %s)\n' "$current_rust" "$RUST_MIN_VERSION"
        else
            printf '  [missing] rustc stable >= %s (found: %s)\n' "$RUST_MIN_VERSION" "${current_rust:-none}"
            missing=1
        fi

        if rustup target list --installed --toolchain stable 2>/dev/null | grep -qx 'wasm32-unknown-unknown'; then
            printf '  [ok]      rustup target wasm32-unknown-unknown\n'
        else
            printf '  [missing] rustup target wasm32-unknown-unknown\n'
            missing=1
        fi
    else
        printf '  [missing] rustup / rustc / cargo\n'
        missing=1
    fi

    if [ "$HEADLESS" -eq 0 ] && [ "$SKIP_DX" -eq 0 ]; then
        if have dx; then
            dx_ver=$(dx --version 2>/dev/null || printf 'unknown')
            case "$dx_ver" in
                *"$DIOXUS_CLI_VERSION"*)
                    printf '  [ok]      dioxus-cli (%s)\n' "$dx_ver"
                    ;;
                *)
                    printf '  [missing] dioxus-cli %s (found: %s)\n' "$DIOXUS_CLI_VERSION" "$dx_ver"
                    missing=1
                    ;;
            esac
        else
            printf '  [missing] dioxus-cli %s (dx)\n' "$DIOXUS_CLI_VERSION"
            missing=1
        fi
    fi

    if [ "$missing" -ne 0 ]; then
        err "One or more dependencies are missing. Run ./scripts/$SCRIPT_NAME to install them."
        return 1
    fi
    log "All checked dependencies are installed."
    return 0
}

print_post_install_notes() {
    os="$1"
    printf '\n'
    if [ "$DRY_RUN" -eq 1 ]; then
        log "Dry run complete; no changes were made."
        return 0
    fi
    log "Dependency installation complete."

    if [ "$os" = "linux" ]; then
        if [ -r /proc/sys/kernel/apparmor_restrict_unprivileged_userns ]; then
            val=$(cat /proc/sys/kernel/apparmor_restrict_unprivileged_userns 2>/dev/null || true)
            if [ "$val" = "1" ]; then
                warn "AppArmor currently restricts unprivileged user namespaces (kernel.apparmor_restrict_unprivileged_userns=1)."
                warn "The Linux bubblewrap sandbox (a206-sandbox) needs user namespaces permitted for bwrap."
                warn "Install or enable a scoped AppArmor profile for /usr/bin/bwrap rather than disabling user-namespace restrictions host-wide."
            fi
        fi

        if ! have nvcc; then
            log "Note: NVIDIA CUDA toolkit (nvcc) is not installed."
            log "Default 'cargo build' works without CUDA (Vulkan, SYCL, and OpenCL are built in)."
            log "Re-run with --cuda and build with '--features cuda' after installing NVIDIA's CUDA toolkit."
        fi
    fi

    if [ "$SKIP_RUST" -eq 0 ]; then
        log "If rustup was newly installed, load Cargo into your shell with:"
        printf '  . "%s/env"\n' "${CARGO_HOME:-$HOME/.cargo}"
    fi
}

parse_args() {
    while [ "$#" -gt 0 ]; do
        case "$1" in
            --headless)
                HEADLESS=1
                ;;
            --cuda)
                WITH_CUDA=1
                ;;
            --skip-system)
                SKIP_SYSTEM=1
                ;;
            --skip-rust)
                SKIP_RUST=1
                ;;
            --skip-dx)
                SKIP_DX=1
                ;;
            -y|--yes)
                ASSUME_YES=1
                ;;
            --dry-run)
                DRY_RUN=1
                ;;
            --check)
                CHECK_ONLY=1
                ;;
            --os)
                shift
                [ "$#" -gt 0 ] || { err "--os requires an argument"; exit 1; }
                OVERRIDE_OS="$1"
                ;;
            --pm)
                shift
                [ "$#" -gt 0 ] || { err "--pm requires an argument"; exit 1; }
                OVERRIDE_PM="$1"
                ;;
            -h|--help)
                usage
                exit 0
                ;;
            *)
                err "unknown option: $1"
                usage >&2
                exit 1
                ;;
        esac
        shift
    done
}

main() {
    parse_args "$@"
    read_workspace_versions
    os=$(detect_os)

    if [ "$CHECK_ONLY" -eq 1 ]; then
        check_environment "$os"
        exit $?
    fi

    if [ "$SKIP_SYSTEM" -eq 0 ]; then
        if [ "$os" = "linux" ]; then
            pm=$(detect_linux_pm)
            case "$pm" in
                apt) install_linux_apt ;;
                dnf) install_linux_dnf ;;
                pacman) install_linux_pacman ;;
                zypper) install_linux_zypper ;;
                apk) install_linux_apk ;;
                xbps) install_linux_xbps ;;
                emerge) install_linux_emerge ;;
                nixos) print_nixos_guidance ;;
            esac
        elif [ "$os" = "darwin" ]; then
            install_macos_system
        fi
    fi

    if [ "$SKIP_RUST" -eq 0 ]; then
        install_rust_toolchain
    fi

    if [ "$SKIP_DX" -eq 0 ] && [ "$HEADLESS" -eq 0 ]; then
        install_dioxus_cli
    fi

    print_post_install_notes "$os"
}

main "$@"
