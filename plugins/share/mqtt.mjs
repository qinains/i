import {openMqtt as open} from './connect-mqtt.mjs';
export function openMqtt(url, grant, handlers, Socket) {
  return open(url, grant, handlers, Socket, 'i-share');
}
