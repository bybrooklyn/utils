#!/bin/sh
# serve: run in the background. cli: Bridge's own prompt, for signing in.
set -eu
umask 077

# Bridge keeps its vault key in `pass`, which needs a GPG key. Nobody is there
# to type a passphrase at boot, so it has none: the volume is the secret.
if [ ! -f "$HOME/.password-store/.gpg-id" ]; then
  gpg --batch --quiet --passphrase '' --quick-gen-key 'Proton Bridge' default default never
  pass init 'Proton Bridge' >/dev/null
fi

case "${1:-serve}" in
  serve)
    # Bridge only listens on the container's own 127.0.0.1.
    socat TCP-LISTEN:2143,fork,reuseaddr TCP:127.0.0.1:1143 &
    socat TCP-LISTEN:2025,fork,reuseaddr TCP:127.0.0.1:1025 &
    exec bridge --noninteractive
    ;;
  cli) exec bridge --cli ;;
  *) echo "usage: serve | cli" >&2; exit 2 ;;
esac
