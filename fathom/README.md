# fathom

Where the disk space went. fathom scans a folder on many threads at once and shows it biggest first, to walk around in while it's still counting. The same scanner answers questions from the command line, as text or as JSON, for agents, and a [mod](mod/) makes it a tool in Claude Code. Claude Opus 5.6 wrote it.

<img alt="fathom in /usr" src="screenshot.png" width="700">

A folder of mine with 1.5 million files, on btrfs on an NVMe drive, takes 1.2 to 1.7 seconds and `du` takes 6. That's with the disk's own index already in memory. The first scan after a while has to read that from the disk too, and takes longer.

While it scans, the line under the path fills up, and the bottom line has how many files it has been through and where it is. It goes by how many files there were last time. The first time it can only guess, and puts a `~` before the percentage.

The kernel remembers every file a program asks about, over 1 GB for a million files, which is how a disk scan can fill the memory of a whole PC. So once a scan passes 150,000 files, fathom moves itself into a systemd scope with a memory limit and hands that memory back as it goes. The folder above peaks at about 420 MB, the kernel's part included. `--no-cap` turns this off, which makes the next scan quicker.

## Looking around

```sh
fathom [PATH]
```

The keys are ncdu's, with a few more:

- **← →** (or h l) go up a folder or into one, **↑ ↓** (or k j) move, **backspace** goes back
- **n s C M** sort by name, size, items or time changed, and again for the other way round
- **g** shows bars, percentages, both or neither, **c** counts items, **m** shows when things changed, **a** switches between disk usage and apparent size, **i** says more about one item
- **tab** switches between folders, the biggest files in here, and space by extension
- **/** shows only names with what you type in them, **r** scans this folder again
- **space** marks, **d** moves the marked ones (or the one under the cursor) to the trash after a y/n, **D** does it without asking, **ctrl z** puts them back
- **?** lists the keys and what the first column means, **q** quits, and the mouse works

Trashing frees nothing until the trash is emptied. fathom never deletes anything itself.

## For agents

```sh
fathom size a b c --json                      # what each adds up to, and all together (du -sh)
fathom tree  ~ --json                         # the biggest folders and files, as a tree
fathom top   ~ --json -n 50                   # the biggest files; --dirs for folders
fathom find  ~ --json --name node_modules --dirs
fathom find  ~ --json --ext iso --min 1G --older 90d
fathom types ~ --json                         # space by file ending
fathom disks --json                           # how full each disk is
```

These only read. The one thing they write is in `~/.cache/fathom`: a saved scan when it took over 2 seconds, and how many files there were, for the next scan's progress (`--no-save` stops both). Without `--json` they print the same for people, and `fathom --help` lists every option.

- Sizes are in bytes and times in UTC. `disk` is the space taken, `size` is the length of the contents.
- `complete` is false when a folder couldn't be read, and `unreadable` says how many and which. `skipped` is what was left out on purpose, and why.
- Rows are capped (40 for `tree`, 20 for the rest, `-n` changes it), and `more` says how many were cut and how big they are together.
- In `tree`, a `small_files` item is the files under 1 MiB right in that folder, and `not_shown` is what a folder holds that didn't get a row. `find --dirs` lists only the outermost match, so nothing is counted twice.
- `size` takes files and folders, and counts nothing twice in its `total`, even when one path is inside another.
- `path_not_utf8` marks a name JSON can't hold exactly.
- `--max-age 10m` accepts a saved scan up to that old, which takes a tenth of a second instead of a new scan. `scanned_at` says how old the answer is. It works for `tree`, `top` and `find --dirs`; the others always scan.
- `--progress` writes a line of JSON to stderr twice a second: how far along it is (0 to 1, and whether that's a `guess`), files, seconds and the folder it's in.
- It exits with 0 when it worked, 1 when it couldn't scan, and 2 when the arguments were wrong.

In Claude Code, [the mod](mod/) gives Claude all of this as a tool, and tells it to use fathom next time when it runs `du`:

```
/plugin install fathom --marketplace bybrooklyn/utils
```

## What it counts

The totals match `du`. A file with several names (hard links) counts once, under the first in path order. Symlinks count as themselves. With `-L` what they point to counts too, still nothing twice, however the links loop; a path you give that is itself a symlink is always followed. Other disks mounted inside are scanned too, each once, so `/` includes `/home`; `-x` stays on one filesystem. Network and FUSE mounts, `/proc` and the like, things in memory and read-only btrfs snapshots are left out, and it says so.

btrfs doesn't tell programs what it has compressed, or what copies and snapshots share. So the total can be more than the disk holds, and deleting something can free less than its size.

## Install

```sh
bash ~/utils/fathom/install.sh
```

It needs Linux and cargo with Rust 1.89 or newer. Trashing uses `gio`, `kioclient` or `trash-put`, whichever is there.

To remove it: `cargo uninstall fathom` and delete `~/.cache/fathom`.

Licensed under MIT or Apache-2.0.
