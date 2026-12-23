// Anemo's service worker, which shows the messages that come while no Anemo
// tab is open. Each account has a registration of its own, at push/<account>/,
// as the browser gives each one push subscription and the accounts' pushes
// may be signed by different app servers (src/push.rs).
//
// A push says only that something waits, and on Matrix which event. An open
// tab gets the message itself and notifies as it always does. Without one,
// this worker starts the account from the anemo-web-wake crate to fetch and
// decrypt the message. Where that fails, or a passphrase locks the accounts,
// the notification says no more than that there is a message.
'use strict';

const HOME = new URL('./', self.location).href;
// Which build of the module goes with this script; scripts/build-web.sh
// fills it in, so that a new build is also a new service worker.
const BUILD = '__BUILD__';
const WAKE = `${HOME}anemo_web_wake_bg.wasm?v=${BUILD}`;
const CACHE = `anemo-wake-${BUILD}`;
try {
  importScripts(`${HOME}anemo_web_wake.js?v=${BUILD}`);
} catch (error) {
  console.warn('messages cannot be read without a tab:', error);
}
const ACCOUNT = decodeURIComponent(self.registration.scope.replace(/\/$/, '').split('/').pop());
// How long an open tab has to answer: one the browser froze never does.
const ANSWER_MS = 2000;
// How long a hidden tab has to show its notification before the push counts
// as handled. Browsers show one of their own for a push that shows nothing.
const SHOW_MS = 6000;
// How long reading the messages may take. Browsers stop a service worker
// that handles a push for longer than about half a minute.
const WAKE_MS = 20000;
// Tabs share this lock while they use the accounts; reading messages here
// needs it alone. A tab that opens asks for it on the channel.
const LOCK = 'anemo-accounts';
const CHANNEL = 'anemo-wake';

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

self.addEventListener('install', () => self.skipWaiting());

// Keeps the module, so that a push need not load it.
self.addEventListener('activate', (event) => event.waitUntil(keepModule()));

self.addEventListener('push', (event) => event.waitUntil(pushed(event.data)));

self.addEventListener('notificationclick', (event) => {
  event.notification.close();
  event.waitUntil(open(event.notification, event.action));
});

async function tabs() {
  const all = await self.clients.matchAll({ type: 'window', includeUncontrolled: true });
  return all.filter((client) => client.url.startsWith(HOME));
}

// Whether a tab runs Anemo with this account, and is not frozen.
function answers(tab) {
  return new Promise((resolve) => {
    const { port1, port2 } = new MessageChannel();
    port1.onmessage = () => resolve(true);
    setTimeout(() => resolve(false), ANSWER_MS);
    tab.postMessage({ anemo: 'pushed', account: ACCOUNT }, [port2]);
  });
}

async function keepModule() {
  try {
    const cache = await caches.open(CACHE);
    if (!await cache.match(WAKE)) await cache.add(WAKE);
    const old = (await caches.keys()).filter((k) => k.startsWith('anemo-wake-') && k !== CACHE);
    await Promise.all(old.map((k) => caches.delete(k)));
  } catch (error) {
    console.warn('cannot keep the module that reads messages:', error);
  }
}

async function loadModule() {
  const kept = await (await caches.open(CACHE)).match(WAKE);
  await wasm_bindgen({ module_or_path: kept ?? await fetch(WAKE) });
}

// Shows what the account notifies, with the sender's picture if there is
// one, or takes back what was read elsewhere. Someone who calls stays until
// the user answers; to decline takes a tab.
async function show(tag, title, body, picture, call) {
  if (title !== undefined) {
    await self.registration.showNotification(title, {
      body,
      tag,
      icon: picture ?? `${HOME}icons/icon-192.png`,
      requireInteraction: call,
      actions: call ? [{ action: 'answer', title: 'Answer' }] : [],
    });
    return;
  }
  for (const shown of await self.registration.getNotifications({ tag })) shown.close();
}

// The run under way, for pushes that come meanwhile.
let running = null;

// Reads what the push is about with the account itself, and notifies it.
// Resolves with whether it notified anything.
async function read(content) {
  if (typeof wasm_bindgen === 'undefined' || !navigator.locks) return false;
  if (running) {
    if (wasm_bindgen.pushed(content, WAKE_MS)) return running;
    await running;
  }
  running = wake(content).catch((error) => {
    console.warn('cannot read the message:', error);
    return false;
  });
  try {
    return await running;
  } finally {
    running = null;
  }
}

async function wake(content) {
  const end = Date.now() + WAKE_MS;
  // Another account may be reading its messages.
  while (Date.now() < end) {
    const shown = await navigator.locks.request(LOCK, { ifAvailable: true }, async (lock) => {
      if (!lock) return null;
      const channel = new BroadcastChannel(CHANNEL);
      let wanted = false;
      channel.onmessage = () => {
        wanted = true;
        wasm_bindgen.stop?.();
      };
      try {
        await loadModule();
        if (wanted) return false;
        return await wasm_bindgen.wake(ACCOUNT, content, Math.max(end - Date.now(), 0), show);
      } finally {
        channel.close();
      }
    });
    if (shown !== null) return shown;
    if ((await tabs()).length) return false;
    await sleep(500);
  }
  return false;
}

async function pushed(data) {
  const open = await tabs();
  const answered = await Promise.all(open.map(answers));
  if (answered.includes(true)) {
    if (open.some((tab, i) => answered[i] && tab.visibilityState === 'visible')) return;
    for (let waited = 0; waited < SHOW_MS; waited += 250) {
      if ((await self.registration.getNotifications()).length) return;
      await sleep(250);
    }
    return;
  }
  if (!open.length && await read(new Uint8Array(data?.arrayBuffer() ?? 0))) {
    // This says more than that a message waits.
    for (const shown of await self.registration.getNotifications()) {
      if (shown.data?.waiting) shown.close();
    }
    return;
  }
  // A tab that opened meanwhile has the accounts, once it is loaded.
  for (let attempt = 0; attempt < 3; attempt++) {
    const opened = (await tabs()).filter((tab) => !open.some((old) => old.id === tab.id));
    if (!opened.length) break;
    if ((await Promise.all(opened.map(answers))).includes(true)) return;
  }
  let room;
  try {
    room = data.json().notification.room_id;
  } catch {
    // An XMPP app server only says to wake up.
  }
  // One notification for the account, however many messages wait. Opening it
  // opens their conversation if they are all in one.
  const earlier = (await self.registration.getNotifications()).find((n) => n.data?.waiting);
  let conversation = room ? `${ACCOUNT}\n${room}` : null;
  if (earlier && earlier.data.conversation !== conversation) conversation = null;
  await self.registration.showNotification(earlier ? 'New messages' : 'New message', {
    body: 'Open Anemo to read.',
    icon: `${HOME}icons/icon-192.png`,
    tag: `${ACCOUNT}\n`,
    renotify: true,
    data: { waiting: true, conversation },
  });
}

async function open(notification, action) {
  const conversation = notification.data?.waiting ? notification.data.conversation : notification.tag;
  const open = await tabs();
  const tab = open.find((t) => t.visibilityState === 'visible') ?? open[0];
  if (tab) {
    try {
      await tab.focus();
    } catch {
      // The browser may want the click to be more recent.
    }
    if (conversation) tab.postMessage({ anemo: 'open', conversation, action });
    return;
  }
  await self.clients.openWindow(
    HOME + (conversation ? `#${action || 'open'}=${encodeURIComponent(conversation)}` : ''));
}
