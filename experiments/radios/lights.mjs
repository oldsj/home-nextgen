// Runs inside the bench, started by `bench.sh lights`: our own service and `zwave-lights`, with made-up
// settings, against the real Z-Wave JS UI. A line that starts with "please" is for bench.sh, which can stop and
// start the others.
import { execFileSync, spawn } from 'node:child_process'
import { chownSync, mkdirSync, writeFileSync } from 'node:fs'
import { connect } from 'node:net'
import { failures, say, sleep, stick, until } from './tools.mjs'

const json = JSON.stringify
const FOLDER = '/bench/lights-files'
const CODE = '731942'
// The user in the image of `zwave-lights`.
const USER = 65532
mkdirSync(FOLDER)
const write = (name, text) => writeFileSync(`${FOLDER}/${name}`, text, { mode: 0o600 })
const [, key, hash] = execFileSync('/bench/house', ['new-key'], { encoding: 'utf8' }).match(/: (\S+)\n.*: (\S+)/)
execFileSync('/bench/zwave-lights', ['new-keys', FOLDER])

// What we call each of them, its node, and what it is for both settings. The lock is in there by mistake, and so is
// a lamp with the numbers of another model.
const ALL = {
	'jellyfish-lamp': { node: 2, kind: 'dimmer', model: 1 },
	'whale-kettle': { node: 3, kind: 'switch', model: 2, plug: true },
	'lantern-fish': { node: 6, kind: 'dimmer', model: 5 },
	'coral-wall': { node: 8, kind: 'switch', model: 6 },
	'cove-lamp': { node: 9, kind: 'dimmer', model: 7 },
	'barnacle-bolt': { node: 5, kind: 'switch', model: 4 },
	'sardine-lamp': { node: 7, kind: 'dimmer', model: 9 },
}
const NEVER = ['barnacle-bolt', 'sardine-lamp']
const OURS = Object.keys(ALL).filter((name) => !NEVER.includes(name))

/** The settings of `zwave-lights`, which may have something more at the top. */
const settings = (first) =>
	write(
		'zwave-lights.toml',
		`${first}radio = "127.0.0.1:3000"
house = "192.0.2.30:8770"
keys = "zwave-lights.pem"
${Object.entries(ALL)
	.map(([name, it]) => `[[light]]\nname = "${name}"\nnode = ${it.node}\nkind = "${it.kind}"\nmodel = [0xfff0, 1, ${it.model}]\n`)
	.join('')}`,
	)
settings('')
for (const file of ['zwave-lights.toml', 'zwave-lights.pem']) chownSync(`${FOLDER}/${file}`, USER, USER)
write(
	'house.toml',
	`listen = "127.0.0.1:7117"
${Object.entries(ALL)
	.map(([name, it]) => `[[devices]]\nname = "${name}"\nkind = ${it.plug ? '"plug"' : `"light"\ndimmable = ${it.kind === 'dimmer'}`}\n`)
	.join('')}
[zwave_lights]
listen = "0.0.0.0:8770"
only_on = "eth0"
keys_file = "house.pem"
devices = ${json(Object.keys(ALL))}

[[callers]]
name = "agent"
key_hash = "${hash}"
devices = "all"
may = ["read", "control"]
`,
)

let log = ''
let house
const start = () => {
	house = spawn('/bench/house', ['run', `${FOLDER}/house.toml`])
	for (const out of [house.stdout, house.stderr]) out.on('data', (data) => (log += data))
}
const ask = async (name, state) => {
	const change = state && { method: 'PATCH', body: json({ state }) }
	const headers = { authorization: `Bearer ${key}`, 'content-type': 'application/json' }
	const answer = await fetch(`http://127.0.0.1:7117/devices/${name}`, { headers, ...change })
	return change || !answer.ok ? answer.status : (await answer.json()).state
}
const now = (name) => ask(name).catch(() => 'unknown')
const is = (name, on, brightness) => async () => {
	const state = await now(name)
	return state.on === on && (brightness === undefined || state.brightness === brightness)
}
const ON = { on: true }
const OFF = { on: false }
const known = async () => (await Promise.all(OURS.map(now))).every((state) => state !== 'unknown')
const unknown = async () => (await Promise.all(OURS.map(now))).every((state) => state === 'unknown')
const told = async (name) => (await stick()).told[ALL[name].node]
const allTold = async () => json((await stick()).told)
const seconds = (since) => `${((performance.now() - since) / 1000).toFixed(1)} s`
const note = (text) => console.log(`  note   ${text}`)
/** Until all is known and nobody asks any more. */
const calm = async (why) => {
	const since = performance.now()
	say(await until(60, known), `${why}: all of them are known again, after ${seconds(since)}`)
	await sleep(1500)
}

