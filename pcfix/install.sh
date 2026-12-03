#!/usr/bin/env bash
# Installs pcfix and its login service:  bash ~/utils/pcfix/install.sh
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
[[ $EUID -ne 0 ]] || { echo "run it as your normal user, not root" >&2; exit 1; }
for c in python3 pactl gdbus; do
  command -v "$c" >/dev/null || { echo "needs $c" >&2; exit 1; }
done
install -d "$HOME/.local/bin" "$HOME/.config/systemd/user"
chmod +x "$HERE/pcfix" "$HERE/kfix"
for f in pcfix kfix; do
  dest="$HOME/.local/bin/$f"
  # Keep an old copy that isn't ours instead of overwriting it.
  if [[ -e $dest && ! -L $dest ]]; then mv "$dest" "$dest.old"; echo "moved your old $f to $dest.old"; fi
  ln -sfn "$HERE/$f" "$dest"
done
install -m 644 "$HERE/pcfix-audio.service" "$HOME/.config/systemd/user/"
systemctl --user daemon-reload
systemctl --user enable pcfix-audio.service
echo "pcfix is installed. Run 'pcfix' when sound or KWin shortcuts break."
echo "At every login it checks the sound outputs and fixes them if any are missing."
echo "Turn that off with: systemctl --user disable pcfix-audio"
