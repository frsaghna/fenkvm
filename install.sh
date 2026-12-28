#!/usr/bin/env bash
# fenkvm installer: ask, build, install to ~/.local/bin, run setup.
#
# Interactive:
#   ./install.sh
#
# Non-interactive / dry-run examples:
#   ./install.sh --yes --role client --host-lan 192.168.1.38 \
#       --host-tailscale 100.120.82.52
#   ./install.sh --dry-run --yes --role host
#
# Environment variables with the same names as the long flags also work,
# e.g. FENKVM_ROLE=client FENKVM_HOST_LAN=192.168.1.38 ./install.sh --yes

set -euo pipefail

SCRIPT_DIR=$(CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
INSTALL_DIR=${FENKVM_INSTALL_DIR:-"$HOME/.local/bin"}
CONFIG_HOME=${XDG_CONFIG_HOME:-"$HOME/.config"}
CONFIG_FILE="$CONFIG_HOME/fenkvm/config.toml"
DRY_RUN=0
NONINTERACTIVE=0
SKIP_BUILD=0
PATH_EDIT=${FENKVM_PATH_EDIT:-}

# Answers. Empty means "ask, or use the existing/default value".
ROLE=${FENKVM_ROLE:-}
HOST_LAN=${FENKVM_HOST_LAN:-}
HOST_TAILSCALE=${FENKVM_HOST_TAILSCALE:-}
CONNECT_VIA=${FENKVM_CONNECT_VIA:-}
AUTOSTART=${FENKVM_AUTOSTART:-}
AUDIO_ENABLED=${FENKVM_AUDIO_ENABLED:-}
AUDIO_INPUT_ENABLED=${FENKVM_AUDIO_INPUT_ENABLED:-}
AUDIO_OUTPUT=${FENKVM_AUDIO_OUTPUT:-}
INPUT_TRACKPAD=${FENKVM_INPUT_TRACKPAD:-}
INPUT_KEYBOARD=${FENKVM_INPUT_KEYBOARD:-}
INPUT_MOUSE=${FENKVM_INPUT_MOUSE:-}

usage() {
    cat <<'EOF'
Usage: ./install.sh [options]

Asks for role, host addresses, autostart, audio and input defaults,
builds fenkvm in release mode, installs it to ~/.local/bin/fenkvm,
writes those answers to ~/.config/fenkvm/config.toml, then runs
`fenkvm setup` with them (host autostart services included).

Options:
  --role host|client          This machine's role
  --host-lan <ip|hostname>    Host address on the LAN
  --host <ip|hostname>        Alias for --host-lan
  --host-tailscale <ip|name>  Host address on Tailscale
  --tailscale <ip|name>       Alias for --host-tailscale
  --connect-via lan|tailscale Default route for `fenkvm connect`
  --autostart yes|no          Host services start with graphical session
  --audio yes|no              Host audio to client speakers
  --audio-input yes|no        Client mic to host (fenkvm-mic source)
  --audio-output <sink>       Client PipeWire sink, or "default"
  --trackpad yes|no           Forward raw trackpad (gestures)
  --keyboard yes|no           Forward raw keyboard (Fn keys)
  --mouse yes|no              Forward a plugged-in mouse
  --install-dir <dir>         Default: ~/.local/bin
  --add-path                  Add install dir to shell profile if missing
  --no-path-edit              Never edit shell profile for PATH
  --skip-build                Install existing target/release/fenkvm
  --yes, --non-interactive    Do not prompt; use flags/env/existing/defaults
  --dry-run                   Print what would happen; change nothing
  -h, --help                  This help

Environment: FENKVM_ROLE, FENKVM_HOST_LAN, FENKVM_HOST_TAILSCALE,
FENKVM_CONNECT_VIA, FENKVM_AUTOSTART, FENKVM_AUDIO_ENABLED,
FENKVM_AUDIO_INPUT_ENABLED, FENKVM_AUDIO_OUTPUT, FENKVM_INPUT_TRACKPAD,
FENKVM_INPUT_KEYBOARD, FENKVM_INPUT_MOUSE, FENKVM_INSTALL_DIR,
FENKVM_PATH_EDIT (yes/no).
EOF
}

die() {
    printf 'install.sh: %s\n' "$*" >&2
    exit 1
}

warn() {
    printf 'warning: %s\n' "$*" >&2
}

# Print a command, or only print it in dry-run mode.
run() {
    if [ "$DRY_RUN" -eq 1 ]; then
        printf 'dry-run:'
        printf ' %q' "$@"
        printf '\n'
    else
        "$@"
    fi
}

normalize_bool() {
    case $(printf '%s' "$1" | tr '[:upper:]' '[:lower:]') in
        y|yes|true|1|on) printf 'true' ;;
        n|no|false|0|off) printf 'false' ;;
        *) return 1 ;;
    esac
}

