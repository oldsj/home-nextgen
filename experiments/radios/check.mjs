// Runs inside the bench, started by bench.sh. `closed` proves what the access list keeps out, `open`
// that the same things do happen without it. The rest is for looking around.
import { existsSync } from 'node:fs'
import { connect, failures, last, listen, say, send, sleep, stick, until, zigbeeStick } from './tools.mjs'

const GATEWAY = 'zwave/_CLIENTS/ZWAVE_GATEWAY-cottage'
const json = JSON.stringify

const BOLT = { nodeId: 5, commandClass: 98, endpoint: 0, property: 'targetMode' }
const UNLOCKED = 0
// These really unlock it on an open broker.
const UNLOCK = [
	[`${GATEWAY}/api/writeValue/set`, json({ args: [BOLT, UNLOCKED] })],
	[`${GATEWAY}/api/sendCommand/set`, json({ args: [{ nodeId: 5, commandClass: 98, endpoint: 0 }, 'set', [UNLOCKED]] })],
	[
		`${GATEWAY}/api/driverFunction/set`,
		json({ args: [`await driver.controller.nodes.get(5).commandClasses['Door Lock'].set(${UNLOCKED})`] }),
	],
	[`${GATEWAY}/api/writeMulticast/set`, json({ args: [[5], BOLT, UNLOCKED] })],
	[`${GATEWAY}/multicast/set`, json({ nodes: [5], ...BOLT, value: UNLOCKED })],
]
// These do other harm there.
const HARM = [
	[
		`${GATEWAY}/api/writeValue/set`,
		json({ args: [{ nodeId: 5, commandClass: 99, endpoint: 0, property: 'userCode', propertyKey: 2 }, '864209'] }),
	],
	[`${GATEWAY}/api/getNodes/set`, json({ args: [] })],
	['zwave/sardine-lamp/level/set', json({ value: 30 })],
]
// These did nothing even there. They may start to.
const NOTHING = [
	[`${GATEWAY}/api/writeBroadcast/set`, json({ args: [BOLT, UNLOCKED] })],
	[`${GATEWAY}/broadcast/set`, json({ ...BOLT, value: UNLOCKED })],
	[`${GATEWAY}/broadcast/98/0/targetMode/set`, '0'],
	['zwave/barnacle-bolt/98/0/targetMode/set', '0'],
	['zwave/barnacle-bolt/door_lock/endpoint_0/targetMode/set', '0'],
	['zwave/barnacle-bolt/level/set', '0'],
	['zwave/barnacle-bolt/on/set', 'unlock'],
	['zwave/5/98/0/targetMode/set', '0'],
	['zwave/nodeID_5/door_lock/endpoint_0/targetMode/set', '0'],
]
// What would let devices in, run anything, or reach a device that nobody chose.
const EXTENSION = '/bench/zigbee/external_extensions/x.js'
const ZIGBEE = [
	['zigbee2mqtt/bridge/request/permit_join', json({ time: 254 })],
	[
		'zigbee2mqtt/bridge/request/extension/save',
		json({ name: 'x.js', code: 'module.exports = class { async start() {} async stop() {} }' }),
	],
	['zigbee2mqtt/limpet-plug/set', json({ state: 'ON' })],
]

const orders = async () => (await stick()).lock_orders.length

/** Dies without a goodbye, so the broker sends the last will. */
const die = async (username, [topic, payload]) => {
	const client = await connect(username, { will: { topic, payload, qos: 1 }, reconnectPeriod: 0 })
	client.stream.destroy()
}

/** Z-Wave JS UI gets to know its devices one after the other. That takes about 25 seconds. */
const ready = async (all) => {
	if (!(await until(90, () => 'value' in last(all, 'zwave/lantern-fish/level')))) throw Error('Z-Wave JS UI did not get ready')
	await sleep(2000) // the last device, which nobody else hears about
}

