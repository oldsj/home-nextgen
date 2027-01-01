// A made-up Zigbee stick with made-up devices, for the real Zigbee2MQTT. It speaks what a stick with
// Texas Instruments' Z-Stack 3 speaks over its serial port, here over TCP, and only the few commands that
// Zigbee2MQTT uses once a network is there. Nothing here is a radio. A command that it doesn't know ends
// it, so that nothing is made up without anybody noticing.
//
// Over HTTP on port 5557, inside the bench only, the checks play the world:
//   GET /             how the devices really are, and every order that each of them got
//   POST /            {"device": "otter-kettle", "watts": 900}, {"device": "mussel-sink", "wet": true}, ...
const { readFileSync } = require('node:fs')
const http = require('node:http')
const net = require('node:net')

const settings = readFileSync('/bench/zigbee/configuration.yaml', 'utf8')
const setting = (name) => JSON.parse(settings.match(new RegExp(`^ *${name}: (.*)$`, 'm'))[1])

// --- The devices. `attributes` has what can be asked: a type and a value for each.
const BOOL = 0x10
const U8 = 0x20
const U16 = 0x21
const U24 = 0x22
const U48 = 0x25
const I16 = 0x29
const SIZE = { [BOOL]: 1, [U8]: 1, [U16]: 2, [U24]: 3, [U48]: 6, [I16]: 2 }
const ON_OFF = 0x0006
const LEVEL = 0x0008
const POWER = 0x0b04
const METER = 0x0702
const BATTERY = 0x0001
const ZONE = 0x0500

const plug = (nwk) => ({
	nwk,
	is: { on: false, watts: 0, volts: 230 },
	attributes: {
		[ON_OFF]: { 0x0000: [BOOL, (is) => Number(is.on)] },
		// Tenths of a watt, so that somebody has to divide.
		[POWER]: {
			0x0505: [U16, (is) => is.volts],
			0x0508: [U16, (is) => Math.round((is.on ? is.watts : 0) / (is.volts / 1000))],
			0x050b: [I16, (is) => (is.on ? is.watts : 0) * 10],
			0x0600: [U16, () => 1],
			0x0601: [U16, () => 1],
			0x0602: [U16, () => 1],
			0x0603: [U16, () => 1000],
			0x0604: [U16, () => 1],
			0x0605: [U16, () => 10],
		},
		[METER]: { 0x0000: [U48, () => 1234], 0x0301: [U24, () => 1], 0x0302: [U24, () => 1000] },
	},
})
const devices = {
	'urchin-lamp': {
		nwk: 0x1002,
		is: { on: false, level: 254 },
		attributes: {
			[ON_OFF]: { 0x0000: [BOOL, (is) => Number(is.on)] },
			[LEVEL]: { 0x0000: [U8, (is) => is.level] },
		},
	},
	'otter-kettle': plug(0x1003),
	'limpet-plug': plug(0x1004),
	'mussel-sink': {
		nwk: 0x1005,
		is: { wet: false, battery: 100 },
		attributes: { [BATTERY]: { 0x0021: [U8, (is) => is.battery * 2] } },
	},
}
for (const device of Object.values(devices)) {
	Object.assign(device, { orders: [], reports: new Set(), deaf: false, stuck: false })
}
// The others begin to speak when Zigbee2MQTT asks them to. This one sleeps, and is asked at its first word.
devices['mussel-sink'].reports.add(`${BATTERY}/${0x0021}`)
const find = (nwk) => Object.values(devices).find((device) => device.nwk === nwk)
let permit_join = 0 // how often it was told to let new devices in

// --- What the stick itself remembers: the network from the settings, already set up.
const COORDINATOR = Buffer.from([1, 0, 0, 0, 0, 0, 0, 2])
const key = Buffer.from(setting('network_key'))
const network = Buffer.alloc(110)
network[12] = 5 // encrypted
network[22] = setting('channel')
network.writeUInt16LE(setting('pan_id'), 33)
network.writeUInt32LE(2 ** setting('channel'), 36)
Buffer.from(setting('ext_pan_id')).reverse().copy(network, 53)
network[61] = 1
const memory = new Map([
	[0x21, network],
	[0x3a, Buffer.concat([Buffer.from([0]), key])],
	[0x3b, Buffer.concat([Buffer.from([0]), key])],
	[0x60, Buffer.from([0x55])], // Zigbee2MQTT's own mark that it set this one up
	[0x62, key],
	[0x63, Buffer.from([1])],
	[0x82, Buffer.alloc(21)],
])

