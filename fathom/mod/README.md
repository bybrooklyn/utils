# fathom, the mod

A mod for Claude Code that gives Claude [fathom](../), a fast disk usage scanner, as a tool to use instead of `du`.

- **The tool**, `scan`, runs fathom's read-only commands (`size`, `tree`, `top`, `find`, `types` and `disks`) and answers with their JSON. The status line shows how far along a scan is. It can't change or delete a file, though a scan that takes over 2 seconds is saved in `~/.cache/fathom`.
- **The hook** runs after every shell command (PostToolUse, and PostToolUseFailure, since `du` fails when it can't read a folder). When the command ran `du`, `ncdu`, `gdu`, `dust`, `dua` or `diskus` on this machine, it tells Claude to use fathom next time. A `du` over ssh or inside quotes doesn't count.

## Install

It needs fathom itself, which needs Linux and cargo:

```sh
git clone https://github.com/bybrooklyn/utils ~/utils
bash ~/utils/fathom/install.sh
```

Then, in Claude Code:

```
/plugin install fathom --marketplace bybrooklyn/utils
```

or from a shell, `claude plugin install fathom --marketplace bybrooklyn/utils`. Remove it with `claude plugin uninstall fathom`.

To work on it, `claude --plugin-dir ~/utils/fathom/mod` loads it from here, and `claude plugin test ~/utils/fathom/mod` runs its tests.
