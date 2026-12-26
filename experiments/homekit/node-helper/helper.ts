// Shows the accessories that the service describes to Apple Home, and passes reads, writes and changes along.
// It decides nothing and remembers no values. While the service is away, every read and write answers "no
// response" rather than an old value.
//
//   node helper.ts SOCKET STATE_FOLDER
//
// The service listens on SOCKET, and this connects to it, again and again if need be. One JSON object per line:
//
//   service: {"bridge":{"name","id","code","port"},"accessories":[{"id","name","service","values":{"On":false}}]}
//            first, on every connection. `service` and the names in `values` are HAP-NodeJS's own.
//   service: {"change":"light","values":{"On":true}}
//   helper:  {"ask":1,"read":"light","name":"On"}  or  {"ask":2,"write":"light","name":"On","value":true}
//   service: {"answer":1,"value":true}  or  {"answer":2}  or  {"answer":2,"refused":true}
//
// An experiment: it listens on 127.0.0.1 only and announces nothing, unless ANNOUNCE=1, and then on 127.0.0.1.
import { connect, type Socket } from 'node:net'
import { createInterface } from 'node:readline'
import { Accessory, Bridge, Categories, Characteristic, HAPStatus, HAPStorage, HapStatusError, Service, uuid }
  from '@homebridge/hap-nodejs'
import { CiaoAdvertiser } from '@homebridge/hap-nodejs/dist/lib/Advertiser.js'

type Value = boolean | number | string
type Described = {
  bridge: { name: string; id: string; code: string; port: number }
  accessories: { id: string; name: string; service: string; values: Record<string, Value> }[]
}
type Pending = { resolve: (value: Value) => void; reject: (error: Error) => void; timer: NodeJS.Timeout }

const ANSWER_MS = 3000
const [socketPath, stateFolder] = process.argv.slice(2)
if (!socketPath || !stateFolder) throw new Error('usage: node helper.ts SOCKET STATE_FOLDER')

process.umask(0o077) // the state folder holds the bridge's private key and the pairings
HAPStorage.setCustomStoragePath(stateFolder)

// HAP-NodeJS listens on every address even when it is told to bind to 127.0.0.1, and it can't be told to stay quiet.
const internals = Accessory as unknown as { parseBindOption: () => object }
internals.parseBindOption = () => ({
  serverAddress: '127.0.0.1',
  advertiserAddress: ['127.0.0.1'],
  serviceRestrictedAddress: ['127.0.0.1'],
  serviceDisableIpv6: true,
})
if (process.env.ANNOUNCE !== '1') {
  Object.assign(CiaoAdvertiser.prototype, { startAdvertising: async () => {}, updateAdvertisement: () => {} })
}

let service: Socket | undefined // set once the service has described itself
let shown = '' // what was published
let bridge: Bridge | undefined
let asked = 0
const pending = new Map<number, Pending>()
const characteristics = new Map<string, Characteristic>()

const noResponse = () => new HapStatusError(HAPStatus.SERVICE_COMMUNICATION_FAILURE)

function ask(question: object): Promise<Value> {
  return new Promise((resolve, reject) => {
    if (!service) return reject(noResponse())
    const number = ++asked
    const timer = setTimeout(() => {
      pending.delete(number)
      reject(noResponse())
    }, ANSWER_MS)
    pending.set(number, { resolve, reject, timer })
    service.write(JSON.stringify({ ask: number, ...question }) + '\n')
  })
}

async function publish({ bridge: about, accessories }: Described) {
  bridge = new Bridge(about.name, uuid.generate(about.id))
  for (const { id, name, service: kind, values } of accessories) {
    const accessory = new Accessory(name, uuid.generate(`${about.id}/${id}`))
    const shownService = accessory.addService(Service[kind as 'Lightbulb'], name)
    for (const [key, value] of Object.entries(values)) {
      const characteristic = shownService.getCharacteristic(Characteristic[key as 'On'])
      characteristic.updateValue(value)
      characteristic.onGet(() => ask({ read: id, name: key }))
      if (characteristic.props.perms.includes('pw' as never)) {
        characteristic.onSet(async (value) => void (await ask({ write: id, name: key, value })))
      }
      characteristics.set(`${id}/${key}`, characteristic)
    }
    bridge.addBridgedAccessory(accessory)
  }
  await bridge.publish({ username: about.id, pincode: about.code, port: about.port, category: Categories.BRIDGE })
}

function change(id: string, values: Record<string, Value>) {
  for (const [key, value] of Object.entries(values)) characteristics.get(`${id}/${key}`)?.updateValue(value)
}

async function heard(line: string, from: Socket) {
  const message = JSON.parse(line)
  if (message.accessories) {
    const described: Described = message
    const now = JSON.stringify([
      described.bridge, described.accessories.map((a) => [a.id, a.name, a.service, Object.keys(a.values)]),
    ])
    if (shown && shown !== now) return stop() // other accessories than before: start afresh
    service = from
    if (shown) for (const a of described.accessories) change(a.id, a.values)
    else {
      shown = now
      await publish(described)
    }
  } else if (message.change) {
    change(message.change, message.values)
  } else if (message.answer) {
    const question = pending.get(message.answer)
    if (!question) return // too late
    pending.delete(message.answer)
    clearTimeout(question.timer)
    if (message.refused) question.reject(new HapStatusError(HAPStatus.NOT_ALLOWED_IN_CURRENT_STATE))
    else question.resolve(message.value)
  }
}

function reach(wait = 100) {
  const socket = connect(socketPath!)
  socket.on('connect', () => (wait = 100))
  socket.on('error', () => {}) // 'close' follows
  socket.on('close', () => {
    service = undefined
    for (const { reject, timer } of pending.values()) {
      clearTimeout(timer)
      reject(noResponse())
    }
    pending.clear()
    setTimeout(() => reach(Math.min(wait * 2, 2000)), wait)
  })
  createInterface({ input: socket }).on('line', (line) => void heard(line, socket)).on('error', () => {})
}

async function stop() {
  await bridge?.unpublish()
  process.exit(0) // whatever started this starts it again
}
process.on('SIGTERM', () => void stop())
process.on('SIGINT', () => void stop())
reach()
