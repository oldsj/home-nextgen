// A made-up Z-Wave stick with made-up devices, for the real Z-Wave JS UI. It uses the pretend stick
// that Z-Wave JS brings for its own developers (`mock-server`). Nothing here is a radio.
//
// Over HTTP on port 5556, inside the bench only, the checks play the world:
//   GET /             how the devices really are, and every order that each of them got
//   POST /            {"node": 2, "wall": 40}, {"node": 4, "wet": true}, {"node": 2, "deaf": true}, ...
const { readFileSync } = require('node:fs')
const http = require('node:http')
const net = require('node:net')
const { CommandClasses, SecurityClass, Duration } = require('@zwave-js/core')
const { ccCaps, createMockZWaveRequestFrame } = require('@zwave-js/testing')
const cc = require('@zwave-js/cc')
const { DoorLockMode, DoorLockOperationType, SwitchType } = require('zwave-js')

// The pretend stick would announce itself over mDNS. Nothing here announces anything.
const quiet = { advertise: async () => {}, end: async () => {}, destroy: async () => {} }
require('@homebridge/ciao').Responder.getResponder = () => ({ createService: () => quiet, shutdown: async () => {} })

// The plug that Z-Wave JS UI is connected to, so that somebody can pull the stick out.
let plug
const plugged = new Set()
const { createServer } = net
net.createServer = (...how) => {
	plug = createServer(...how)
	return plug.on('connection', (socket) => plugged.add(socket.on('close', () => plugged.delete(socket))))
}

const keys = Object.fromEntries(
	Object.entries(JSON.parse(readFileSync('/bench/store/settings.json', 'utf8')).zwave.securityKeys).map(
		([name, hex]) => [name, Uint8Array.from(Buffer.from(hex, 'hex'))],
	),
)

const LAMP = 2
const KETTLE = 3
const SINK = 4
const BOLT = 5
const FISH = 6
const SARDINE = 7
const CORAL = 8
const NAMELESS = 9
const DIMMERS = [LAMP, FISH, SARDINE, NAMELESS]
const LEVEL = 'MultilevelSwitch_currentValue'
const ON = 'BinarySwitch_currentValue'

const common = [{ ccId: CommandClasses.Version, version: 3 }, CommandClasses['Manufacturer Specific']]
const dimmer = (version) =>
	ccCaps({
		ccId: CommandClasses['Multilevel Switch'],
		version,
		primarySwitchType: SwitchType['Off/On'],
		defaultValue: 0,
		travelTime: 4000, // milliseconds from 0 to 99
	})
const onOff = ccCaps({ ccId: CommandClasses['Binary Switch'], version: 2, defaultValue: false })
const device = (id, productId, genericDeviceClass, commandClasses, more = {}) => ({
	id,
	capabilities: {
		manufacturerId: 0xfff0, // nobody's
		productType: 1,
		productId,
		genericDeviceClass,
		specificDeviceClass: 1,
		commandClasses: [...common, ...commandClasses],
		...more,
	},
})
/** What an old dimmer says: one byte, and nothing about where it is going. Z-Wave JS writes three. */
const oldReport = (nodeId, currentValue) => {
	const report = new cc.MultilevelSwitchCCReport({ nodeId, currentValue })
	const { serialize } = report
	report.serialize = (ctx) => {
		serialize.call(report, ctx)
		report.payload = report.payload.subarray(0, 1)
		return cc.MultilevelSwitchCC.prototype.serialize.call(report, ctx)
	}
	return report
}
const secure = (level) => ({ securityClasses: new Set([level]), supportsSecurity: true })
const S2 = [{ ccId: CommandClasses['Security 2'], version: 1 }, { ccId: CommandClasses.Supervision, version: 1 }]

