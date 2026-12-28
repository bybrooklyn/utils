import type { Register } from 'claude-code'
import { type Args, COMMANDS, plan, reminder, scanner } from './fathom'

const TOOL = 'mcp__fathom__scan'

const list = (description: string) => ({ type: 'array', items: { type: 'string' }, description })
const text = (description: string) => ({ type: 'string', description })
const yes = (description: string) => ({ type: 'boolean', description })

const DESCRIPTION = `Find out what takes up disk space. Use this instead of du, ncdu, or find with sizes: it reads folders on many threads, millions of files in seconds, and never changes a file.

Commands:
- size: what each path adds up to, and all of them together (du -sh a b c)
- tree: the biggest folders and files inside one folder, opened up where the space is (du -h | sort -h). Start here for "what's using my disk"
- top: the biggest files in a folder, or with dirs the biggest folders
- find: files matching names, exts, size or age, and what they add up to; with dirs, folders by name (all node_modules, say)
- types: space by file extension
- disks: how full each disk is (df)

The answer is JSON. "disk" is bytes taken on disk, "size" is the length of the contents. Hard links count once. "complete": false means some folders couldn't be read ("unreadable" says which), and "skipped" lists what was left out, like network mounts. Rows are capped: "more" says how many were cut and their size. On btrfs, compressed or shared data can free less than its size when deleted.`

export const register: Register = on => {
  on('session.start', async ($, e, next) => {
    await $.tool.register({
      name: 'scan',
      title: 'fathom',
      description: DESCRIPTION,
      isDeferred: false,
      isReadOnly: true,
      isConcurrencySafe: true,
      searchHint: 'disk usage, folder sizes, biggest files, du, ncdu, df',
      inputSchema: {
        type: 'object',
        required: ['command'],
        properties: {
          command: { type: 'string', enum: [...COMMANDS] },
          paths: list('Files or folders, full or from the working directory; ~ works, globs do not. size takes several, the others one (default: the working directory).'),
          rows: { type: 'integer', minimum: 1, description: 'At most this many rows (tree 40, others 20).' },
          depth: { type: 'integer', minimum: 1, description: 'tree: at most this many folders deep (4).' },
          min: text('tree, top, find: at least this big, like 500k, 10M or 1.5G.'),
          max: text('find: at most this big.'),
          names: list('find: globs for the whole name, like *.iso or node_modules; any of them.'),
          exts: list('find: file extensions, like mp4; any of them.'),
          older: text('find: not changed for this long, like 2h, 30d or 1y.'),
          newer: text('find: changed within this long.'),
          dirs: yes('top, find: folders instead of files.'),
          apparent: yes('Go by the length of files, not the space they take.'),
          followLinks: yes('Count what symlinks point to as well, still nothing twice. A path that is a symlink itself is always followed.'),
          oneFilesystem: yes('Stay on one filesystem.'),
          exclude: list('Leave out files and folders with these names (globs).'),
          maxAge: text('tree, top, find with dirs: accept a saved scan this old, like 10m. Much faster for several questions about one big folder.'),
        },
      },
    })
    return next(e)
  })

  on('tool.run', { tool: TOOL }, async ($, e) => {
    const home = await $.env.get('HOME')
    const p = plan(e as unknown as Args, home)
    if ('deny' in p) return { deny: `fathom: ${p.deny}` }

    // cargo's folder isn't always on the PATH Claude Code was started with
    for (const bin of ['fathom', ...(home ? [`${home}/.cargo/bin/fathom`] : [])]) {
      try {
        const ran = await $.process.run([bin, ...p.argv], { timeoutMs: 300_000 })
        const said = ran.stderr.trim()
        if (ran.exitCode !== 0 && !ran.stdout) return { deny: said || `fathom ended with ${ran.exitCode}` }
        const cut = ran.isStdoutTruncated ? '\n(cut short: ask for fewer rows)' : ''
        return { result: ran.stdout.trim() + cut }
      } catch (error) {
        const why = error instanceof Error ? error.message : String(error)
        if (!/ENOENT|not found|no such file/i.test(why)) return { deny: `fathom did not finish: ${why}` }
      }
    }
    return { deny: 'fathom is not installed. Use du for now, and tell the person to run: bash ~/utils/fathom/install.sh (from github.com/bybrooklyn/utils)' }
  }).catch(() => ({ deny: 'fathom: the mod failed. Use du for now.' }))

  // du exits with 1 when it can't read a folder, so a failed one gets the reminder too
  on('classic.PostToolUse', { tool_name: 'Bash' }, async ($, e, next) => remind(e.tool_input, await next(e)))
    .catch(($, e, next) => next(e))
  on('classic.PostToolUseFailure', { tool_name: 'Bash' }, async ($, e, next) => remind(e.tool_input, await next(e)))
    .catch(($, e, next) => next(e))
}

/** Adds the reminder to what the hooks beneath said, when the command ran a scanner. */
function remind<R extends { additionalContext?: string[] }>(input: unknown, result: R): R {
  const ran = scanner(String((input as { command?: unknown } | undefined)?.command ?? ''))
  if (!ran) return result
  return { ...result, additionalContext: [...(result?.additionalContext ?? []), reminder(ran, TOOL)] }
}
