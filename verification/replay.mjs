// Expand the shared adapter fixtures into ordinary Quint test runs in a
// disposable directory. The files in traces/ are the only trace definitions.
import { readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'

export function replay(name, destination) {
  const source = readFileSync(new URL(`./${name}.qnt`, import.meta.url), 'utf8').trimEnd()
  const traces = JSON.parse(readFileSync(new URL(`./traces/${name}.json`, import.meta.url)))
  const tests = []
  for (const [id, commands] of Object.entries(traces)) {
    if (!/^[a-z][a-zA-Z0-9]*$/.test(id) || !Array.isArray(commands) || !commands.length)
      throw new Error(`Invalid trace ${id}`)
    let prefix = 'init.expect(safe)'
    for (const [index, command] of commands.entries()) {
      if (!/^!?[a-z][a-zA-Z0-9]*( [0-9]+)*$/.test(command))
        throw new Error(`Invalid command ${command}`)
      const [action, ...args] = command.replace(/^!/, '').split(' ')
      const call = args.length ? `${action}(${args.join(',')})` : action
      // fail() is terminal. A rejection checks the entire accepted prefix
      // independently, with the exact same state as the next command.
      if (command.startsWith('!'))
        tests.push(`run ${id}Reject${index}Test = ${prefix}.then(${call}.fail())`)
      else
        prefix += `.then(${call}).expect(safe)`
    }
    tests.push(`run ${id}Test = ${prefix}`)
  }
  if (tests.length === 0 || !source.endsWith('}')) throw new Error(`No tests for ${name}`)
  const file = join(destination, name + '.qnt')
  writeFileSync(file, source.slice(0, -1) + tests.join('\n') + '\n}\n')
  return file
}