bool_label() {
    if [ "$1" = "true" ]; then printf 'yes'; else printf 'no'; fi
}

# Read one key from an existing config.toml (simple key = value subset,
# same subset the Rust config parser understands). Prints nothing if absent.
config_value() {
    local key=$1
    [ -f "$CONFIG_FILE" ] || return 0
    awk -v key="$key" '
        {
            line = $0
            sub(/#.*/, "", line)
            n = split(line, parts, "=")
            if (n < 2) next
            k = parts[1]
            gsub(/^[ \t]+|[ \t]+$/, "", k)
            if (k != key) next
            v = substr(line, index(line, "=") + 1)
            gsub(/^[ \t]+|[ \t]+$/, "", v)
            gsub(/^"|"$/, "", v)
            value = v
        }
        END { if (value != "") print value }
    ' "$CONFIG_FILE"
}

# Existing config wins over built-in defaults, so re-running the
# installer keeps the current setup unless answers change it.
default_for() {
    local key=$1 fallback=$2 existing
    existing=$(config_value "$key")
    if [ -n "$existing" ]; then
        printf '%s' "$existing"
    else
        printf '%s' "$fallback"
    fi
}

detected_role() {
    local host
    host=$(hostname 2>/dev/null || true)
    case $host in
        fenbox) printf 'host' ;;
        kimlaptop) printf 'client' ;;
        *) printf '' ;;
    esac
}

prompt_text() {
    # prompt_text <label> <current-or-empty> <default>
    local label=$1 current=$2 fallback=$3 answer
    if [ -n "$current" ]; then
        printf '%s' "$current"
        return
    fi
    if [ "$NONINTERACTIVE" -eq 1 ]; then
        printf '%s' "$fallback"
        return
    fi
    printf '%s [%s]: ' "$label" "$fallback" >&2
    IFS= read -r answer || answer=''
    if [ -n "$answer" ]; then
        printf '%s' "$answer"
    else
        printf '%s' "$fallback"
    fi
}

prompt_bool() {
    # prompt_bool <label> <current-or-empty> <default true/false>
    local label=$1 current=$2 fallback=$3 answer normalized
    if [ -n "$current" ]; then
        normalize_bool "$current" || die "$label must be yes or no (got: $current)"
        return
    fi
    if [ "$NONINTERACTIVE" -eq 1 ]; then
        printf '%s' "$fallback"
        return
    fi
    while true; do
        printf '%s [%s]: ' "$label" "$(bool_label "$fallback")" >&2
        IFS= read -r answer || answer=''
        if [ -z "$answer" ]; then
            printf '%s' "$fallback"
            return
        fi
        if normalized=$(normalize_bool "$answer"); then
            printf '%s' "$normalized"
            return
        fi
        printf 'please answer yes or no\n' >&2
    done
}

validate_choice() {
    # validate_choice <label> <value> <allowed...>
    local label=$1 value=$2 allowed
    shift 2
    for allowed in "$@"; do
        [ "$value" = "$allowed" ] && return 0
    done
    die "$label must be one of: $* (got: $value)"
}

validate_address() {
    # IP or hostname; deliberately rejects spaces/quotes so the value is
    # safe to write into config.toml and pass to setup.
    local label=$1 value=$2
    case $value in
        ''|*[!A-Za-z0-9._:-]*)
            die "$label must be an IP address or hostname (got: $value)"
            ;;
    esac
}

