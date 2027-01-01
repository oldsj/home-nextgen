// A Cast receiver on loopback. The library handles TLS, framing and protobuf.
const { Server } = require('castv2')
const { execFileSync } = require('node:child_process')
const { readFileSync } = require('node:fs')
const { createInterface } = require('node:readline')
const assert = require('node:assert/strict')

const connection = 'urn:x-cast:com.google.cast.tp.connection'
const heartbeat = 'urn:x-cast:com.google.cast.tp.heartbeat'
const receiver = 'urn:x-cast:com.google.cast.receiver'
const tv = 'receiver-0'
const keyFile = '/tmp/pretend.key'
const cert = execFileSync('openssl', ['req', '-x509', '-newkey', 'rsa:2048', '-nodes',
    '-keyout', keyFile, '-days', '1', '-subj', '/CN=localhost'], { stdio: ['ignore', 'pipe', 'ignore'] })
const server = new Server({ key: readFileSync(keyFile), cert })
let connected = false
let ping = false
let pong = false
let request
let started = false
// One reader at a time.
server.on('message', (client, from, to, namespace, data) => {
    const send = (namespace, body, whom = from) => server.send(client, tv, whom, namespace, JSON.stringify(body))
    const status = (whom, requestId, isStandBy) => {
        const applications = [{ appId: 'ABCDEF01', isIdleScreen: false, displayName: 'Private' }]
        send(receiver, { type: 'RECEIVER_STATUS', requestId, status: { isStandBy, isActiveInput: true, applications } }, whom)
    }
    assert.equal(to, tv)
    const body = JSON.parse(data)
    if (namespace === connection && body.type === 'CONNECT') {
        connected = true
        send(heartbeat, { type: 'PING' })
    } else if (namespace === heartbeat && body.type === 'PING') {
        ping = true
        send(heartbeat, { type: 'PONG' })
    } else if (namespace === heartbeat && body.type === 'PONG') {
        pong = true
    } else if (namespace === receiver && body.type === 'GET_STATUS') {
        assert.ok(connected && Number.isInteger(body.requestId) && body.requestId > 0)
        request = body.requestId
    } else {
        assert.fail('unexpected request')
    }
    // Only answer after both heartbeats. Push each change when the reader saw the last one.
    if (!started && request && ping && pong) {
        started = true
        status(from, request, false)
        createInterface({ input: process.stdin }).on('line', word => {
            status('*', 0, word === 'standby' ? true : undefined)
        })
    }
})
server.listen(8009, '127.0.0.1', () => console.log('ready'))
