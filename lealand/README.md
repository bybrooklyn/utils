<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="logo/logo-dark.svg">
    <img alt="lealand" src="logo/logo-light.svg" width="420">
  </picture>
</p>

lealand is an eza-style listing you can walk around in. You run it as `ll`. It draws under the prompt instead of taking over the terminal, and when you quit, your shell is in the folder you ended up in, with a fresh prompt at the top of the window and everything before it in scrollback.

Typing two letters quickly runs something: `cl` opens Claude Code where you are, `fi` opens Dolphin. Claude Opus 5.5 wrote it.

<img alt="ll in ~/utils, with lealand/ selected" src="logo/screenshot.png" width="600">

The view is as wide as the terminal and up to 90% of its height (`max_height` in lealand.toml), and the columns sit right after the longest name, eza-style; names are only cut short when the terminal is too narrow for them. The last column is empty unless something is unusual about the file for the folder it is in: `exec`, `private` (only you can read it), `read-only` in a folder you can write to, `world-writable`, a broken link, or an owner that is neither you nor the folder's owner. The letter before it is git status. Dotfiles are shown, dimmed, after everything else. Folders show their total size, worked out in the background (the item count shows until it's known, and for /proc and the like, whose sizes aren't real). The footer starts with the item under the cursor: a file's exact size in bytes, or a folder's total and how many files it holds.