/** Somebody else, such as Home Assistant, who uses the same server and the same lights. */
const other = async () => {
	let socket
	let nodes = []
	let code = false
	const say = (message) => socket.send(json(message))
	const ready = async () => {
		socket = new WebSocket('ws://gateway:3000')
		await new Promise((resolve) => ['open', 'error'].map((what) => socket.addEventListener(what, resolve)))
		if (socket.readyState !== WebSocket.OPEN) return false
		socket.addEventListener('message', ({ data }) => {
			nodes = JSON.parse(data).result?.state?.nodes ?? nodes
			code ||= data.includes(CODE)
		})
		say({ messageId: 'a', command: 'initialize', schemaVersion: 40 })
		say({ messageId: 'b', command: 'start_listening' })
		await sleep(1000)
		if (nodes.length === 9 && nodes.every((node) => node.ready)) return true
		socket.close()
		return false
	}
	if (!(await until(120, ready))) throw Error('Z-Wave JS UI did not get ready')
	return {
		set: (node, commandClass, value) =>
			say({
				messageId: 'c',
				command: 'node.set_value',
				nodeId: node,
				valueId: { commandClass, endpoint: 0, property: 'targetValue' },
				value,
			}),
		hearsTheCode: () => code,
		close: () => socket.close(),
	}
}