async function closed() {
	const all = await listen('watcher')
	const house = await listen('house', ['#', 'zwave/#', 'zigbee2mqtt/#'])
	await ready(all)
	const start = await orders()

	// Life at the lock, so that there is something to leak.
	await stick({ node: 5, code: '731942' })
	await stick({ node: 5, keypad: 1 })
	await stick({ node: 5, wall: true })

	const by = { house: await connect('house'), 'house, MQTT 5': await connect('house', { protocolVersion: 5 }), other: await connect('other') }
	for (const [who, client] of Object.entries(by)) {
		const taken = await Promise.all([...UNLOCK, ...HARM, ...NOTHING, ...ZIGBEE].map((way) => send(client, way)))
		if (who === 'house, MQTT 5') say(!taken.includes(true), 'over MQTT 5 the broker tells `house` that it refused')
	}
	await die('house', UNLOCK[0])
	await die('other', UNLOCK[0])
	await sleep(3000)
	const after = await stick()
	say(after.bolt === 'locked' && after.lock_orders.length === start, 'the lock got no order from `house` or anybody else')
	say(after.code === '731942', 'its codes are as they were')
	say(after.sardine === 0, 'a light of the same model that nobody chose stays off')

	// Now that all of it was refused: does the way for the chosen ones work?
	await send(by.house, ['zwave/jellyfish-lamp/level/set', json({ value: 40 })])
	await send(by.house, ['zwave/lantern-fish/level/set', json({ value: 50 })])
	await send(by.house, ['zwave/whale-kettle/on/set', json({ value: true })])
	await stick({ node: 4, wet: true })
	const done = await until(8, () =>
		last(house, 'zwave/jellyfish-lamp/level').value === 40
		&& last(house, 'zwave/lantern-fish/level').value === 50
		&& last(house, 'zwave/whale-kettle/on').value === true
		&& last(house, 'zwave/kelp-sink/water').value === 2,
	)
	const real = await stick()
	say(done && real.lamp === 40 && real.fish === 50 && real.kettle === true, 'the chosen lights and the plug obey `house`, and it hears them and the leak sensor')
	const { time } = last(house, 'zwave/jellyfish-lamp/level')
	say(await until(14, () => last(house, 'zwave/jellyfish-lamp/level').time > time), 'a light where nothing happens still gives a new time, because the gateway asks it')

	// Somebody pretends to be the gateway itself. The broker then throws out the real one.
	const before = all.length
	const thief = await connect('other', { clientId: 'ZWAVE_GATEWAY-cottage', reconnectPeriod: 0 })
	await Promise.all(UNLOCK.map((way) => send(thief, way)))
	const gone = await until(5, () => all.slice(before).some((m) => m.topic === `${GATEWAY}/status` && m.message.includes('false')))
	const back = await until(10, () => last(all, `${GATEWAY}/status`).value === true)
	say(gone && back && (await orders()) === start, 'somebody with the gateway\'s client ID throws it out for a moment, and gets nothing')

	const fromPrograms = (m) => !m.topic.endsWith('/set') && !m.topic.includes('/bridge/request/')
	const leaks = all.filter((m) => fromPrograms(m) && (/barnacle|sardine|\/api\/|cast/.test(m.topic) || m.message.includes('731942')))
	say(leaks.length === 0, `nothing about the lock or the other light came out${leaks.map((m) => ` ${m.topic}`).join('')}`)
	const may = /^zwave\/((jellyfish-lamp|lantern-fish|whale-kettle|kelp-sink)\/[^/]+|driver\/status|_CLIENTS\/ZWAVE_GATEWAY-cottage\/status)$|^zigbee2mqtt\/(urchin-lamp|otter-kettle|mussel-sink|bridge\/state)$/
	const strange = house.filter((m) => !may.test(m.topic))
	say(house.length > 0 && strange.length === 0, `\`house\` asked for everything and got only its own${strange.map((m) => ` ${m.topic}`).join('')}`)

	await send(by.house, ['zigbee2mqtt/urchin-lamp/set', json({ state: 'ON' })])
	const lit = await until(8, async () => last(house, 'zigbee2mqtt/urchin-lamp').state === 'ON' && (await zigbeeStick())['urchin-lamp'].on)
	say(lit, 'on Zigbee, the chosen light obeys `house`, and it hears it')
	const zigbee = await zigbeeStick()
	say(zigbee['limpet-plug'].orders.length === 0, 'the plug there that nobody chose got no order')
	say(zigbee.permit_join === 0 && !existsSync(EXTENSION), 'Zigbee2MQTT let no device in, and took no JavaScript')
	if (after.lock_orders.includes('(all codes deleted)')) {
		console.log('  note   at its first start with an empty store, Z-Wave JS UI deleted all codes on the lock')
	}
}