parse_args() {
    while [ $# -gt 0 ]; do
        case $1 in
            --role) ROLE=${2:?--role needs host or client}; shift 2 ;;
            --role=*) ROLE=${1#*=}; shift ;;
            --host-lan|--host) HOST_LAN=${2:?--host-lan needs an address}; shift 2 ;;
            --host-lan=*|--host=*) HOST_LAN=${1#*=}; shift ;;
            --host-tailscale|--tailscale)
                HOST_TAILSCALE=${2:?--host-tailscale needs an address}; shift 2 ;;
            --host-tailscale=*|--tailscale=*) HOST_TAILSCALE=${1#*=}; shift ;;
            --connect-via) CONNECT_VIA=${2:?--connect-via needs lan or tailscale}; shift 2 ;;
            --connect-via=*) CONNECT_VIA=${1#*=}; shift ;;
            --autostart) AUTOSTART=${2:?--autostart needs yes or no}; shift 2 ;;
            --autostart=*) AUTOSTART=${1#*=}; shift ;;
            --no-autostart) AUTOSTART=no; shift ;;
            --audio) AUDIO_ENABLED=${2:?--audio needs yes or no}; shift 2 ;;
            --audio=*) AUDIO_ENABLED=${1#*=}; shift ;;
            --audio-input) AUDIO_INPUT_ENABLED=${2:?--audio-input needs yes or no}; shift 2 ;;
            --audio-input=*) AUDIO_INPUT_ENABLED=${1#*=}; shift ;;
            --audio-output) AUDIO_OUTPUT=${2:?--audio-output needs a sink name}; shift 2 ;;
            --audio-output=*) AUDIO_OUTPUT=${1#*=}; shift ;;
            --trackpad) INPUT_TRACKPAD=${2:?--trackpad needs yes or no}; shift 2 ;;
            --trackpad=*) INPUT_TRACKPAD=${1#*=}; shift ;;
            --keyboard) INPUT_KEYBOARD=${2:?--keyboard needs yes or no}; shift 2 ;;
            --keyboard=*) INPUT_KEYBOARD=${1#*=}; shift ;;
            --mouse) INPUT_MOUSE=${2:?--mouse needs yes or no}; shift 2 ;;
            --mouse=*) INPUT_MOUSE=${1#*=}; shift ;;
            --install-dir) INSTALL_DIR=${2:?--install-dir needs a directory}; shift 2 ;;
            --install-dir=*) INSTALL_DIR=${1#*=}; shift ;;
            --add-path) PATH_EDIT=yes; shift ;;
            --no-path-edit) PATH_EDIT=no; shift ;;
            --skip-build) SKIP_BUILD=1; shift ;;
            --yes|--non-interactive) NONINTERACTIVE=1; shift ;;
            --dry-run) DRY_RUN=1; shift ;;
            -h|--help) usage; exit 0 ;;
            *) die "unknown option: $1 (try --help)" ;;
        esac
    done
}

ask_answers() {
    local role_default
    role_default=$(default_for role "$(detected_role)")
    [ -n "$role_default" ] || role_default=client

    if [ "$NONINTERACTIVE" -eq 0 ]; then
        printf 'fenkvm install\n'
        printf 'Press Enter to keep the value in [brackets].\n\n'
    fi

    ROLE=$(prompt_text 'Role for this machine (host/client)' "$ROLE" "$role_default")
    validate_choice role "$ROLE" host client

    HOST_LAN=$(prompt_text 'Host LAN address' "$HOST_LAN" \
        "$(default_for host_lan 192.168.1.38)")
    validate_address 'host LAN address' "$HOST_LAN"

    HOST_TAILSCALE=$(prompt_text 'Host Tailscale address' "$HOST_TAILSCALE" \
        "$(default_for host_tailscale 100.120.82.52)")
    validate_address 'host Tailscale address' "$HOST_TAILSCALE"

    CONNECT_VIA=$(prompt_text 'Connect via (lan/tailscale)' "$CONNECT_VIA" \
        "$(default_for connect_via lan)")
    validate_choice 'connect via' "$CONNECT_VIA" lan tailscale

    AUTOSTART=$(prompt_bool 'Autostart host services with graphical session?' \
        "$AUTOSTART" "$(default_for autostart true)")
    AUDIO_ENABLED=$(prompt_bool 'Audio: host sound to client speakers?' \
        "$AUDIO_ENABLED" "$(default_for audio_enabled true)")
    AUDIO_INPUT_ENABLED=$(prompt_bool 'Audio input: client mic to host (fenkvm-mic)?' \
        "$AUDIO_INPUT_ENABLED" "$(default_for audio_input_enabled false)")
    AUDIO_OUTPUT=$(prompt_text 'Client audio output sink (default = system default)' \
        "$AUDIO_OUTPUT" "$(default_for audio_output default)")
    case $AUDIO_OUTPUT in
        ''|*[!A-Za-z0-9._-]*)
            die "audio output must be a PipeWire sink name or 'default' (got: $AUDIO_OUTPUT)"
            ;;
    esac

    INPUT_TRACKPAD=$(prompt_bool 'Input: forward trackpad (gestures)?' \
        "$INPUT_TRACKPAD" "$(default_for input_trackpad true)")
    INPUT_KEYBOARD=$(prompt_bool 'Input: forward keyboard (Fn keys)?' \
        "$INPUT_KEYBOARD" "$(default_for input_keyboard true)")
    INPUT_MOUSE=$(prompt_bool 'Input: forward mouse if plugged in?' \
        "$INPUT_MOUSE" "$(default_for input_mouse true)")
}

