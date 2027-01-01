// Runs inside the bench, started by `bench.sh house`: our own service, with made-up settings, against the
// real Zigbee2MQTT. A line that starts with "please" is for bench.sh, which can stop and start the others.
import { execFileSync, spawn } from 'node:child_process'
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import http from 'node:http'
import { connect, failures, last, listen, password, say, send, sleep, until, zigbeeStick as stick } from './tools.mjs'

const json = JSON.stringify
const FOLDER = '/bench/house-files'
mkdirSync(FOLDER)
const write = (name, text) => writeFileSync(`${FOLDER}/${name}`, text, { mode: 0o600 })
write('mqtt-password', password('house'))
write('phone-key', 'made-up-key')
write('still-here', 'http://127.0.0.1:7140/still-here')
const [, key, hash] = execFileSync('/bench/house', ['new-key'], { encoding: 'utf8' }).match(/: (\S+)\n.*: (\S+)/)

// It is always about noon there, because no rule can be set close to midnight.
const zone = 12 - new Date().getUTCHours()
const time_zone = `Etc/GMT${zone > 0 ? '-' : '+'}${Math.abs(zone)}`
const at = (time) => new Date(time + zone * 3_600_000).toISOString().slice(11, 16)
const MINUTE = 60_000

const settings = (on, off) => `
listen = "127.0.0.1:7117"
time_zone = "${time_zone}"

[[devices]]
name = "urchin-lamp"
label = "Lamp"
kind = "light"
zigbee = "urchin-lamp"
dimmable = true

[[devices]]
name = "otter-kettle"
label = "Kettle"
kind = "plug"
zigbee = "otter-kettle"
has_meter = true

[[devices]]
name = "mussel-sink"
label = "Sink leak sensor"
kind = "leak"
zigbee = "mussel-sink"
silent_after_minutes = 1

[mqtt]
address = "192.0.2.20"
user = "house"
password_file = "mqtt-password"
zigbee2mqtt = "zigbee2mqtt"

[warnings]
send_to = "http://127.0.0.1:7140/tide-cottage"
key_file = "phone-key"
still_here_file = "still-here"

[[timed]]
name = "kettle-on"
at = "${at(on)}"
turn = "on"
devices = ["otter-kettle"]

[[timed]]
name = "kettle-off"
at = "${at(off)}"
turn = "off"
devices = ["otter-kettle"]

[[heats_again]]
name = "kettle-again"
plug = "otter-kettle"
watts = 700
seconds = 5
after_minutes = 1

[[callers]]
name = "agent"
key_hash = "${hash}"
devices = "all"
may = ["read", "control"]
`

// The phone that gets the warnings.
const texts = []
http
	.createServer(async (request, response) => {
		let text = ''
		for await (const part of request) text += part
		if (request.url === '/tide-cottage') texts.push(text)
		response.end()
	})
	.listen(7140, '127.0.0.1')

let log = ''
let house
const start = (on, off) => {
	write('house.toml', settings(on, off))
	house = spawn('/bench/house', ['run', `${FOLDER}/house.toml`])
	for (const out of [house.stdout, house.stderr]) out.on('data', (data) => (log += data))
}
const ask = async (name, state) => {
	const change = state && { method: 'PATCH', body: json({ state }) }
	const headers = { authorization: `Bearer ${key}`, 'content-type': 'application/json' }
	const answer = await fetch(`http://127.0.0.1:7117/devices/${name}`, { headers, ...change })
	return change || !answer.ok ? answer.status : (await answer.json()).state
}
const is = (name, state) => async () => json(await ask(name).catch(() => null)) === json(state)
const orders = async (name) => (await stick())[name].orders.map(({ order }) => order)
const ON = { on: true }
const OFF = { on: false }
const kettle = (state) => ask('otter-kettle', state)
const play = (device, wish) => stick({ device, ...wish })
const warned = (part) => texts.filter((text) => text.includes(part)).length

