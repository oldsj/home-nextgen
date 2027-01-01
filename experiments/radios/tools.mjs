// What check.mjs and house.mjs share.
import { readFileSync } from 'node:fs'
import mqtt from 'mqtt'

const json = JSON.stringify
export const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms))
export const password = (user) => readFileSync(`/bench/passwords/${user}`, 'utf8')

export const connect = async (username, more = {}) => {
	const client = await mqtt.connectAsync('mqtt://broker', { username, password: password(username), ...more })
	client.on('error', () => {})
	return client
}
/** Whether the broker took it. Only over MQTT 5 it says so when it didn't. */
export const send = (client, [topic, message]) =>
	client.publishAsync(topic, message, { qos: 1 }).then(
		() => true,
		() => false,
	)

/** How the pretend devices really are, after playing something, if anything is given. */
const world = (address) => async (wish) => (await fetch(address, wish ? { method: 'POST', body: json(wish) } : {})).json()
export const stick = world('http://stick:5556')
export const zigbeeStick = world('http://zigbee-stick:5557')

/** Keeps everything that this user gets when it asks for everything. */
export const listen = async (username, topics = ['#']) => {
	const heard = []
	const client = await connect(username)
	client.on('message', (topic, payload, { retain }) => {
		heard.push({ topic, message: payload.toString(), retain, at: Date.now() })
	})
	await client.subscribeAsync(topics, { qos: 1 })
	return heard
}
export const last = (heard, topic) => JSON.parse(heard.findLast((m) => m.topic === topic)?.message || '{}')

let failed = 0
export const failures = () => failed
export const say = (good, text) => {
	if (!good) failed += 1
	console.log(`${good ? '  ok    ' : '  WRONG '} ${text}`)
}
export const until = async (seconds, test) => {
	for (const end = Date.now() + seconds * 1000; Date.now() < end; await sleep(100)) {
		if (await test()) return true
	}
	return false
}
