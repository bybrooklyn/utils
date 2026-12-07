#!/bin/sh
# lealand (the ll command), built from source:
#   curl -fsSL https://raw.githubusercontent.com/bybrooklyn/utils/main/lealand/get.sh | sh
# Downloads the code, builds it with cargo into ~/.cargo/bin, and adds the small ll shell
# function to ~/.zshrc or ~/.bashrc (it's what lets ll cd your shell). LEALAND_REF picks a branch.
# Everything is inside main, run on the last line, so a download cut short does nothing.

main() {
    set -eu
    REF=${LEALAND_REF:-main}
    NEED_RUST=1.89

    ok()   { printf '  \033[32m✓\033[0m %s\n' "$*"; }
    note() { printf '  \033[33m·\033[0m %s\n' "$*"; }
    die()  { printf '  \033[31m✗\033[0m %s\n' "$*" >&2; exit 1; }

    [ "$(id -u)" -ne 0 ] || die "run it as your normal user, not root"
    for t in curl tar; do
        command -v "$t" >/dev/null 2>&1 || die "needs $t"
    done
    if ! command -v cargo >/dev/null 2>&1; then
        [ -x "$HOME/.cargo/bin/cargo" ] && PATH="$HOME/.cargo/bin:$PATH" || die "needs Rust. Install it with
      curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
    then open a new terminal and run this again."
    fi
    have=$(rustc --version 2>/dev/null | awk '{print $2}')
    if [ "$(printf '%s\n%s\n' "$NEED_RUST" "$have" | sort -t. -k1,1n -k2,2n -k3,3n | head -n1)" != "$NEED_RUST" ]; then
        die "needs Rust $NEED_RUST or newer, this is ${have:-unknown}. rustup update brings it up to date."
    fi

    tmp=$(mktemp -d 2>/dev/null || mktemp -d -t lealand)
    trap 'rm -rf "$tmp"' EXIT INT TERM
    note "downloading lealand ($REF)"
    curl -fsSL "https://codeload.github.com/bybrooklyn/utils/tar.gz/$REF" | tar -xzf - -C "$tmp" --strip-components=1
    [ -f "$tmp/lealand/Cargo.toml" ] || die "the download has no lealand in it"
    note "building, which takes a minute or two"
    cargo install --path "$tmp/lealand" --locked --force --quiet
    ok "built ll into ${CARGO_INSTALL_ROOT:-${CARGO_HOME:-$HOME/.cargo}}/bin"

    # it was called ll before it was lealand
    for d in "${XDG_CONFIG_HOME:-$HOME/.config}" "${XDG_DATA_HOME:-$HOME/.local/share}" "${XDG_CACHE_HOME:-$HOME/.cache}"; do
        if [ -d "$d/ll" ] && [ ! -e "$d/lealand" ]; then mv "$d/ll" "$d/lealand"; fi
    done
    mkdir -p "${XDG_DATA_HOME:-$HOME/.local/share}/lealand"

    shell=$(basename "${SHELL:-zsh}")
    case $shell in
        bash) rc=$HOME/.bashrc ;;
        *) rc=$HOME/.zshrc; shell=zsh ;;
    esac
    if grep -q '_ll_visit\|# >>> lealand' "$rc" 2>/dev/null; then
        ok "the ll function is already in $rc"
    else
        block "$shell" >>"$rc"
        ok "added the ll function to $rc"
    fi

    printf '\n  Open a new terminal and type ll.\n'
    printf '  It wants a Nerd Font for its icons and a terminal with 24-bit colour'
    [ "$(uname)" = Darwin ] && printf ' (Ghostty, kitty, WezTerm or iTerm2, not Terminal.app)'
    printf '.\n'
    command -v bat >/dev/null 2>&1 || note "optional: bat colours code in the viewer"
    if [ "$(uname)" != Darwin ] && ! command -v magick >/dev/null 2>&1; then
        note "optional: imagemagick shows pictures that aren't PNG"
    fi
}

# The shell side: ll prints where you ended up (and maybe a command), and this cds and runs it.
block() {
    printf '\n# >>> lealand: the ll command (lealand prints the folder, this cds there)\n'
    cat <<'EOF'
unalias ll 2>/dev/null
ll() {
    if [ $# -gt 0 ]; then command ll "$@"; return; fi
    local out
    out=$(command ll) || return
    [ -n "$out" ] || return 0
    cd -- "${out%%$'\n'*}" || return
    [[ $out == *$'\n'* ]] && eval "${out#*$'\n'}"
}
alias lealand=ll
EOF
    if [ "$1" = zsh ]; then
        cat <<'EOF'
# every cd counts towards lealand's / jump
zmodload zsh/datetime
_ll_visit() { { print -r -- "$EPOCHSECONDS $PWD" >>| ${XDG_DATA_HOME:-$HOME/.local/share}/lealand/visits } 2>/dev/null }
autoload -Uz add-zsh-hook && add-zsh-hook chpwd _ll_visit
EOF
    else
        cat <<'EOF'
# every cd counts towards lealand's / jump
_ll_visit() { [ "$PWD" = "${_ll_last:-}" ] || { _ll_last=$PWD; echo "$(date +%s) $PWD" >> "${XDG_DATA_HOME:-$HOME/.local/share}/lealand/visits"; } 2>/dev/null; }
PROMPT_COMMAND="_ll_visit${PROMPT_COMMAND:+;$PROMPT_COMMAND}"
EOF
    fi
    printf '# <<< lealand\n'
}

# LEALAND_BLOCK=zsh (or bash) just prints the shell block, for install.sh
if [ -n "${LEALAND_BLOCK:-}" ]; then block "$LEALAND_BLOCK"; else main "$@"; fi
