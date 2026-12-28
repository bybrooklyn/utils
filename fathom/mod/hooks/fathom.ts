// What a tool call becomes on the command line, and which shell commands should have been one.

export const COMMANDS = ['size', 'tree', 'top', 'find', 'types', 'disks'] as const
export type Command = (typeof COMMANDS)[number]

export type Args = {
  command?: unknown
  paths?: unknown
  rows?: unknown
  depth?: unknown
  min?: unknown
  max?: unknown
  names?: unknown
  exts?: unknown
  older?: unknown
  newer?: unknown
  dirs?: unknown
  apparent?: unknown
  followLinks?: unknown
  oneFilesystem?: unknown
  exclude?: unknown
  maxAge?: unknown
}

type Kind = 'text' | 'number' | 'flag' | 'list'

// Each option, what it's written as, and the commands it goes with.
const OPTIONS: Record<string, { flag: string; kind: Kind; only?: readonly Command[] }> = {
  rows: { flag: '--rows', kind: 'number', only: ['tree', 'top', 'find', 'types'] },
  depth: { flag: '--depth', kind: 'number', only: ['tree'] },
  min: { flag: '--min', kind: 'text', only: ['tree', 'top', 'find'] },
  max: { flag: '--max', kind: 'text', only: ['find'] },
  names: { flag: '--name', kind: 'list', only: ['find'] },
  exts: { flag: '--ext', kind: 'list', only: ['find'] },
  older: { flag: '--older', kind: 'text', only: ['find'] },
  newer: { flag: '--newer', kind: 'text', only: ['find'] },
  dirs: { flag: '--dirs', kind: 'flag', only: ['top', 'find'] },
  maxAge: { flag: '--max-age', kind: 'text', only: ['tree', 'top', 'find'] },
  apparent: { flag: '--apparent', kind: 'flag' },
  followLinks: { flag: '--follow', kind: 'flag' },
  oneFilesystem: { flag: '--one-fs', kind: 'flag' },
  exclude: { flag: '--exclude', kind: 'list' },
}

/** The arguments for fathom, or why there are none. */
export function plan(args: Args, home: string | undefined): { argv: string[] } | { deny: string } {
  const command = COMMANDS.find(c => c === args.command)
  if (!command) return { deny: `command has to be one of ${COMMANDS.join(', ')}` }

  const paths = strings(args.paths)
  if (!paths) return { deny: 'paths has to be a list of files or folders' }
  if (command === 'disks') return paths.length ? { deny: 'disks takes no paths' } : { argv: ['disks', '--json'] }
  if (command === 'size' ? paths.length === 0 : paths.length > 1) {
    return { deny: command === 'size' ? 'size needs at least one path' : `${command} takes one folder; size takes several` }
  }

  const argv: string[] = [command, '--json', '--progress']
  for (const [name, { flag, kind, only }] of Object.entries(OPTIONS)) {
    const value = args[name as keyof Args]
    if (value === undefined || value === null || value === false) continue
    if (only && !only.includes(command)) return { deny: `${name} goes with ${only.join(', ')}, not ${command}` }
    if (kind === 'flag') {
      if (value !== true) return { deny: `${name} has to be true or false` }
      argv.push(flag)
    } else if (kind === 'list') {
      const all = strings(value)
      if (!all) return { deny: `${name} has to be a list of strings` }
      for (const one of all) argv.push(`${flag}=${one}`)
    } else if (kind === 'number' ? Number.isInteger(value) && Number(value) > 0 : typeof value === 'string' || typeof value === 'number') {
      argv.push(`${flag}=${value}`)
    } else {
      return { deny: `${name} has to be ${kind === 'number' ? 'a whole number above 0' : 'text'}` }
    }
  }
  // no shell runs, so ~ is ours to fill in; after --, nothing in a path can be taken for an option
  return { argv: [...argv, '--', ...paths.map(p => (home && /^~(?=\/|$)/.test(p) ? home + p.slice(1) : p))] }
}

/** One string or a list of them, as a list; none when left out. */
function strings(value: unknown): string[] | undefined {
  if (value === undefined || value === null) return []
  const all = Array.isArray(value) ? value : [value]
  return all.every(v => typeof v === 'string' && v !== '') ? (all as string[]) : undefined
}

const SCANNERS = /^(?:\S*\/)?(du|ncdu|gdu|dust|dua|diskus)$/
// Words that run the command after them, on this machine.
const RUNNERS = /^(?:\S*\/)?(?:sudo|doas|time|nice|ionice|nohup|command|exec|env|timeout|stdbuf|xargs|then|do|else|if|while|until|!|\{|\()$/

/** The disk usage scanner a shell command runs here, if it runs one. */
export function scanner(command: string): string | undefined {
  const bare = command
    .replace(/<<-?\s*(['"]?)(\w+)\1[^\n]*\n[\s\S]*?\n\s*\2(?=\s|$)/g, ' ') // heredocs are text
    .replace(/'[^']*'/g, 'Q')
    // text in double quotes, but for what $( ) in it runs
    .replace(/"(?:\\[\s\S]|[^"\\])*"/g, q => (q.includes('$(') || q.includes('`') ? q.slice(1, -1) : 'Q'))
    .replace(/(^|\s)#[^\n]*/g, '$1')
  for (const part of bare.split(/\$\(|[;&|\n`()]+/)) {
    let canRun = false
    for (const word of part.trim().split(/\s+/)) {
      const found = SCANNERS.exec(word)
      if (found) return found[1]
      if (RUNNERS.test(word)) canRun = true
      // a runner's own options, its numbers, and variables set for the command
      else if (!/^\w+=/.test(word) && !(canRun && /^(?:-|\d)/.test(word))) break
    }
  }
  return undefined
}

/** The newest line of progress in what fathom has said on stderr so far, for the status line. */
export function progress(said: string): string | undefined {
  // the last piece may be half a line
  for (const line of said.split('\n').slice(0, -1).reverse()) {
    if (!line.startsWith('{"progress"')) continue
    try {
      const p = JSON.parse(line) as { progress: number; guess: boolean; files: number; seconds: number; at: string }
      const full = Math.round(p.progress * 12)
      const bar = '━'.repeat(full) + '─'.repeat(12 - full)
      return `fathom ${bar} ${p.guess ? '~' : ''}${Math.floor(p.progress * 100)}%  ${p.files.toLocaleString('en-US')} files  ${p.seconds} s  ${p.at}`
    } catch {
      return undefined
    }
  }
  return undefined
}

/** What fathom complained about on stderr, without the progress. */
export const complaints = (said: string): string =>
  said.split('\n').filter(l => !l.startsWith('{"progress"')).join('\n').trim()

export const reminder = (ran: string, tool: string): string =>
  `You ran ${ran}. Use fathom next time, for faster and more accurate scans: the ${tool} tool takes the same paths ` +
  `(command "size" for totals, "tree" for what's big inside), gives exact bytes, counts hard links once, and says ` +
  `what it couldn't read. No need to run this one again.`