// Over TCP an answer and the next message can arrive as one piece, and the pretend stick dies of it
// (https://github.com/zwave-js/zwave-js/issues/9621). This hands them over one by one. A message is
// 0x01, its length, and that many bytes. Everything else is a single byte.
let rest = Buffer.alloc(0)
// Until when the stick hangs or is pulled out. It was in the middle of something then, and the pretend one
// dies of what never came. A real one begins anew.
let gone = 0
let anew = false
const leave = (ms) => {
	gone = Date.now() + ms
	anew = true
}
process.on('unhandledRejection', (error) => {
	if (Date.now() > gone + 5000) throw error
	console.log(`left unfinished: ${error.message}`)
})
const oneByOne = {
	onHostData(controller, data) {
		if (Date.now() < gone) return true
		if (anew) {
			anew = false
			rest = Buffer.alloc(0)
			controller.state.set('communicationState', 0) // idle
		}
		rest = Buffer.concat([rest, data])
		while (rest.length > 0) {
			const length = rest[0] === 0x01 ? (rest[1] ?? Infinity) + 2 : 1
			if (length > rest.length) break
			const [message, later] = [Uint8Array.from(rest.subarray(0, length)), rest.subarray(length)]
			rest = later
			void controller.serialOnData(length === 1 ? message[0] : message)
		}
		return true
	},
}

