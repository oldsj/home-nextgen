// Stands in for the Rust service: made-up accessories in Tide Cottage, and what the helper asks about them.
//
//   node pretend-service.ts SOCKET PORT
import { chmodSync, rmSync } from 'node:fs'
import { createServer } from 'node:net'
import { createInterface } from 'node:readline'

const [socketPath, port] = process.argv.slice(2)
if (!socketPath || !port) throw new Error('usage: node pretend-service.ts SOCKET PORT')

const accessories = [
  { id: 'fan', name: 'Pretend Fan', service: 'Fanv2', values: { Active: 0, RotationSpeed: 0 } },
  { id: 'light', name: 'Pretend Light', service: 'Lightbulb', values: { On: false, Brightness: 50 } },
  { id: 'door', name: 'Pretend Door', service: 'ContactSensor', values: { ContactSensorState: 0 } },
  { id: 'lock', name: 'Pretend Lock', service: 'LockMechanism', values: { LockCurrentState: 1, LockTargetState: 1 } },
]
const bridge = { name: 'Tide Cottage', id: '02:00:00:00:00:01', code: '101-48-005', port: Number(port) }
const values = (id: string) => accessories.find((a) => a.id === id)!.values as Record<string, unknown>

rmSync(socketPath, { force: true })
createServer((helper) => {
  const say = (message: object) => helper.write(JSON.stringify(message) + '\n')
  say({ bridge, accessories })
  createInterface({ input: helper }).on('line', (line) => {
    const { ask, read, write, name, value } = JSON.parse(line)
    if (read) return say({ answer: ask, value: values(read)[name] })
    values(write)[name] = value
    say({ answer: ask })
    if (name === 'LockTargetState') { // the pretend bolt arrives at once
      values(write).LockCurrentState = value
      say({ change: write, values: { LockCurrentState: value } })
    }
  }).on('error', () => {})
  helper.on('error', () => {})
}).listen(socketPath, () => chmodSync(socketPath, 0o600))