async function check() {
	const all = await listen('watcher')
	const mine = await listen('house', ['zigbee2mqtt/#'])
	const other = await connect('other')
	const seen = (device) => last(all, `zigbee2mqtt/${device}`).last_seen
	const there = () => last(all, 'zigbee2mqtt/bridge/state').state
	// The rule needs some time before it, for the first checks.
	const rule = Math.ceil((Date.now() + 100_000) / MINUTE) * MINUTE

	start(rule, rule + 15 * MINUTE)
	say(await until(60, is('otter-kettle', OFF)), 'the plug is known once it has answered')
	say((await ask('mussel-sink')) === 'unknown', 'the leak sensor is unknown until it says something')

	// --- Orders.
	say((await kettle(ON)) === 204 && (await stick())['otter-kettle'].on && (await is('otter-kettle', ON)()), 'on is done when the plug says so')
	say((await kettle(OFF)) === 204 && !(await stick())['otter-kettle'].on && (await is('otter-kettle', OFF)()), 'off too')
	// It goes on telling its volts, so there is always a message right after an order. Without
	// `optimistic: false` in zigbee/configuration.yaml, that one would look like "done".
	await play('otter-kettle', { stuck: true })
	const chat = setInterval(() => play('otter-kettle', { volts: 225 + (Date.now() % 4) }), 50)
	const talks = await until(20, () => last(all, 'zigbee2mqtt/otter-kettle').voltage < 230)
	const stuck = await kettle(ON)
	clearInterval(chat)
	say(talks && stuck === 504 && (await is('otter-kettle', OFF)()), 'a plug that takes the order and does nothing: not confirmed, and it is shown as off')
	await play('otter-kettle', { stuck: false, deaf: true })
	const before = (await orders('otter-kettle')).length
	say((await kettle(ON)) === 504 && (await is('otter-kettle', 'unknown')()), 'a plug that doesn\'t answer: not confirmed, and then unknown')
	await play('otter-kettle', { deaf: false })
	await until(25, is('otter-kettle', ON))
	const late = (await orders('otter-kettle')).length > before
	console.log(`  note   back seconds later, the plug ${late ? 'still gets' : 'does not get'} that order from Zigbee2MQTT`)
	if (late) say(await is('otter-kettle', ON)(), 'and what it did is shown')
	await kettle(OFF)
	await until(5, is('otter-kettle', OFF))

	// --- What `house` may do.
	const five = await connect('house', { protocolVersion: 5 })
	const refused = [
		'limpet-plug/set',
		'limpet-plug/get',
		'mussel-sink/set',
		'bridge/request/permit_join',
		'bridge/request/restart',
		'bridge/request/options',
		'bridge/request/device/rename',
		'bridge/request/extension/save',
	]
	const taken = await Promise.all(refused.map((topic) => send(five, [`zigbee2mqtt/${topic}`, json({ state: 'ON' })])))
	say(!taken.includes(true), 'the broker refuses its account the other plug and every request to Zigbee2MQTT itself')
	say((await ask('limpet-plug', ON)) === 404, 'our own service doesn\'t know the other plug')
	const strange = mine.filter((m) => !/^zigbee2mqtt\/(urchin-lamp|otter-kettle|mussel-sink|bridge\/state)$/.test(m.topic))
	say(mine.length > 0 && strange.length === 0, `with a wildcard its account gets only its own topics${strange.map((m) => ` ${m.topic}`).join('')}`)

	// --- Water.
	await play('mussel-sink', { battery: 90 })
	const word = await until(5, () => last(all, 'zigbee2mqtt/mussel-sink').battery === 90)
	await sleep(1000)
	say(word && (await ask('mussel-sink')) === 'unknown', 'a word about its battery says nothing about water')
	await play('mussel-sink', { wet: true })
	say(await until(5, is('mussel-sink', 'wet')), 'wet is wet')
	await play('mussel-sink', { battery: 80 })
	await play('mussel-sink', { wet: true })
	const more = await until(5, () => last(all, 'zigbee2mqtt/mussel-sink').battery === 80)
	await sleep(1000)
	say(more && (await is('mussel-sink', 'wet')()) && warned('there is water') === 1, 'one warning, and after a word about its battery it is still wet')
	await play('mussel-sink', { wet: false })
	const spoke = Date.now()
	say(await until(5, is('mussel-sink', 'dry')), 'dry is dry')

	// --- Somebody else on the same broker, such as Home Assistant. It starts, and Zigbee2MQTT then sends
	// all that it remembers once more, half a minute later.
	await send(other, ['zigbee2mqtt/urchin-lamp/set', json({ state: 'ON', brightness: 127 })])
	say(await until(5, is('urchin-lamp', { brightness: 50, on: true })), 'an order by somebody else shows up here')
	await send(other, ['homeassistant/status', 'online'])
	const born = Date.now()

	// --- The rule at a set time, and off when it heats again.
	const early = await orders('otter-kettle')
	say(Date.now() < rule && early.at(-1) === 'off', 'before its time, the rule does nothing')
	const by = (time) => (time - Date.now()) / 1000 + 5
	say((await until(by(rule), is('otter-kettle', ON))) && Date.now() >= rule, 'at its time, and within five seconds, the rule turns the plug on')
	// Between its watts, the plug also says its volts. Zigbee2MQTT then repeats the last watts.
	const heat = async (time) => {
		await play('otter-kettle', { watts: 900 })
		for (let volts = 229; Date.now() < time; volts = 459 - volts) {
			await sleep(2000)
			await play('otter-kettle', { volts })
		}
		await play('otter-kettle', { watts: 0 })
	}
	const quiet = until(100, () => warned('went quiet') > 0)
	await heat(rule + 15_000)
	say(await is('otter-kettle', ON)(), 'the first heating may take as long as it does')
	await sleep(10_000)
	await heat(rule + 64_000)
	say(await is('otter-kettle', ON)(), 'a pause in it changes nothing, when it goes on before the minutes are over')
	await sleep(rule + 68_000 - Date.now())
	const again = heat(rule + 85_000)
	say((await until(15, is('otter-kettle', OFF))) && !(await stick())['otter-kettle'].on, 'heating again after that turns it off, by the watts that Zigbee2MQTT sends')
	await again
	say((await quiet) && Date.now() - spoke > MINUTE && (await is('mussel-sink', 'unknown')()), 'a leak sensor that is quiet for too long is reported, and unknown')
	say(all.some((m) => m.at > born + 25_000 && m.topic === 'zigbee2mqtt/bridge/state'), 'meanwhile Zigbee2MQTT sent all that it remembers once more')
	say(json(await orders('urchin-lamp')) === json(['level 127']), 'nobody fought over the lamp: it got the one order')

	// --- Zigbee2MQTT is gone, and comes back.
	const unknown = async () => (await Promise.all(['urchin-lamp', 'otter-kettle', 'mussel-sink'].map((name) => is(name, 'unknown')()))).every(Boolean)
	await play('mussel-sink', { wet: false })
	await until(5, is('mussel-sink', 'dry'))
	const count = json([await orders('urchin-lamp'), await orders('otter-kettle'), await orders('limpet-plug')])
	const same = async () => json([await orders('urchin-lamp'), await orders('otter-kettle'), await orders('limpet-plug')]) === count
	for (const [way, verb] of [['stop', 'is stopped'], ['kill', 'crashes']]) {
		console.log(`please ${way} zigbee`)
		say(await until(30, unknown), `Zigbee2MQTT ${verb}: everything is unknown`)
		say((await kettle(ON)) === 502, 'an order is refused at once')
		await send(other, ['zigbee2mqtt/otter-kettle/set', json({ state: 'ON' })])
		// This one nobody hears.
		await play('mussel-sink', { wet: true })
		const old = seen('mussel-sink')
		const back = Date.now()
		console.log('please start zigbee')
		say(await until(60, is('otter-kettle', OFF)) && (await until(10, async () => (await ask('urchin-lamp')) !== 'unknown')), 'it is back: what can be asked is known again')
		const again = await until(20, () => all.some((m) => m.at > back && m.topic === 'zigbee2mqtt/mussel-sink'))
		say(again && seen('mussel-sink') <= old && (await ask('mussel-sink')) === 'unknown', 'what it remembers of the leak sensor comes with its old time, and doesn\'t count')
		await play('mussel-sink', { battery: 70 })
		await sleep(1500)
		say(seen('mussel-sink') > old && (await ask('mussel-sink')) === 'unknown', 'nor does it say "dry" after a word about the battery')
		await play('mussel-sink', { wet: false })
		say(await until(5, is('mussel-sink', 'dry')), 'only when the sensor says so')
	}
	say(await same(), 'no device got an order from before')

	// --- The broker too.
	console.log('please stop broker')
	say(await until(30, unknown), 'the broker is gone: everything is unknown')
	say((await kettle(ON)) === 502, 'an order is refused at once')
	console.log('please start broker')
	say(await until(60, is('otter-kettle', OFF)), 'it is back: the plug is known once it has answered')
	await until(20, () => there() === 'online')
	await sleep(5000)
	say((await ask('mussel-sink')) === 'unknown', 'the leak sensor isn\'t, although Zigbee2MQTT sends its last "dry" again')
	await play('mussel-sink', { wet: false })
	say(await until(5, is('mussel-sink', 'dry')), 'only when the sensor says so')
	say(await same(), 'no device got an order from before')

	say(texts.length === 2, `the phone got two texts in all: ${json(texts)}`)

	// --- We start again too, with the other half of the rule.
	say((await kettle(ON)) === 204, 'the plug is on')
	const done = await orders('otter-kettle')
	house.kill()
	await sleep(1000)
	const end = Math.ceil((Date.now() + 20_000) / MINUTE) * MINUTE
	start(end - 10 * MINUTE, end)
	await until(30, is('otter-kettle', ON))
	say((await until(by(end), is('otter-kettle', OFF))) && Date.now() >= end, 'at its time, and within five seconds, the rule turns the plug off')
	say(json((await orders('otter-kettle')).slice(done.length)) === json(['off']), 'and the one that turns it on didn\'t run late')

	say((await orders('limpet-plug')).length === 0 && !(await stick())['limpet-plug'].on, 'in all that time the other plug got no order')
	say((await stick()).permit_join === 0, 'and nobody let a new device in')
}

await check().catch((error) => say(false, error.stack))
house?.kill()
if (failures()) console.log(log)
process.exit(failures() ? 1 : 0)