module.exports.default = {
	controller: { securityKeys: keys, behaviors: [oneByOne] },
	nodes: [
		// An old dimmer: no encryption, it doesn't confirm an order, and its reports don't say where it is
		// going (that came with version 4).
		device(LAMP, 1, 0x11, [dimmer(2)]),
		device(KETTLE, 2, 0x10, [onOff]),
		device(SINK, 3, 0x07, [
			ccCaps({
				ccId: CommandClasses.Notification,
				version: 8,
				supportsV1Alarm: false,
				notificationTypesAndEvents: { 5: [2] }, // water alarm: leak detected
			}),
		]),
		// What must never be reached. Encrypted, like a real one, with codes for people.
		device(
			BOLT,
			4,
			0x40,
			[
				...S2,
				ccCaps({
					ccId: CommandClasses['Door Lock'],
					version: 4,
					supportedOperationTypes: [DoorLockOperationType.Constant],
					supportedDoorLockModes: [DoorLockMode.Unsecured, DoorLockMode.Secured],
				}),
				ccCaps({ ccId: CommandClasses['User Code'], version: 1, numUsers: 3 }),
				ccCaps({
					ccId: CommandClasses.Notification,
					version: 8,
					supportsV1Alarm: false,
					notificationTypesAndEvents: { 6: [1, 2, 5, 6] }, // access control: who locked or unlocked, and how
				}),
			],
			{ specificDeviceClass: 3, ...secure(SecurityClass.S2_AccessControl) },
		),
		// A newer dimmer: encrypted, and it confirms an order (Supervision).
		device(FISH, 5, 0x11, [...S2, dimmer(4)], secure(SecurityClass.S2_Authenticated)),
		// The same model as the first one, but nobody chose it.
		device(SARDINE, 1, 0x11, [dimmer(2)]),
		// On the wall: a switch with a space and capitals in its name, and an old dimmer without one. Over
		// MQTT nobody hears about them, and nobody asks them how they are.
		device(CORAL, 6, 0x10, [onOff]),
		device(NAMELESS, 7, 0x11, [dimmer(2)]),
	],

	onInit(controller, nodes) {
		const node = (id) => nodes.find((n) => n.id === id)
		const bolt = node(BOLT)
		bolt.state.set('DoorLock_currentMode', DoorLockMode.Secured)

		// Every order for the lock, whoever sent it and however it was wrapped.
		const orders = []
		// And what each light and plug was told.
		const told = Object.fromEntries([...DIMMERS, KETTLE, CORAL].map((id) => [id, []]))
		const deaf = new Set()
		const stuck = new Set()
		// What a dimmer says by itself after an order: at the "start", from the "middle", at the "end".
		const tells = Object.fromEntries(DIMMERS.map((id) => [id, id === NAMELESS ? ['middle', 'end'] : ['end']]))
		const nodeId = controller.ownNodeId
		for (const n of nodes) {
			n.defineBehavior({
				handleCC(_controller, self, received) {
					if (deaf.has(self.id)) return { action: 'stop' }
					if (received instanceof cc.MultilevelSwitchCCSet || received instanceof cc.BinarySwitchCCSet) {
						told[self.id].push(received.targetValue)
						// It says yes, as far as it can, and does nothing.
						if (stuck.has(self.id)) return { action: 'ok' }
						if (tells[self.id]?.includes('start')) setTimeout(() => sayLevel(self.id), 100)
						if (tells[self.id]?.includes('middle')) setTimeout(() => sayLevel(self.id), 1000)
						return
					}
					const name = received.constructor.name
					if (self.id !== BOLT || !/^(DoorLock|UserCode|Lock|Basic|SwitchAll).*Set$/.test(name)) return
					// Like a real one, it only obeys what is encrypted for it.
					const encrypted = received.isEncapsulatedWith(CommandClasses['Security 2'])
					orders.push(encrypted ? name : `${name}, not encrypted, ignored`)
					if (!encrypted) return { action: 'stop' }
					// User 0 is everybody: it takes all codes off the lock.
					if (received instanceof cc.UserCodeCCSet && received.userId === 0) {
						orders.push('(all codes deleted)')
						bolt.state.delete('UserCode_userCode_1')
					}
				},
				transformResponse(_controller, self, received, response) {
					// The pretend dimmers say by themselves when they are there. Not every real one does.
					const atTheEnd = received instanceof cc.MultilevelSwitchCCSet && response.cc instanceof cc.MultilevelSwitchCCReport
					if (atTheEnd && !tells[self.id].includes('end')) return { action: 'stop' }
					if (self.id !== FISH && response.cc instanceof cc.MultilevelSwitchCCReport) {
						response.cc = oldReport(nodeId, response.cc.currentValue)
					}
					return response
				},
			})
		}
		// A device's own message, encrypted where the device is.
		const say = (id, report) => {
			const encrypted = id === BOLT || id === FISH
			const message = encrypted ? cc.Security2CC.encapsulate(report, id, node(id).securityManagers) : report
			return node(id).sendToController(createMockZWaveRequestFrame(message, { ackRequested: false }))
		}
		// How bright a dimmer is, also on its way, and where it goes. Only the newer one says the second.
		const levels = (id) => {
			const { state } = node(id)
			const fade = state.get('MultilevelSwitch_transition')
			if (!fade) return { now: state.get(LEVEL) ?? 0, target: state.get(LEVEL) ?? 0, left: 0 }
			const done = Math.min((Date.now() - fade.startTime) / fade.durationMs, 1)
			const now = Math.round(fade.startValue + (fade.targetValue - fade.startValue) * done)
			return { now, target: fade.targetValue, left: Math.ceil(((1 - done) * fade.durationMs) / 1000) }
		}
		const sayLevel = (id, { now, target, left } = levels(id)) =>
			say(
				id,
				id === FISH
					? new cc.MultilevelSwitchCCReport({
							nodeId,
							currentValue: now,
							targetValue: target,
							duration: new Duration(left, 'seconds'),
						})
					: oldReport(nodeId, now),
			)
		// Somebody puts it there, so it isn't on its way any more.
		const put = (id, value) => {
			node(id).state.get('MultilevelSwitch_transition')?.timer.clear()
			node(id).state.delete('MultilevelSwitch_transition')
			node(id).state.set(DIMMERS.includes(id) ? LEVEL : ON, value)
		}
		const play = {
			// Somebody at the wall. The device tells its lifeline, like most do.
			async wall({ node: id, wall }) {
				if (id === KETTLE || id === CORAL) {
					put(id, wall)
					return say(id, new cc.BinarySwitchCCReport({ nodeId, currentValue: wall }))
				}
				if (id === BOLT) {
					const mode = wall ? DoorLockMode.Secured : DoorLockMode.Unsecured
					node(id).state.set('DoorLock_currentMode', mode)
					const handles = [true, true, true, true]
					return say(
						id,
						new cc.DoorLockCCOperationReport({
							nodeId,
							currentMode: mode,
							targetMode: mode,
							duration: new Duration(0, 'seconds'),
							outsideHandlesCanOpenDoor: handles,
							insideHandlesCanOpenDoor: handles,
						}),
					)
				}
				put(id, wall)
				return sayLevel(id)
			},
			// It says this level, wherever it really is, such as one from the middle of its way.
			async says({ node: id, says, target = says, left = 0 }) {
				return sayLevel(id, { now: says, target, left })
			},
			// How long it takes from off to full, and what it says by itself after an order.
			async fade({ node: id, fade, tells: when = ['end'] }) {
				node(id).implementedCCs.get(CommandClasses['Multilevel Switch']).travelTime = fade
				tells[id] = when
			},
			// Somebody set a code at the lock itself, and it tells.
			async code({ node: id, code }) {
				node(id).state.set('UserCode_userIdStatus_1', 1)
				node(id).state.set('UserCode_userCode_1', code)
				return say(id, new cc.UserCodeCCReport({ nodeId, userId: 1, userIdStatus: 1, userCode: code }))
			},
			// It changed and told nobody, like some old switches.
			async silently({ node: id, silently }) {
				put(id, silently)
			},
			async wet({ node: id, wet }) {
				return say(
					id,
					new cc.NotificationCCReport({ nodeId, notificationType: 5, notificationEvent: wet ? 2 : 0 }),
				)
			},
			// Somebody typed their code at the lock.
			async keypad({ node: id, keypad }) {
				return say(
					id,
					new cc.NotificationCCReport({
						nodeId,
						notificationType: 6,
						notificationEvent: 6,
						eventParameters: Uint8Array.from([keypad]),
					}),
				)
			},
			// No power, or out of reach.
			async deaf({ node: id, deaf: yes }) {
				node(id).autoAckControllerFrames = !yes
				if (yes) deaf.add(id)
				else deaf.delete(id)
			},
			// It says yes to every order and does nothing.
			async stuck({ node: id, stuck: yes }) {
				if (yes) stuck.add(id)
				else stuck.delete(id)
			},
			// The stick takes nothing for this many milliseconds. Freezing its whole program doesn't work: what
			// Z-Wave JS repeats meanwhile comes all at once afterwards, and the pretend stick dies of it.
			async hangs({ hangs }) {
				leave(hangs)
			},
			// Somebody pulls the stick out, and puts it back after this many milliseconds.
			async pulled({ pulled }) {
				leave(pulled)
				plug.close()
				for (const socket of plugged) socket.destroy()
				setTimeout(() => plug.listen(5555), pulled)
			},
		}

		http
			.createServer(async (request, response) => {
				let body = ''
				for await (const part of request) body += part
				try {
					if (request.method === 'POST') {
						const wish = JSON.parse(body)
						const name = Object.keys(play).find((k) => k in wish)
						await play[name](wish)
					}
					response.end(
						JSON.stringify({
							lamp: levels(LAMP).now,
							fish: levels(FISH).now,
							sardine: levels(SARDINE).now,
							kettle: node(KETTLE).state.get(ON) ?? false,
							coral: node(CORAL).state.get(ON) ?? false,
							nameless: levels(NAMELESS).now,
							told,
							bolt: bolt.state.get('DoorLock_currentMode') === DoorLockMode.Secured ? 'locked' : 'unlocked',
							code: bolt.state.get('UserCode_userCode_1') ?? 'none',
							lock_orders: orders,
						}),
					)
				} catch (error) {
					response.statusCode = 500
					response.end(String(error.stack))
				}
			})
			.listen(5556)
	},
}
