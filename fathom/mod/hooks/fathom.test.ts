import { describe, expect, test } from 'claude-code/testing'
import { complaints, plan, progress, scanner } from './fathom'

const TOOL = 'mcp__fathom__scan'
const ANSWER = '{"fathom":1}\n'

describe('the command line', () => {
  test('paths come after --, with ~ filled in', () => {
    expect(plan({ command: 'size', paths: ['~/a b', '--name', '~x', '.'] }, '/home/me')).toEqual({
      argv: ['size', '--json', '--progress', '--', '/home/me/a b', '--name', '~x', '.'],
    })
  })

  test('options are written as fathom takes them', () => {
    const args = { command: 'find', paths: ['/x'], names: ['*.iso', '-n'], min: '1G', rows: 5, dirs: false, followLinks: true }
    expect(plan(args, undefined)).toEqual({
      argv: ['find', '--json', '--progress', '--rows=5', '--min=1G', '--name=*.iso', '--name=-n', '--follow', '--', '/x'],
    })
  })

  test('what fathom would refuse is said first', () => {
    const bad = [
      {},
      { command: 'rm' },
      { command: 'size' },
      { command: 'tree', paths: ['a', 'b'] },
      { command: 'tree', paths: [1] },
      { command: 'tree', max: '1G' },
      { command: 'top', rows: 0 },
      { command: 'top', dirs: 'yes' },
      { command: 'disks', paths: ['/'] },
    ]
    for (const args of bad) expect('deny' in plan(args, '/h')).toBe(true)
  })
})

describe('which shell commands scan', () => {
  const runs: [string, string][] = [
    ['du -sh *', 'du'],
    ['cd /x && /usr/bin/du -d1 | sort -h', 'du'],
    ['sudo -n du -sh /var 2>/dev/null', 'du'],
    ['timeout 30 du -sx ~', 'du'],
    ['LC_ALL=C du -b a', 'du'],
    ['find . -name x -print0 | xargs -0 du -ch', 'du'],
    ['echo "$(du -sh .)"', 'du'],
    ['for d in *; do du -s "$d"; done', 'du'],
    ['if true; then\n  du -s .\nfi', 'du'],
    ['ncdu -0xo out /', 'ncdu'],
  ]
  for (const [command, name] of runs) test(command, () => expect(scanner(command)).toBe(name))

  const others = [
    'ls -la',
    'git commit -m "du: fix; du -sh is slow"',
    "echo 'du -sh'",
    'man du',
    'which du',
    'ssh server du -sh /srv',
    "ssh server 'cd /srv; du -sh'",
    'cat > notes <<EOF\ndu -sh .\nEOF',
    'ls # du -sh',
    'grep -r du .',
    './du-report.sh',
    'fathom size .',
    '',
  ]
  for (const command of others) test(`not: ${command}`, () => expect(scanner(command)).toBeUndefined())
})

const LINE = '{"progress":0.5,"guess":true,"files":1234567,"seconds":1.5,"at":"~/x"}\n'

test('progress is read from whole lines, and kept out of complaints', () => {
  expect(progress(LINE + '{"progress":0.7,"gu')).toBe('fathom ━━━━━━────── ~50%  1,234,567 files  1.5 s  ~/x')
  expect(progress('{"progr')).toBeUndefined()
  expect(complaints(`${LINE}fathom: nope: no such file\n`)).toBe('fathom: nope: no such file')
})

test('the tool runs fathom, shows how far it is, and answers with its JSON', async ($, on) => {
  const ran: (readonly string[])[] = []
  const shown: (string | undefined)[] = []
  on('env.get', () => ({ value: '/home/me' }))
  on('ui.status', (_, e) => {
    shown.push(e.text)
    return { value: undefined }
  })
  on('process.spawn', async function* (_, e) {
    ran.push(e.argv)
    yield { stream: 'stderr', text: LINE.slice(0, 20) } as const
    yield { stream: 'stderr', text: LINE.slice(20) } as const
    yield { stream: 'stdout', text: ANSWER } as const
    return { value: { code: 0, signal: null } }
  })
  const answer = await $.tool.call({ tool: TOOL, command: 'tree', paths: ['~/x'] })
  expect(ran).toEqual([['fathom', 'tree', '--json', '--progress', '--', '/home/me/x']])
  expect(answer.result).toBe(ANSWER.trim())
  expect(shown[0]).toContain('~50%')
  expect(shown.at(-1)).toBeUndefined()
})

test('a fathom from before --progress is asked again without it', async ($, on) => {
  on('env.get', () => ({ value: '/home/me' }))
  on('process.spawn', async function* (_, e) {
    const old = e.argv.includes('--progress')
    yield (old ? { stream: 'stderr', text: 'fathom: no option --progress (fathom --help lists them)\n' } : { stream: 'stdout', text: ANSWER }) as { stream: 'stderr' | 'stdout'; text: string }
    return { value: { code: old ? 2 : 0, signal: null } }
  })
  const answer = await $.tool.call({ tool: TOOL, command: 'tree' })
  expect(answer.result).toBe(ANSWER.trim())
})

test('a du is answered with a reminder, whether it worked or not', async ($, on) => {
  // another hook's words, which have to be kept
  on('classic.PostToolUse', () => ({ additionalContext: ['before'] }))
  on('classic.PostToolUseFailure', () => ({}))
  const call = { tool_name: 'Bash', tool_input: { command: 'du -sh .' }, tool_use_id: 't1' }
  const fine = await $.classic.PostToolUse({ ...call, tool_response: {} })
  const failed = await $.classic.PostToolUseFailure({ ...call, error: 'Exit code 1' })
  for (const r of [fine, failed]) expect(r.additionalContext?.join()).toContain('Use fathom next time')
  const other = await $.classic.PostToolUse({ ...call, tool_input: { command: 'ls' }, tool_response: {} })
  expect(fine.additionalContext?.[0]).toBe('before')
  expect(other.additionalContext).toEqual(['before'])
})