// --- The serial port: 0xfe, a length, two bytes for the command, the rest, and a checksum.
const line = new Set()
const write = (type, system, command, ...parts) => {
	const data = Buffer.concat(parts.map((part) => (typeof part === 'number' ? Buffer.from([part]) : part)))
	const frame = Buffer.concat([Buffer.from([data.length, (type << 5) | system, command]), data])
	const sum = frame.reduce((all, byte) => all ^ byte, 0)
	for (const socket of line) socket.write(Buffer.concat([Buffer.from([0xfe]), frame, Buffer.from([sum])]))
}
const ANSWER = 3
const BY_ITSELF = 2
const u16 = (value) => Buffer.from([value & 0xff, value >> 8])
const [SYS, AF, ZDO, UTIL] = [1, 4, 5, 7]
const soon = (what, ms = 20) => setTimeout(what, ms)

const commands = {
	[SYS]: {
		0x00: () => write(BY_ITSELF, SYS, 0x80, 0, 2, 1, 2, 7, 1), // it was told to start again
		0x01: () => [u16(0x0659)],
		0x02: () => [Buffer.from([2, 1, 2, 7, 1]), Buffer.from(new Uint32Array([20230507]).buffer)],
		0x04: () => [COORDINATOR],
		0x13: (data) => [u16(memory.get(data.readUInt16LE(0))?.length ?? 0)],
		0x1c: (data) => {
			const value = memory.get(data.readUInt16LE(0)).subarray(data.readUInt16LE(2))
			return [0, value.length, value]
		},
		0x32: () => [0], // its tables are empty
	},
	[AF]: {
		0x00: () => [0],
		0x01(data) {
			const [nwk, cluster, id, length] = [data.readUInt16LE(0), data.readUInt16LE(4), data[6], data[9]]
			const device = find(nwk)
			// Like a real stick, it says whether anybody was there to take it.
			soon(() => write(BY_ITSELF, AF, 0x80, device.deaf ? 0xe9 : 0, 1, id))
			if (!device.deaf) soon(() => hear(device, cluster, data.subarray(10, 10 + length)), 40)
			return [0]
		},
		0x02(data) {
			soon(() => write(BY_ITSELF, AF, 0x80, 0, 1, data[14]))
			return [0]
		},
	},
	[ZDO]: {
		0x05(data) {
			soon(() => write(BY_ITSELF, ZDO, 0x85, data.subarray(0, 2), 0, data.subarray(2, 4), 0))
			return [0]
		},
		0x21(data) {
			if (!find(data.readUInt16LE(0)).deaf) soon(() => write(BY_ITSELF, ZDO, 0xa1, data.subarray(0, 2), 0))
			return [0]
		},
		0x36(data) {
			if (data[3] > 0) permit_join += 1
			soon(() => write(BY_ITSELF, ZDO, 0xb6, data.subarray(1, 3), 0))
			return [0]
		},
		0x00: () => [0], // nobody answers where a device is
		0x45: () => [0],
		0x4a: () => [0, u16(0), 0],
		0x50: () => [u16(0), 9, u16(setting('pan_id')), u16(0), Buffer.from(setting('ext_pan_id')).reverse(), Buffer.alloc(8), setting('channel')],
	},
	[UTIL]: {
		0x00: () => [0, COORDINATOR, u16(0), 7, 9, 0], // it is the coordinator, and running
		0x4a: () => [u16(0xfffe), u16(0xffff), 0xff],
	},
}

net
	.createServer((socket) => {
		line.add(socket)
		socket.on('close', () => line.delete(socket)).on('error', () => {})
		let rest = Buffer.alloc(0)
		socket.on('data', (data) => {
			rest = Buffer.concat([rest, data])
			while (rest.length > 4 && rest.length >= rest[1] + 5) {
				const [system, command, body] = [rest[2] & 0x1f, rest[3], rest.subarray(4, rest[1] + 4)]
				rest = rest.subarray(rest[1] + 5)
				const answer = commands[system]?.[command]
				if (!answer) throw Error(`unknown command ${system}/${command.toString(16)} ${body.toString('hex')}`)
				const parts = answer(body)
				if (parts) write(ANSWER, system, command, ...parts)
			}
		})
	})
	.listen(6638)

