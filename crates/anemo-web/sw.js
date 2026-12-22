// Anemo's service worker, which shows that a message came while no Anemo
// tab is open. Each account has a registration of its own, at push/<account>/,
// as the browser gives each one push subscription and the accounts' pushes
// may be signed by different app servers (src/push.rs).
//
// A push says only that something waits, and on Matrix which event. The
// messages and their keys are for Anemo itself to read, so without a tab
// the notification says no more than that there is one. An open tab gets the
// message itself and notifies as it always does.
'use strict';

const HOME = new URL('./', self.location).href;
const ACCOUNT = decodeURIComponent(self.registration.scope.replace(/\/$/, '').split('/').pop());
// How long an open tab has to answer: one the browser froze never does.
const ANSWER_MS = 2000;
// How long a hidden tab has to show its notification before the push counts
// as handled. Browsers show one of their own for a push that shows nothing.
const SHOW_MS = 6000;

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

self.addEventListener('install', () => self.skipWaiting());

self.addEventListener('push', (event) => event.waitUntil(pushed(event.data)));

self.addEventListener('notificationclick', (event) => {
  event.notification.close();
  event.waitUntil(open(event.notification));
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
    icon: `${HOME}favicon.svg`,
    tag: `${ACCOUNT}\n`,
    renotify: true,
    data: { waiting: true, conversation },
  });
}

async function open(notification) {
  const conversation = notification.data?.waiting ? notification.data.conversation : notification.tag;
  const open = await tabs();
  const tab = open.find((t) => t.visibilityState === 'visible') ?? open[0];
  if (tab) {
    try {
      await tab.focus();
    } catch {
      // The browser may want the click to be more recent.
    }
    if (conversation) tab.postMessage({ anemo: 'open', conversation });
    return;
  }
  await self.clients.openWindow(
    HOME + (conversation ? `#open=${encodeURIComponent(conversation)}` : ''));
}
