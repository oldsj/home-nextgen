// A made-up Z-Wave stick with made-up devices, for the real Z-Wave JS UI. It uses the pretend stick
// that Z-Wave JS brings for its own developers (`mock-server`). Nothing here is a radio.
//
// Over HTTP on port 5556, inside the bench only, the checks play the world:
//   GET /             how the devices really are, and every order that the lock got
//   POST /            {"node": 2, "wall": 40}, {"node": 4, "wet": true}, {"node": 2, "deaf": true}, ...
const { readFileSync } = require('node:fs')
const http = require('node:http')
const { CommandClasses, SecurityClass, Duration } = require('@zwave-js/core')
const { ccCaps, createMockZWaveRequestFrame } = require('@zwave-js/testing')
const cc = require('@zwave-js/cc')
const { DoorLockMode, DoorLockOperationType, SwitchType } = require('zwave-js')

// The pretend stick would announce itself over mDNS. Nothing here announces anything.
const quiet = { advertise: async () => {}, end: async () => {}, destroy: async () => {} }
require('@homebridge/ciao').Responder.getResponder = () => ({ createService: () => quiet, shutdown: async () => {} })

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

const common = [{ ccId: CommandClasses.Version, version: 3 }, CommandClasses['Manufacturer Specific']]
const dimmer = (version) =>
	ccCaps({
		ccId: CommandClasses['Multilevel Switch'],
		version,
		primarySwitchType: SwitchType['Off/On'],
		defaultValue: 0,
		travelTime: 4000, // milliseconds from 0 to 99
	})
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
const secure = (level) => ({ securityClasses: new Set([level]), supportsSecurity: true })
const S2 = [{ ccId: CommandClasses['Security 2'], version: 1 }, { ccId: CommandClasses.Supervision, version: 1 }]

// Over TCP an answer and the next message can arrive as one piece, and the pretend stick dies of it
// (https://github.com/zwave-js/zwave-js/issues/9621). This hands them over one by one. A message is
// 0x01, its length, and that many bytes. Everything else is a single byte.
let rest = Buffer.alloc(0)
const oneByOne = {
	onHostData(controller, data) {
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
		device(KETTLE, 2, 0x10, [ccCaps({ ccId: CommandClasses['Binary Switch'], version: 2, defaultValue: false })]),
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
	],

	onInit(controller, nodes) {
		const node = (id) => nodes.find((n) => n.id === id)
		const bolt = node(BOLT)
		bolt.state.set('DoorLock_currentMode', DoorLockMode.Secured)

		// Every order for the lock, whoever sent it and however it was wrapped.
		const orders = []
		const deaf = new Set()
		const nodeId = controller.ownNodeId
		for (const n of nodes) {
			n.defineBehavior({
				handleCC(_controller, self, received) {
					if (deaf.has(self.id)) return { action: 'stop' }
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
				transformResponse(_controller, self, _received, response) {
					if ((self.id === LAMP || self.id === SARDINE) && response.cc instanceof cc.MultilevelSwitchCCReport) {
						response.cc = new cc.MultilevelSwitchCCReport({ nodeId, currentValue: response.cc.currentValue })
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
		const play = {
			// Somebody at the wall. The device tells its lifeline, like most do.
			async wall({ node: id, wall }) {
				if (id === KETTLE) {
					node(id).state.set('BinarySwitch_currentValue', wall)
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
				node(id).state.set('MultilevelSwitch_currentValue', wall)
				return say(
					id,
					new cc.MultilevelSwitchCCReport({
						nodeId,
						currentValue: wall,
						...(id === FISH && { targetValue: wall, duration: new Duration(0, 'seconds') }),
					}),
				)
			},
			// Somebody set a code at the lock itself, and it tells.
			async code({ node: id, code }) {
				node(id).state.set('UserCode_userIdStatus_1', 1)
				node(id).state.set('UserCode_userCode_1', code)
				return say(id, new cc.UserCodeCCReport({ nodeId, userId: 1, userIdStatus: 1, userCode: code }))
			},
			// It changed and told nobody, like some old switches.
			async silently({ node: id, silently }) {
				node(id).state.set(id === KETTLE ? 'BinarySwitch_currentValue' : 'MultilevelSwitch_currentValue', silently)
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
							lamp: node(LAMP).state.get('MultilevelSwitch_currentValue') ?? 0,
							fish: node(FISH).state.get('MultilevelSwitch_currentValue') ?? 0,
							sardine: node(SARDINE).state.get('MultilevelSwitch_currentValue') ?? 0,
							kettle: node(KETTLE).state.get('BinarySwitch_currentValue') ?? false,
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
