import type { BackendEvent, BackendEventEnvelope, BackendEventName, BackendPayloads, ConnectedEvent, DisconnectedEvent } from '../protocol/events';

type ConnectionEvents = { connected: ConnectedEvent; disconnected: DisconnectedEvent };
type EventMessages = { [K in BackendEventName]: BackendEvent<K> } & ConnectionEvents;
export type EventName = keyof EventMessages;
type Listener<K extends EventName> =
  (payload: K extends BackendEventName ? BackendPayloads[K] : EventMessages[K], event: EventMessages[K]) => void;

export function createEventBus() {
  const target = new EventTarget();

  function subscribe<K extends EventName>(name: K, listener: Listener<K>) {
    const handle = (event: Event) => {
      const message = (event as CustomEvent<EventMessages[K]>).detail;
      const payload = message.type === 'event' ? message.payload : message;
      listener(payload as Parameters<Listener<K>>[0], message);
    };
    target.addEventListener(name, handle);
    return () => target.removeEventListener(name, handle);
  }

  function publish(event: BackendEventEnvelope) {
    const name = event.type === 'event' ? event.name : event.type;
    target.dispatchEvent(new CustomEvent(name, { detail: event.type === 'event' ? event.data : event }));
  }

  return { subscribe, publish };
}

const events = createEventBus();
export const subscribeEvent = events.subscribe;
export const publishEvent = events.publish;