Nothing waits on the disk. Folders are read on a thread of their own: a quick one is there before the next frame, and a slow one (a network mount, or /usr/bin's four thousand programs on a cold start) says `reading…` while the keys keep working. Folder sizes are added up by a few threads sharing the work, a directory at a time, the small folders next to a huge one not waiting for it. Walking a folder also adds up every folder inside it, so going in shows their sizes straight away, and totals are kept while ll is open (for five minutes, or until something in them changes) instead of being counted again each time you come back. In fullscreen, the preview is made in the background too, once the cursor stops on something.

## Keys

- **← →** go up a folder, or open the folder or file. Enter also opens. ← stops at `~` unless you started outside it. → on a program or script runs it on a screen of its own and waits for a key after, so you can read what it printed; then that screen goes away and nothing is left above the listing.
- **Enter** (or →) on markdown, a text or code file, or a picture opens it in the viewer, which takes the whole terminal and gives it back when you close it. Markdown is laid out the way GitHub shows it, centred and at most 100 columns wide, with its pictures drawn in place: the folder's own, and pictures on the web too (a README's shields badges, its screenshots), which curl fetches in the background and keeps in `~/.cache/lealand/web` for a day, the page making room for them as they come in without losing your place. Badges in a row stay side by side, and a picture in a link can be clicked. The HTML READMEs are full of is read too: centred blocks, `<img>` with its width, `<picture>` (its dark-mode picture, since the terminal is dark), links, `<br>`, bold, `<kbd>` and `<details>`; tags it doesn't know are dropped and their words kept. Code and any other text sit at the left the way an editor shows them, with a margin above and below and a gutter of line numbers (the line under the pointer is brighter, and a long line wraps with a blank gutter), and the header says which lines are on screen and what the file is: `lines 1–40 of 3,341 · Rust · LF · UTF-8 · 4 spaces`. It shows at once and bat colours it a moment later, however big it is. Pictures are drawn for real in Ghostty (kitty and WezTerm too). ↑ ↓, space, pgup pgdn, home and end scroll, g and G go to the top and the end, ctrl d and ctrl u move half a page. / searches as you type, lighting up every match (capitals in what you type make it match case), ↓ ↑ or n N go from one to the next, and the top line counts them. d shows what changed in the file since the last commit, coloured the way git shows it, and d again shows the file; a row git marks as changed has it in its right-click menu too; in a picture, n or → and p step through the folder's other pictures, and so does the wheel. Pictures fill the screen (small ones scaled up), are read in the background, and the next ones are read ahead and kept, so stepping through a folder of photos doesn't wait, and going back to one is instant. + and − zoom (so does ctrl with the wheel), 0 fits it again and 1 shows it pixel for pixel; zoomed in, the arrows, hjkl or a drag move around it. Animated GIFs and WebPs play, and space pauses them. o opens the file in its app instead, and esc, q or ← goes back. The mouse works the viewer too. Drag over text to select it, and letting go copies it (double-click takes a word, triple-click the line); dragging past the top or bottom scrolls, the copy leaves out line numbers, bullets and quote bars, and a line that wrapped comes out whole. y or ctrl c copies it again, and esc lets go of it. It copies with wl-copy, xclip or pbcopy, or through the terminal itself when none of them is there. Click a link in markdown: `#a-heading` scrolls there, another markdown or text file opens in the viewer (and esc, ← or the back side button comes back to where you were), a folder goes into it, anything else opens in its app, and web links open in the browser. The link under the pointer lights up. A scrollbar on the right edge can be clicked or dragged, and the keys along the bottom are buttons. In a picture, click the left half for the previous one and the right half for the next (zoomed in, a click and drag moves it instead). Right-click opens a menu there: copy (when something's selected), select all (ctrl a does too), open in its app, copy path and back; the mouse's back side button goes straight back. Other files, and pictures in terminals that can't draw them, open in their app as before.
- **↑ ↓** move one, **ctrl ↑ ↓** move five. **pgup pgdn home end** do what they say.
- **backspace** goes back to the folder you were in before.
- **/** jumps to any folder. Type part of its name and press tab.
- **a folder's name**, typed out in full, goes into it. `src` in a project goes into `src`. Chords come first: if a chord starts with the same letters, the chord runs.
- **:** is a small command line. `cd lealand`, `cd ..` and `cd ~/data` move, and a name that isn't here goes through the `/` jump, so `cd novean` works from anywhere. Tab completes folder names. Anything else, like `claude`, `mkdir x` or `code .`, runs in the shell in this folder on a screen of its own, and a key after it brings ll back with that screen gone. ↑ ↓ bring back earlier commands.
- **D** moves the file or folder under the cursor (or every marked one) to the trash straight away, without asking (`rm` asks first). Type folder names in lowercase, so `Downloads` doesn't start with a D. A chord of your own that starts with D takes over the key.
- **space** marks the file under the cursor and moves down (space again unmarks it), and **ctrl a** marks everything here. Marked files show a dot and their name in amber; `cc`, `xx`, `D` and `rm` act on all of them, and esc lets go of them.
- **ctrl s** sorts by size (biggest first, folders by their totals as they're added up, folders and files mixed so you see what takes the room), then by date (newest first), then by name again. **ctrl f** shows only the names with what you type in them: enter opens the one under the cursor, tab keeps the filter and gives the keys back (for `D`, `cc` and the like), and esc clears it. The top line says when the listing is sorted or filtered, and both are in the folder's right-click menu too.
- **ctrl z** undoes the last trash (putting it back where it was, from the desktop's trash), move, copy (the copies go to the trash), rename or new folder, and the one before that, as far back as ll has been open.
- **esc esc** quits and leaves the shell where it was.
- **the mouse** works too: click a row to pick it, click it again to open it, scroll with the wheel.
  Right-click a row for a menu: view, open (in its app), open with… (on a folder too), rename,
  copy path and trash. Right-click anywhere else in the listing for the folder's menu: a new
  folder, open the folder with another app, copy its path, and read it again. Each item has a
  letter, or use ↑ ↓ and Enter, or click it; esc or a click elsewhere closes it, and another
  right-click moves it. Rename edits the name in the top line, like `mk`, and won't overwrite
  something already there.
  Click a breadcrumb in the header to go up to that folder. The back and forward side buttons
  step through where you've been, like a browser, skipping folders deleted since. (lealand
  carries a small patch to crossterm in `vendor/crossterm` for these, since upstream drops the
  side buttons until crossterm-rs/crossterm#1117 lands.)

## Chords

Each key of a chord has to come within a second of the last one, and while you're partway through, the bottom line shows what can come next. When a chord is also the start of a longer one, like `mk` and `mkcl`, it waits that second for the next key, or Enter or space runs it straight away.

- **qq** quit and cd to where you are
- **cl** quit, cd, and run `claude`
- **fi** open Dolphin here (ll stays open)
- **code** open VS Code here
- **tt** open a new Ghostty tab here
- **fu** fullscreen, with a preview of the file or folder under the cursor, and back. Code is coloured by bat, pictures are drawn for real in Ghostty (kitty and WezTerm too), and folders show their total size
- **op** open the file (or folder) with a different app
- **mk** make a folder. Type its name in the top line and press Enter
- **mkcl** make a folder, cd into it and run `claude`
- **rm** move the file or folder (or the marked ones) to the trash, after a y/n
- **cc** copy the marked files, or the one under the cursor, and **xx** cut them, to move them (like ctrl c and ctrl x). They also go on the desktop's clipboard as files, so Dolphin can paste them
- **vv** paste them here (like ctrl v): a copy, or for a cut, moved here. A name already here gets " (2)" rather than being written over, and a big copy goes on in the background (the footer says how far it's got) while you keep using ll. Files copied in Dolphin paste too
- **?** the wordmark beside this machine's details, then every chord and key as key caps in groups. ↑ ↓ scroll it when it doesn't fit

The chords live in `~/.config/lealand/lealand.csv`, one per row, so a spreadsheet can edit them too:

```
keys,action,command
gi,exit,lazygit
cl,exit,claude --continue
ko,spawn,konsole
```

Delete a row to drop a chord (the ones lealand gained after your lealand.csv was written, like `cc`, `xx` and `vv`, stay unless a row for them says `none`). `mkdir` and `mkdir-exit <command>` ask for a folder name, and `trash` asks before moving things to the trash. `spawn` runs a command in the current folder with no terminal, for apps with their own window, and ll stays open. `exit` quits and runs the command in your shell after the cd, so terminal programs go there. A `spawn` command gets the file under the cursor as `$f`.

## Jumping

`/` knows every folder under `~` except hidden ones (`~/.config` is the exception), anything a `.gitignore` covers (the same rules tokei and soem use), and build or cache folders like `node_modules`, `target`, `go/pkg` and Wine prefixes. It goes six folders deep, two folders into a git repo, and one into `~/Music`, `~/Videos` and `~/My Games`. Past that it was a kernel tree's drivers and a folder per album. Typos are fine: `/dwonlods` finds Downloads. The rest of the best match shows greyed out as you type, like zsh-autosuggestions.

Folders you go to often and recently rank higher. That comes from every `cd` in zsh (a hook in the dotfiles zshrc), every folder you open in ll, and on the first run, the `cd`s in `~/.zsh_history`.

With nothing typed yet, the list is the folders you go to most, so `/` then Tab takes you to the top one. You get 2 seconds after `/` and after the first letter, then 500 ms between letters. Tab or Enter goes, ↑ ↓ picks another match. Type a folder's whole name and it goes there by itself, right away if no longer name starts the same way, or when the time runs out if one does. Otherwise running out cancels.

## Opening files

ll learns what you open things with. Every time a file opens in an app, from the picker or not, it notes the app, the file's type and its ending in `~/.local/share/lealand/opens`, newer uses counting for more. A type you've never opened goes to the app you use most for its kind, and the top line says so (`opened in Kate (you use it for .rs), op picks another`). It only does that when your opens make it clear: two of the same type, four or so of a closely related one, or about six of plain text in general (TOML is a kind of plain text, like Rust), and only for an app well ahead of the next one; otherwise it asks. An app picked with Enter for a related type moves up the picker but doesn't decide by itself.

The picker puts the apps you use for this kind of file first, with how often, then the apps made for it with KDE's default on top. Every other app is folded into one row until you open it or start typing. An app counts as made for a file when it says it handles the type, or anything the type is a kind of (editors for plain text are offered for TOML, JSON and shell scripts), or when `mimeapps.list` adds it. Types come straight from the shared MIME database's file names, with file(1) for files whose name doesn't say. Search matches names, initials (`vsc` is Visual Studio Code) and commands (`code`). Enter opens the file and remembers the app for that MIME type, and Tab opens it just this once. `op` asks again, and on a folder it lists the apps for folders, like Dolphin or Filelight. The app picked before is marked `current`, and Delete forgets the app under the cursor for this kind of file, both the pick and what was learned. Terminal apps like micro run in place and ll comes back when they exit.

## Settings

The first run writes `~/.config/lealand/lealand.toml` with every setting and a comment on each: the animations, how tall the view may get, whether dotfiles are dimmed, mixed in or hidden, the chord timing, the folders `/` skips, whether markdown's pictures on the web are fetched (`web_pictures`), and the app remembered for each kind of file. Edit it as you like. When ll changes something there itself, it rewrites only that line.

## ll fetch

`ll fetch` prints this machine like fastfetch without the logo, in groups: the system (OS, board and BIOS, kernel, uptime, packages, desktop, theme, icons and font, shell, terminal with its version and font, language), the hardware (CPU with its top clock and temperature, how busy it is with the load averages and how many processes run, each GPU with its driver, temperature, how busy it is and a bar for its memory, memory and swap with bars, batteries, a wireless mouse's too, and the sound output with its volume), each monitor by the name in its EDID with its resolution, refresh rate, scale and HDR from KDE, each disk with a bar and its filesystem, and the network (local IP addresses with each wired link's speed, and the Wi-Fi network when there is one). The slow parts (nvidia-smi, wpctl, kscreen-doctor, iw) run at the same time, and one that hangs is left out after 0.8 seconds, so it takes well under a tenth of a second. The `?` screen shows the same card beside the wordmark, filled in as soon as it's ready.

## Starting up

It opens with a short animation: a few lines on what it read, then the willow, which dissolves into the listing. It takes about a second, and any key skips it and still does what that key does. Quitting has one too: the listing falls apart into leaves. `ll --disable-flag` turns both off for good and `ll --enable-flag` brings them back. `ll --flag` just shows the wordmark. `lealand` works as a name for `ll` too. It also skips itself in terminals under 82 columns or 26 rows.

## On a Mac

lealand runs on macOS too (in Ghostty, kitty, WezTerm or iTerm2; Terminal.app can't show its colours). The differences:

- Opening a file uses its default app, the way Finder would. `op` lists the apps in `/Applications` (and `~/Applications`, and the system ones), with the apps that say they open that kind of file first.
- `.app` bundles open like apps instead of being walked into.
- Copy path uses `pbcopy`. `rm` and `D` use the `trash` command when there is one, and otherwise Finder, so Put Back works.
- `fi` opens Finder, and `tt` opens a new Ghostty window, since Ghostty's command line can't open a tab on macOS.
- `/` skips `~/Library`, `~/Applications` and the Photos and Music libraries.
- Pictures are converted with ImageMagick if it's installed, otherwise with macOS's own `sips`.
- `ll fetch` reads sysctl, `vm_stat`, the mounted volumes and Homebrew, and `system_profiler` for the graphics and monitors.

On both systems, only real programs run when opened: binaries and scripts that start with `#!`. A text file that merely has its exec bit set (common after a USB stick or a zip) opens like any other file.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/bybrooklyn/utils/main/lealand/get.sh | sh
```

It builds lealand from source with cargo (Rust 1.89 or newer; it tells you how to get Rust if you don't have it), puts `ll` in `~/.cargo/bin`, and adds the `ll` shell function to `~/.zshrc`, or `~/.bashrc` if bash is your shell. The function is what lets ll cd your shell, and it goes between `# >>> lealand` and `# <<< lealand` lines. Running it again updates ll and leaves the function alone. `LEALAND_REF=<branch>` builds another branch. It works the same on Linux and macOS.

From a clone of this repo, `bash ~/utils/lealand/install.sh` does the same from the files you have.

It needs a Nerd Font for the icons and a terminal with 24-bit colour. bat (coloured code) and ImageMagick (pictures that aren't PNG, on Linux) are optional.

## Files

| file | what |
|---|---|
| `~/.config/lealand/lealand.toml` | settings, and the app picked for each MIME type |
| `~/.config/lealand/lealand.csv` | the chords |
| `~/.local/share/lealand/history` | commands typed after `:` |
| `~/.local/share/lealand/visits` | where you've been, for ranking `/` |
| `~/.cache/lealand/dirs` | the folder index, rebuilt in the background when it's over an hour old |
| `~/.cache/lealand/web` | pictures on the web that markdown showed, kept for a day |

To remove it: `cargo uninstall lealand`, delete those files, and take the lealand block out of your `~/.zshrc` or `~/.bashrc` (between `# >>> lealand` and `# <<< lealand`, or starting `# lealand (~/utils/lealand)` if it came from the dotfiles).

The wordmark is set in [Instrument Serif](https://github.com/Instrument/instrument-serif) Italic (SIL Open Font License) with a willow drawn in code. `logo/make.py` makes both SVGs and the terminal version.