async function check() {
	// At its first start Z-Wave JS clears the codes of a new lock by itself. Nothing of ours runs before that.
	const else_ = await other()
	await stick({ node: 5, code: CODE })
	say(await until(10, else_.hearsTheCode), 'who listens to everything hears the code of the lock, so there is something to leak')
	const before = (await stick()).lock_orders
	start()
	console.log('please start lights')
	say(await until(90, known), 'the chosen lights and plugs are known once they have answered')
	const refused = await Promise.all(NEVER.map(async (name) => (await now(name)) === 'unknown' && (await ask(name, ON)) === 502))
	say(!refused.includes(false), 'the lock and a lamp of another model, both in the settings by mistake: unknown, and no order')

	const knock = (host) =>
		new Promise((resolve) => {
			const socket = connect(8770, host, () => resolve(socket.destroy() && 'open')).on('error', (error) => resolve(error.code))
		})
	say((await knock('127.0.0.1')) === 'ECONNREFUSED', 'our service listens on one interface, and nobody gets in by another one')

	// --- Orders.
	const since = performance.now()
	say((await ask('jellyfish-lamp', { on: true, brightness: 40 })) === 204 && (await stick()).lamp === 40, `a brightness is done when the lamp is there, after ${seconds(since)}`)
	say((await ask('jellyfish-lamp', OFF)) === 204 && (await stick()).lamp === 0, 'off too')
	say((await ask('whale-kettle', ON)) === 204 && (await stick()).kettle, 'a plug')
	say((await ask('coral-wall', ON)) === 204 && (await stick()).coral, 'a switch on the wall')
	say((await ask('lantern-fish', { on: true, brightness: 100 })) === 204 && (await stick()).fish === 99, 'a dimmer that is encrypted and confirms an order')
	await stick({ node: 9, fade: 7000, tells: ['middle'] })
	say((await ask('cove-lamp', { on: true, brightness: 100 })) === 204 && (await stick()).nameless === 99, 'one that takes seven seconds, and tells only its level on the way')
	await stick({ node: 9, fade: 4000, tells: ['middle', 'end'] })

	// --- Somebody at the wall. We look every few milliseconds.
	const times = []
	for (const [name, on, brightness] of [
		['jellyfish-lamp', true, 30],
		['jellyfish-lamp', false],
		['whale-kettle', false],
		['coral-wall', false],
		['lantern-fish', true, 20],
		['cove-lamp', true, 60],
		['cove-lamp', false],
	]) {
		const wall = ALL[name].kind === 'switch' ? on : (brightness ?? 0)
		const tapped = performance.now()
		await stick({ node: ALL[name].node, wall })
		for (const end = tapped + 5000; performance.now() < end && !(await is(name, on, brightness)()); ) await sleep(4)
		times.push(Math.round(performance.now() - tapped))
		await sleep(1200)
	}
	say(Math.max(...times) < 1500, `a tap at the wall is here after ${times.join(', ')} ms`)
	await stick({ node: 9, says: 60 })
	await sleep(500)
	const early = await is('cove-lamp', false)()
	await stick({ node: 9, silently: 60 })
	say(early && (await until(5, is('cove-lamp', true, 60))), 'a lamp that says where it goes before it is on its way: it is asked until it is there')
	await stick({ node: 9, wall: 50 })
	await until(5, is('cove-lamp', true, 50))
	await sleep(11_000)
	await stick({ node: 9, silently: 0 })
	const quiet = await told('cove-lamp')
	say((await ask('cove-lamp', { brightness: 70 })) === 204 && json(await told('cove-lamp')) === json(quiet) && (await is('cove-lamp', false, 70)()), 'a brightness for a lamp that somebody turned off, and that did not tell: it stays off')

	// --- One that does nothing, and one that isn't there.
	await stick({ node: 3, stuck: true })
	say((await ask('whale-kettle', ON)) === 504 && (await is('whale-kettle', false)()), 'a plug that says yes and does nothing: not confirmed, and it is shown as off')
	await stick({ node: 3, stuck: false })
	await stick({ node: 6, stuck: true })
	say((await ask('lantern-fish', { on: true, brightness: 80 })) === 504 && (await is('lantern-fish', true, 20)()), 'a dimmer that confirms the order and does nothing: the same')
	await stick({ node: 6, stuck: false })
	await stick({ node: 2, deaf: true })
	say((await ask('jellyfish-lamp', ON)) === 504 && (await now('jellyfish-lamp')) === 'unknown', "one that doesn't answer: not confirmed, and then unknown")
	say((await ask('coral-wall', ON)) === 204, 'the others go on')
	await stick({ node: 2, deaf: false })
	await stick({ node: 2, wall: 0 })
	say(await until(15, is('jellyfish-lamp', false)), 'it is back, and known once it has answered')

	// --- Somebody else on the same server.
	else_.set(6, 38, 55)
	say(await until(10, is('lantern-fish', true, 55)), 'an order by somebody else shows up here')
	const fish = (await told('lantern-fish')).length
	else_.set(6, 38, 10)
	await ask('lantern-fish', { on: true, brightness: 90 })
	await sleep(4000)
	const end = (await stick()).fish
	say((await told('lantern-fish')).length === fish + 2 && (await is('lantern-fish', true, end)()), 'both at once: one order each, nobody fights, and what came of it is shown')
	else_.close()

	// --- Far too many orders.
	const many = (await told('coral-wall')).length
	const answers = await Promise.all(Array.from({ length: 200 }, (_, i) => sleep(i * 10).then(() => ask('coral-wall', { on: i % 2 === 0 }))))
	const went = (await told('coral-wall')).length - many
	say(answers.at(-1) === 204 && went <= 25 && !(await stick()).coral, `200 orders in two seconds: ${went} of them went out, and the last one counts`)
	await sleep(3000)

	// --- Each part stops, crashes and freezes. An order that is given meanwhile never comes later.
	const count = await allTold()
	const same = async (why) => say((await allTold()) === count, `${why}: no order from before came late`)
	settings('stopped = true\n')
	const off = performance.now()
	say(await until(20, unknown), `\`stopped = true\` in the settings of \`zwave-lights\`: everything is unknown after ${seconds(off)}`)
	say((await ask('whale-kettle', ON)) === 502, 'an order is refused at once')
	settings('')
	await calm('without that line')
	await same('and')
	say(json((await stick()).lock_orders) === json(before), 'the lock got nothing from that')
	for (const [which, name, ways] of [
		['lights', '`zwave-lights`', ['stop', 'kill', 'pause']],
		['gateway', 'Z-Wave JS UI', ['stop', 'kill', 'pause']],
	]) {
		for (const way of ways) {
			const verb = { stop: 'stops', kill: 'crashes', pause: 'freezes' }[way]
			console.log(`please ${way} ${which}`)
			const gone = performance.now()
			const all = await until(20, unknown)
			say(all, `${name} ${verb}: everything is unknown after ${seconds(gone)}`)
			say((await ask('whale-kettle', ON)) === 502, 'an order is refused at once')
			console.log(`please ${way === 'pause' ? 'unpause' : 'start'} ${which}`)
			await calm('it is back')
			await same('and')
		}
	}
	for (const [signal, verb] of [['SIGTERM', 'stops'], ['SIGKILL', 'crashes']]) {
		house.kill(signal)
		await sleep(500)
		start()
		await calm(`our service ${verb} and starts`)
	}
	house.kill('SIGSTOP')
	const late = ask('whale-kettle', ON)
	await sleep(8000)
	house.kill('SIGCONT')
	const status = await late
	await calm('our service freezes for eight seconds')
	say(status === 204 || (await allTold()) === count, `an order that it got meanwhile was either done or never sent (${status})`)
	await ask('whale-kettle', OFF)

	// --- The stick. Z-Wave JS says nothing about a short loss, so it shows only when somebody wants something.
	await stick({ pulled: 6000 })
	const pulled = performance.now()
	const lost = await ask('coral-wall', ON)
	say(lost !== 204, `somebody pulls the stick out for six seconds: an order isn't done (${lost}, after ${seconds(pulled)})`)
	const after = (await told('coral-wall')).length
	await sleep(pulled + 8000 - performance.now())
	note(`the order from then ${(await told('coral-wall')).length > after || (await stick()).coral ? 'was carried out once the stick was back' : 'never came'}`)
	await calm('the stick is back')
	say(await is('coral-wall', (await stick()).coral)(), 'and what came of it is shown')

	const last = await stick()
	say(json(last.lock_orders) === json(before), `the lock got no order${last.lock_orders.slice(before.length).map((it) => ` ${it}`)}`)
	say(last.code === CODE && last.bolt === 'locked', 'it is locked and still has its code')
	say(last.told[7].length === 0 && last.sardine === 0, 'and the lamp that nobody let through got none either')
}

const begin = performance.now()
await check().catch((error) => say(false, error.stack))
house?.kill('SIGKILL')
note(`it took ${Math.round((performance.now() - begin) / 1000)} seconds`)
if (failures() || log.includes(CODE)) console.log(log)
process.exit(failures() ? 1 : 0)