check_dependencies() {
    [ "$(uname -s)" = Linux ] || die 'fenkvm is Linux-only (evdev/uinput)'

    if [ "$SKIP_BUILD" -eq 0 ] && ! command -v cargo >/dev/null 2>&1; then
        if [ "$DRY_RUN" -eq 1 ]; then
            warn 'cargo not found; a real run needs Rust (https://rustup.rs), or --skip-build'
        else
            die 'cargo not found; install Rust first (https://rustup.rs), or use --skip-build'
        fi
    fi

    local tool
    for tool in systemctl pactl pw-record pw-play; do
        command -v "$tool" >/dev/null 2>&1 \
            || warn "$tool not found; audio/autostart setup may not work until installed"
    done
    if [ "$ROLE" = host ]; then
        for tool in hyprctl wf-recorder; do
            command -v "$tool" >/dev/null 2>&1 \
                || warn "$tool not found; host video/display handling needs it"
        done
    fi

    case " $(id -nG 2>/dev/null || true) " in
        *' input '*) ;;
        *) warn "user is not in the 'input' group; evdev/uinput access needs: sudo usermod -aG input ${USER:-$(id -un)} (then log out/in)" ;;
    esac
}

build_binary() {
    local target_dir=${CARGO_TARGET_DIR:-"$SCRIPT_DIR/target"}
    case $target_dir in
        /*) ;;
        *) target_dir="$SCRIPT_DIR/$target_dir" ;;
    esac
    BUILT_BINARY="$target_dir/release/fenkvm"

    if [ "$SKIP_BUILD" -eq 1 ]; then
        printf 'skipping build (--skip-build)\n'
    else
        printf 'building release binary...\n'
        if [ "$DRY_RUN" -eq 1 ]; then
            printf 'dry-run: (cd %q && cargo build --release -p fenkvm)\n' "$SCRIPT_DIR"
        else
            (cd "$SCRIPT_DIR" && cargo build --release -p fenkvm)
        fi
    fi

    if [ "$DRY_RUN" -eq 0 ] && [ ! -x "$BUILT_BINARY" ]; then
        die "built binary not found at $BUILT_BINARY"
    fi
}

install_binary() {
    INSTALLED_BINARY="$INSTALL_DIR/fenkvm"
    printf 'installing to %s\n' "$INSTALLED_BINARY"
    run mkdir -p "$INSTALL_DIR"
    if [ "$DRY_RUN" -eq 1 ]; then
        printf 'dry-run: install -m 0755 %q %q (via temp file + rename)\n' \
            "$BUILT_BINARY" "$INSTALLED_BINARY"
        return
    fi
    # Temp file + rename: re-running while fenkvm services are up is safe.
    local tmp
    tmp=$(mktemp "$INSTALL_DIR/.fenkvm.XXXXXX")
    # shellcheck disable=SC2064
    trap "rm -f '$tmp'" EXIT
    install -m 0755 "$BUILT_BINARY" "$tmp"
    mv -f "$tmp" "$INSTALLED_BINARY"
    trap - EXIT
}

path_contains_install_dir() {
    case ":$PATH:" in
        *":$INSTALL_DIR:"*) return 0 ;;
        *) return 1 ;;
    esac
}

shell_profile() {
    case $(basename -- "${SHELL:-}") in
        zsh) printf '%s' "$HOME/.zshrc" ;;
        fish) printf '%s' "$HOME/.config/fish/config.fish" ;;
        *) printf '%s' "$HOME/.bashrc" ;;
    esac
}

ensure_path() {
    if path_contains_install_dir; then
        printf '%s is already on PATH\n' "$INSTALL_DIR"
        return
    fi

    local profile edit
    profile=$(shell_profile)
    if [ -n "$PATH_EDIT" ]; then
        edit=$(normalize_bool "$PATH_EDIT") \
            || die "PATH edit choice must be yes or no (got: $PATH_EDIT)"
    elif [ "$NONINTERACTIVE" -eq 1 ]; then
        # Asked to put it in PATH: non-interactive still edits the profile.
        edit=true
    else
        edit=$(prompt_bool "Add $INSTALL_DIR to PATH in $profile?" '' true)
    fi

    if [ "$edit" != true ]; then
        printf 'PATH hint: export PATH="%s:$PATH"\n' "$INSTALL_DIR"
        return
    fi

    if [ -f "$profile" ] && grep -Fq '# fenkvm installer: PATH' "$profile"; then
        printf 'PATH entry already in %s (open a new terminal to use it)\n' "$profile"
        return
    fi

    printf 'adding %s to PATH in %s\n' "$INSTALL_DIR" "$profile"
    if [ "$DRY_RUN" -eq 1 ]; then
        printf 'dry-run: append PATH entry to %q\n' "$profile"
        return
    fi
    mkdir -p "$(dirname -- "$profile")"
    {
        printf '\n# fenkvm installer: PATH\n'
        if [ "$(basename -- "${SHELL:-}")" = fish ]; then
            printf 'fish_add_path %s\n' "$INSTALL_DIR"
        else
            # shellcheck disable=SC2016
            printf 'export PATH="%s:$PATH"\n' "$INSTALL_DIR"
        fi
    } >>"$profile"
    printf 'open a new terminal (or source %s) so `fenkvm` resolves\n' "$profile"
}

# Write the answers into config.toml, preserving other existing keys.
# `fenkvm setup` then loads this file, so audio/input/autostart answers
# survive even though setup's own flags only cover role/addresses.
seed_config() {
    printf 'writing answers to %s\n' "$CONFIG_FILE"
    if [ "$DRY_RUN" -eq 1 ]; then
        printf 'dry-run: update %q with role=%s host_lan=%s host_tailscale=%s connect_via=%s autostart=%s audio=%s audio_input=%s audio_output=%s trackpad=%s keyboard=%s mouse=%s\n' \
            "$CONFIG_FILE" "$ROLE" "$HOST_LAN" "$HOST_TAILSCALE" "$CONNECT_VIA" \
            "$AUTOSTART" "$AUDIO_ENABLED" "$AUDIO_INPUT_ENABLED" "$AUDIO_OUTPUT" \
            "$INPUT_TRACKPAD" "$INPUT_KEYBOARD" "$INPUT_MOUSE"
        return
    fi

    mkdir -p "$(dirname -- "$CONFIG_FILE")"
    [ -f "$CONFIG_FILE" ] || : >"$CONFIG_FILE"

    local tmp
    tmp=$(mktemp "$(dirname -- "$CONFIG_FILE")/.config.XXXXXX")
    # shellcheck disable=SC2064
    trap "rm -f '$tmp'" EXIT
    awk \
        -v role="$ROLE" -v host_lan="$HOST_LAN" \
        -v host_tailscale="$HOST_TAILSCALE" -v connect_via="$CONNECT_VIA" \
        -v autostart="$AUTOSTART" -v audio_enabled="$AUDIO_ENABLED" \
        -v audio_input_enabled="$AUDIO_INPUT_ENABLED" \
        -v audio_output="$AUDIO_OUTPUT" \
        -v input_trackpad="$INPUT_TRACKPAD" \
        -v input_keyboard="$INPUT_KEYBOARD" -v input_mouse="$INPUT_MOUSE" '
        BEGIN {
            value["role"] = "\"" role "\""
            value["host_lan"] = "\"" host_lan "\""
            value["host_tailscale"] = "\"" host_tailscale "\""
            value["connect_via"] = "\"" connect_via "\""
            value["autostart"] = autostart
            value["audio_enabled"] = audio_enabled
            value["audio_input_enabled"] = audio_input_enabled
            value["audio_output"] = "\"" audio_output "\""
            value["input_trackpad"] = input_trackpad
            value["input_keyboard"] = input_keyboard
            value["input_mouse"] = input_mouse
        }
        {
            line = $0
            probe = line
            sub(/#.*/, "", probe)
            n = split(probe, parts, "=")
            key = ""
            if (n >= 2) {
                key = parts[1]
                gsub(/^[ \t]+|[ \t]+$/, "", key)
            }
            if (key in value) {
                if (!seen[key]) print key " = " value[key]
                seen[key] = 1
                next
            }
            print line
        }
        END {
            for (key in value) {
                if (!seen[key]) print key " = " value[key]
            }
        }
    ' "$CONFIG_FILE" >"$tmp"
    mv -f "$tmp" "$CONFIG_FILE"
    trap - EXIT
}

