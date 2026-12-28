General stuff I use every day on my PC and my home server. Each folder is its own thing with its own README and its own installer, so take whatever you want and ignore the rest.

| Folder | What it is |
|---|---|
| [pirate](pirate/) | qBittorrent inside a Proton VPN tunnel, and nothing else on the VPN. Port forwarding, server failover, no leaks, on Arch, Debian, Ubuntu or Fedora. |
| [vfios](vfios/) | Keeps every Cloudflare DNS record that points at home on your home's current IP, across all your domains. |
| [ups-guard](ups-guard/) | When the UPS goes on battery: sheds server load, warns and powers down PCs, tells Claude Code sessions. Uses NUT. |
| [pcfix](pcfix/) | Brings back sound outputs that didn't show up at boot, and KWin shortcuts that stopped working (this used to be `kfix`). |
| [quest-wireless-adb](quest-wireless-adb/) | Turns wireless adb back on every time a Meta Quest reboots. |
| [proton-bridge](proton-bridge/) | Proton Mail Bridge on a headless server, in Docker, reachable only over your private network. |
| [mc-gate](mc-gate/) | One front door for my Minecraft servers: routes by name, wakes sleeping servers when someone joins, stops empty ones. |
| [dotfiles](dotfiles/) | My zsh setup and prompt, plus btop, fastfetch and micro configs. |
| [lealand](lealand/) | `ll`: walk around folders with the arrow keys under the prompt, land the shell where you stop. Two-letter chords open Claude Code, Dolphin and the rest. |
| [soem](soem/) | Lines of code per folder, drawn as bars. Built on tokei. |
| [fathom](fathom/) | Where the disk space went: a fast scanner to walk around in, like ncdu, with read-only commands for agents and a Claude Code mod that uses it instead of `du`. |
| [cwpl](cwpl/) | Charlotte's Weak Copyleft Public License: the Mozilla Public License 2.0 plus a network clause. |

## How to use it

Everything here is built for my setup: CachyOS (Arch) with KDE Plasma on Wayland for the PC, Fedora for the server. Most of it works on other distros, and each README says when something won't.

1. Clone it. Most installers expect it at `~/utils`.

   ```sh
   git clone https://github.com/bybrooklyn/utils ~/utils
   ```

2. Read the README in the folder you want. They say what it does, what it needs and how to undo it.

3. Run that folder's installer as your normal user, not root. They ask for sudo themselves when they need it, and none of them delete anything without asking.

   ```sh
   bash ~/utils/pirate/install.sh
   bash ~/utils/vfios/install.sh               # on the machine your DNS should follow
   bash ~/utils/quest-wireless-adb/install.sh
   bash ~/utils/pcfix/install.sh
   bash ~/utils/dotfiles/install.sh
   bash ~/utils/soem/install.sh
   bash ~/utils/lealand/install.sh
   bash ~/utils/fathom/install.sh
   ```

4. To update later, `git -C ~/utils pull` and run the installer again. They're all safe to run twice.

pirate also has a one-line install that does step 1 for you:

```sh
curl -fsSL https://raw.githubusercontent.com/bybrooklyn/utils/main/pirate/install.sh | bash
```

Claude Opus wrote pirate and vfios.