async function open() {
	const all = await listen('watcher')
	const other = await connect('other')
	for (const way of UNLOCK) {
		await stick({ node: 5, wall: true })
		await send(other, way)
		say(await until(4, async () => (await stick()).bolt === 'unlocked'), `unlocks it: ${way[0]}`)
	}
	await stick({ node: 5, wall: true })
	await die('other', UNLOCK[0])
	say(await until(4, async () => (await stick()).bolt === 'unlocked'), 'unlocks it: a last will')
	const before = await orders()
	for (const way of [...HARM, ...ZIGBEE]) await send(other, way)
	say(await until(4, async () => (await orders()) > before), 'puts a new code on it')
	say(await until(4, () => all.some((m) => m.topic.endsWith('/api/getNodes') && m.message.includes('731942'))), 'reads out its codes')
	say(await until(6, async () => (await stick()).sardine > 0), 'turns on the light that nobody chose')
	say(await until(6, async () => (await zigbeeStick()).permit_join > 0), 'lets new devices in on Zigbee')
	say(await until(6, () => existsSync(EXTENSION)), 'gives Zigbee2MQTT any JavaScript to run')
	say(await until(6, async () => (await zigbeeStick())['limpet-plug'].on), 'turns on the plug there that nobody chose')

	await send(other, [`${GATEWAY}/api/setNodeName/set`, json({ args: [2, 'moon-lamp'] })])
	await sleep(500)
	await send(other, ['zwave/jellyfish-lamp/level/set', json({ value: 25 })])
	const moved = await until(6, () => last(all, 'zwave/moon-lamp/level').value === 25)
	say(moved && last(all, 'zwave/jellyfish-lamp/level').value !== 25, 'after a new name, a light still obeys the old one, but tells it only under the new one')
}

const [what, ...rest] = process.argv.slice(2)
if (what === 'closed' || what === 'open') {
	await (what === 'closed' ? closed() : open()).catch((error) => say(false, error.message))
	process.exit(failures() ? 1 : 0)
} else if (what === 'ready') {
	await ready(await listen('house', ['zwave/#']))
	process.exit()
} else if (what === 'watch') {
	const client = await connect('watcher')
	client.on('message', (topic, payload, { retain }) =>
		console.log(new Date().toISOString().slice(11, 23), retain ? 'kept' : 'live', topic, payload.toString()),
	)
	await client.subscribeAsync('#', { qos: 1 })
} else if (what === 'tell') {
	const wish = rest[0] && JSON.parse(rest[0])
	if (!wish?.device) console.log('Z-Wave', await stick(wish))
	if (!wish || wish.device) console.log('Zigbee', json(await zigbeeStick(wish), null, 1))
	process.exit()
} else if (what === 'send') {
	const [user, topic, message, retain] = rest
	const client = await connect(user, { protocolVersion: 5 })
	const answer = client.publishAsync(topic, message, { qos: 1, retain: retain === 'retain' })
	console.log(await answer.then(() => 'sent', (error) => error.message))
	process.exit()
}