run_setup() {
    printf 'running setup...\n'
    run "$INSTALLED_BINARY" setup \
        --role "$ROLE" --host "$HOST_LAN" --tailscale "$HOST_TAILSCALE"

    # Setup only enables services; make "autostart: no" effective on a
    # host that previously had them enabled.
    if [ "$ROLE" = host ] && [ "$AUTOSTART" != true ] \
        && command -v systemctl >/dev/null 2>&1; then
        printf 'autostart off: disabling host services\n'
        if [ "$DRY_RUN" -eq 1 ]; then
            printf 'dry-run: systemctl --user disable --now fenkvm-host.service fenkvm-video.service fenkvm-audio.service fenkvm-mic.service\n'
        else
            systemctl --user disable --now \
                fenkvm-host.service fenkvm-video.service \
                fenkvm-audio.service fenkvm-mic.service 2>/dev/null \
                || warn 'could not disable all host services (maybe not installed yet)'
        fi
    fi
}

print_firewall() {
    local subnet=192.168.1.0/24
    case $HOST_LAN in
        *.*.*.*)
            subnet=$(printf '%s' "$HOST_LAN" | awk -F. 'NF == 4 { print $1 "." $2 "." $3 ".0/24" }')
            [ -n "$subnet" ] || subnet=192.168.1.0/24
            ;;
    esac

    printf '\nfirewall (run once, LAN only; Tailscale needs none of this):\n'
    if [ "$ROLE" = host ]; then
        printf '  sudo ufw allow from %s to any port 53321:53329 proto udp comment fenkvm-lan\n' \
            "$subnet"
    else
        printf '  sudo ufw allow from %s to any port 53323 proto udp comment fenkvm-video\n' \
            "$HOST_LAN"
        printf '  sudo ufw allow from %s to any port 53325 proto udp comment fenkvm-audio\n' \
            "$HOST_LAN"
        printf '  # on the host:\n'
        printf '  sudo ufw allow from %s to any port 53321:53329 proto udp comment fenkvm-lan\n' \
            "$subnet"
    fi
}

print_summary() {
    local cmd=fenkvm
    path_contains_install_dir || cmd=$INSTALLED_BINARY
    printf '\ndone: role=%s via=%s host=%s\n' \
        "$ROLE" "$CONNECT_VIA" \
        "$([ "$CONNECT_VIA" = tailscale ] && printf '%s' "$HOST_TAILSCALE" || printf '%s' "$HOST_LAN")"
    if [ "$ROLE" = client ]; then
        printf '  connect:   %s connect\n' "$cmd"
        printf '  dashboard: %s tui\n' "$cmd"
        printf '  release:   both Shift keys\n'
    else
        printf '  status:    %s status\n' "$cmd"
        printf '  dashboard: %s tui\n' "$cmd"
    fi
}

main() {
    parse_args "$@"
    ask_answers
    check_dependencies
    build_binary
    install_binary
    ensure_path
    seed_config
    run_setup
    print_firewall
    print_summary
}

main "$@"
