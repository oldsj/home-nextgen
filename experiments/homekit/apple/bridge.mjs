// A pretend HomeKit bridge on HAP-NodeJS, for checking that Apple's code works here at all.
//
//   node bridge.mjs <port> <state folder>
//
// It listens on 127.0.0.1 only and sends nothing on the network. Each time its mDNS record would
// change, it prints a line `TXT {...}` for check.mjs.
import dgram from 'node:dgram';
import { createRequire } from 'node:module';
import { resolve } from 'node:path';
import {
  Accessory, Bridge, Categories, Characteristic, HAPStatus, HAPStorage, HapStatusError, Service, uuid,
} from '@homebridge/hap-nodejs';

const [port, state] = process.argv.slice(2);
if (!port || !state) throw new Error('usage: node bridge.mjs <port> <state folder>');

// HAP-NodeJS always announces on the network, and listens on every address even when told 127.0.0.1.
// Replace both before anything is published, and refuse UDP outright in case that ever misses.
dgram.createSocket = () => {
  throw new Error('refused: this bridge must not send anything on the network');
};
const ciao = createRequire(import.meta.resolve('@homebridge/hap-nodejs'))('@homebridge/ciao');
const print = (txt) => console.log(`TXT ${JSON.stringify(txt)}`);
ciao.getResponder = () => ({
  createService: (service) => ({
    on() {},
    updatePort() {},
    advertise: async () => print(service.txt),
    updateTxt: print,
    destroy: async () => {},
  }),
  shutdown: async () => {},
});
Accessory.parseBindOption = () => ({ serverAddress: '127.0.0.1' });

HAPStorage.setCustomStoragePath(resolve(state));
const bridge = new Bridge('Tide Cottage Bridge', uuid.generate('tide-cottage-bridge'));
bridge.getService(Service.AccessoryInformation)
  .setCharacteristic(Characteristic.Manufacturer, 'Pretend')
  .setCharacteristic(Characteristic.Model, 'Pretend')
  .setCharacteristic(Characteristic.SerialNumber, 'tide-cottage-bridge');

function add(name, category, Type) {
  const accessory = new Accessory(name, uuid.generate(name));
  accessory.category = category;
  accessory.getService(Service.AccessoryInformation)
    .setCharacteristic(Characteristic.Manufacturer, 'Pretend')
    .setCharacteristic(Characteristic.Model, 'Pretend')
    .setCharacteristic(Characteristic.SerialNumber, name);
  const service = accessory.addService(Type, name);
  bridge.addBridgedAccessory(accessory);
  return service;
}

const light = add('Tide Lamp', Categories.LIGHTBULB, Service.Lightbulb);
light.getCharacteristic(Characteristic.On);
light.getCharacteristic(Characteristic.Brightness);

const fan = add('Tide Fan', Categories.FAN, Service.Fanv2);
fan.getCharacteristic(Characteristic.RotationSpeed);

const contact = add('Tide Door', Categories.SENSOR, Service.ContactSensor);
let open = 0;
setInterval(() => contact.updateCharacteristic(Characteristic.ContactSensorState, open ^= 1), 4000);

// It can be locked. Unlocking is refused.
const lock = add('Tide Lock', Categories.DOOR_LOCK, Service.LockMechanism);
lock.updateCharacteristic(Characteristic.LockCurrentState, 1);
lock.getCharacteristic(Characteristic.LockTargetState).onGet(() => 1).onSet((value) => {
  if (value === 0) throw new HapStatusError(HAPStatus.NOT_ALLOWED_IN_CURRENT_STATE);
});

await bridge.publish({
  port: Number(port),
  username: '02:00:00:00:00:02',
  pincode: '101-48-005',
  setupID: 'TIDE',
  category: Categories.BRIDGE,
  addIdentifyingMaterial: false,
});