// --- What a device says and hears, in Zigbee's own language (ZCL).
let count = 0
const say = (device, cluster, ...parts) => {
	const message = Buffer.concat(parts.map((part) => (typeof part === 'number' ? Buffer.from([part]) : part)))
	count = (count + 1) & 0xff
	write(BY_ITSELF, AF, 0x81, u16(0), u16(cluster), u16(device.nwk), 1, 1, 0, 120, 0, Buffer.alloc(4), count, message.length, message)
}
const bytes = (device, [type, read]) => {
	const value = Buffer.alloc(SIZE[type])
	const [number, size] = [read(device.is), SIZE[type]]
	if (type === I16) value.writeIntLE(number, 0, size)
	else value.writeUIntLE(number, 0, size)
	return Buffer.concat([Buffer.from([type]), value])
}
/** By itself, and only what Zigbee2MQTT asked it to report. */
const report = (device, cluster, id) => {
	if (device.deaf || !device.reports.has(`${cluster}/${id}`)) return
	say(device, cluster, 0x18, count, 0x0a, u16(id), bytes(device, device.attributes[cluster][id]))
}
const change = (device, wish) => {
	Object.assign(device.is, wish)
	if ('on' in wish) report(device, ON_OFF, 0)
	if ('level' in wish) report(device, LEVEL, 0)
	if (device.attributes[POWER] && !('volts' in wish)) report(device, POWER, 0x050b)
	if ('volts' in wish) report(device, POWER, 0x0505)
	if ('battery' in wish) report(device, BATTERY, 0x0021)
}

function hear(device, cluster, message) {
	const [control, number, command] = message
	const rest = message.subarray(3)
	const known = device.attributes[cluster] ?? {}
	const answer = (...parts) => say(device, cluster, 0x18, number, ...parts)
	const taken = (status) => (control & 0x10 ? undefined : answer(0x0b, command, status))
	if ((control & 3) === 1) {
		// An order. One that is stuck says yes all the same.
		const order = cluster === ON_OFF ? ['off', 'on', 'toggle'][command] : cluster === LEVEL && [0, 4].includes(command) ? 'level' : undefined
		if (!order) return taken(0x81)
		device.orders.push({ order: order === 'level' ? `level ${rest[0]}` : order, at: Date.now() })
		taken(0)
		if (device.stuck) return
		const wish = {
			off: () => ({ on: false }),
			on: () => ({ on: true }),
			toggle: () => ({ on: !device.is.on }),
			level: () => ({ level: rest[0], ...(command === 4 && { on: rest[0] > 0 }) }),
		}[order]()
		return soon(() => change(device, wish))
	}
	if (command === 0x00) {
		const parts = []
		for (let at = 0; at < rest.length; at += 2) {
			const attribute = known[rest.readUInt16LE(at)]
			parts.push(rest.subarray(at, at + 2), attribute ? 0 : 0x86, ...(attribute ? [bytes(device, attribute)] : []))
		}
		return answer(0x01, ...parts)
	}
	if (command === 0x06) {
		// Which ones it should report. How often doesn't matter here: it says every change at once.
		for (const id of Object.keys(known)) device.reports.add(`${cluster}/${id}`)
		return answer(0x07, 0)
	}
	if (command !== 0x0b) taken(0x82)
}

// --- The world.
const play = {
	// Somebody at its own button.
	wall: (device, on) => change(device, { on }),
	watts: (device, watts) => change(device, { watts }),
	volts: (device, volts) => change(device, { volts }),
	battery: (device, battery) => change(device, { battery }),
	wet(device, wet) {
		device.is.wet = wet
		say(device, ZONE, 0x19, count, 0x00, u16(Number(wet)), 0, 0, u16(0))
	},
	// No power, or out of reach.
	deaf: (device, deaf) => Object.assign(device, { deaf }),
	// It says yes to every order and does nothing, like one with a broken relay.
	stuck: (device, stuck) => Object.assign(device, { stuck }),
}
http
	.createServer(async (request, response) => {
		let body = ''
		for await (const part of request) body += part
		if (request.method === 'POST') {
			const { device, ...wish } = JSON.parse(body)
			for (const [name, value] of Object.entries(wish)) play[name](devices[device], value)
		}
		const all = Object.entries(devices).map(([name, { is, orders }]) => [name, { ...is, orders }])
		response.end(JSON.stringify({ ...Object.fromEntries(all), permit_join }))
	})
	.listen(5557)
