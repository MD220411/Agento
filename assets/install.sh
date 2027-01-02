#!/bin/sh
# Installs Agento for your account alone, or updates it:
#
#   curl -fsSL https://raw.githubusercontent.com/MD220411/Agento/main/assets/install.sh | sh
#
# It downloads the program of the newest release, compares it with the
# checksum of the same release and puts it into ~/.local/bin. Before it adds
# that folder to your PATH, and before it starts `agento setup`, it asks.
#
# Everything stands in a function that only the last line calls. So a script
# that broke off on its way does nothing.

install_agento() {
    set -eu
    # The second address is only for trying this script.
    from=${AGENTO_INSTALL_TRIAL:-https://github.com/MD220411/Agento/releases/latest/download}
    file=agento-x86_64-unknown-linux-musl
    dir=$HOME/.local/bin
    to=$dir/agento
    path='export PATH="$HOME/.local/bin:$PATH"'

    fail() {
        echo "Agento: $*" >&2
        exit 1
    }
    # Whether the user wants it. The script itself comes on the standard
    # input, so the answer comes from the terminal.
    ask() {
        [ "$terminal" ] || return 1
        printf '%s\nPress Enter for that, or type n to leave it: ' "$1" > /dev/tty
        read -r answer < /dev/tty || return 1
        case $answer in '' | [yY]*) ;; *) return 1 ;; esac
    }
    terminal=$( (: < /dev/tty) 2> /dev/null && echo yes) || true

    case "$(uname -s) $(uname -m)" in
        'Linux x86_64') ;;
        Linux*) fail "There is no version for this processor ($(uname -m)) yet, only for x86_64." ;;
        Darwin*) fail 'There is no version for macOS yet.' ;;
        *) fail 'This script is for Linux. The line for Windows is at https://github.com/MD220411/Agento#quick-start' ;;
    esac
    if [ "$(id -u)" = 0 ] && [ "${SUDO_USER-}" ]; then
        fail 'Run this without sudo: Agento is for your account alone and needs no rights of root.'
    fi
    # A curl from snap may not write into ~/.local.
    curl=$(command -v curl) || curl=
    case $curl in /snap/*) ! command -v wget > /dev/null || curl= ;; esac
    if [ "$curl" ]; then
        get() { curl -fsSL --connect-timeout 30 -o "$2" "$1"; }
    elif command -v wget > /dev/null; then
        get() { wget -q -T 30 -t 3 -O "$2" "$1"; }
    else
        fail 'This needs curl or wget. Install one of them and run it again.'
    fi

    echo "Agento is one program of about 8 MB. It goes to $dir, for your account alone."
    sums=$(get "$from/SHA256SUMS" -) ||
        fail 'The newest version cannot be had from GitHub. Check the connection and, if your network has a proxy, that https_proxy names it. Nothing was installed.'
    sum=$(printf '%s\n' "$sums" | sed -n "s/^\([0-9a-f]\{64\}\) [ *]$file\$/\1/p")
    [ "$sum" ] ||
        fail 'What came is not the list of checksums from GitHub, but perhaps the sign-in page of a network. Nothing was installed.'

    if [ "$(sha256sum "$to" 2> /dev/null | cut -c 1-64)" = "$sum" ]; then
        echo "$("$to" --version) is there already and is the newest version."
    else
        before=$("$to" --version 2> /dev/null) || before=
        # Beside the old program, so that it is replaced in one step.
        mkdir -p "$dir" 2> /dev/null && new=$(mktemp "$to.XXXXXX" 2> /dev/null) ||
            fail "Your account cannot write to $dir. Nothing was installed."
        trap 'rm -f "$new"' EXIT
        trap 'exit 1' HUP INT TERM
        echo 'Downloading the newest version ...'
        get "$from/$file" "$new" ||
            fail 'The download broke off. Nothing was installed; run this again, or make room first if the disk is full.'
        [ "$(sha256sum "$new" | cut -c 1-64)" = "$sum" ] ||
            fail 'The download arrived damaged: its checksum is wrong. Nothing was installed; run this again.'
        chmod 755 "$new"
        now=$("$new" --version) || fail 'The new version does not start here. Nothing was installed.'
        mv -f "$new" "$to"
        echo "The checksum is right, and $now is installed${before:+ in place of $before}."
    fi

    other=$(command -v agento) || other=
    if [ "$other" ] && ! [ "$other" -ef "$to" ]; then
        echo "There is another Agento, $other. Delete it, so that \`agento\` always means the new one."
    fi
    # What is left to say at the end, after the setup.
    last=
    case :$PATH: in
        *:"$dir":*) ;;
        *)
            case ${SHELL-} in
                */bash) start=$HOME/.bashrc ;;
                */zsh) start=${ZDOTDIR:-$HOME}/.zshrc ;;
                *) start= ;;
            esac
            last='Open a new terminal: this one does not know the command `agento` yet.'
            if [ "$start" ] && grep -qsxF "$path" "$start"; then
                :
            elif [ "$start" ] && ask "So that every new terminal finds \`agento\`, its folder goes into your PATH, with a line in $start." &&
                printf '\n%s\n' "$path" >> "$start"; then
                :
            else
                last="Its folder is not in your PATH, so start it as $to, or put this line into the start file of your shell: $path"
            fi
            ;;
    esac

    if ask '`agento setup` gets what is still missing, such as Podman and a model. It says what and how much, and asks before each part.'; then
        "$to" setup < /dev/tty || true
    else
        echo 'Later, `agento setup` gets what is still missing, such as Podman and a model.'
    fi
    [ -z "$last" ] || echo "$last"
}

install_agento
