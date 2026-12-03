# pcfix

Two things on my PC break on their own, and this fixes both.

**Sound.** My motherboard's audio shows up as "Generic USB Audio". At boot it sometimes isn't ready when PipeWire opens it, so the log says `Device or resource busy` and the Front Headphones, Speakers and S/PDIF outputs never get made. Everything plays through the monitor instead. pcfix looks at every sound card, and when one has fewer outputs than its profile says it should, it switches that card off and back on. It tries three times, then moves anything that was playing to the new default output.

**KWin shortcuts.** If a second `kwin_wayland` starts on the same session (a nested KWin, for example) and then quits, it takes every KWin global shortcut down with it. They still show up in System Settings and none of them work. pcfix registers each one again with the keys it already has. This used to be its own script, `kfix`, and that name still works.

```sh
pcfix          # fix everything
pcfix audio    # just sound
pcfix kwin     # just shortcuts (same as kfix)
```

A user service runs `pcfix audio --boot` at every login, so the sound one usually fixes itself before I notice.

## Install

Built for CachyOS with KDE Plasma on Wayland and PipeWire. Needs `python3`, `pactl` (`libpulse`) and `gdbus` (`glib2`).

```sh
git clone https://github.com/bybrooklyn/utils ~/utils
bash ~/utils/pcfix/install.sh
```

It links `pcfix` and `kfix` into `~/.local/bin`. An old `kfix` that's already there gets renamed to `kfix.old`, not deleted. To stop the login check:

```sh
systemctl --user disable pcfix-audio
```

Claude Opus wrote it.
