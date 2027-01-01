// The model of the leak sensor is made up, so Zigbee2MQTT has to be told what it is. It reads it with the
// same code as most real ones.
const { battery, iasZoneAlarm } = require('zigbee-herdsman-converters/lib/modernExtend')

module.exports = {
	zigbeeModel: ['made-up-leak'],
	model: 'made-up-leak',
	vendor: 'Tide Cottage',
	description: 'Leak sensor that does not exist',
	extend: [iasZoneAlarm({ zoneType: 'water_leak', zoneAttributes: ['alarm_1', 'battery_low'] }), battery()],
}
