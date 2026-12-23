// The encryption of group calls (livekit/crypt.rs says how it works), in a
// worker, which is where browsers hand out encoded frames.
'use strict';

const SALT = new TextEncoder().encode('LKFrameEncryptionKey');
const TAG = 16;
const NONCE = 12;

// What this device encrypts with: { index, key }.
let own = null;
// Frames encrypted so far, which no two may count the same.
let sent = 0n;
// The others' keys, by identity, then by index.
const theirs = new Map();
// Who sends in which of the pipes, by the pipe's id: { identity, injected }.
const senders = new Map();
// Pipes that wait for a key to show pictures: the pipe's id and what asks
// the sender for a whole picture.
const waiting = new Map();
// Keys are derived one after the other, so that the last one stays.
let deriving = Promise.resolve();

async function derive(secret) {
  const from = await crypto.subtle.importKey('raw', secret, 'HKDF', false, ['deriveKey']);
  const how = { name: 'HKDF', hash: 'SHA-256', salt: SALT, info: new ArrayBuffer(128) };
  const what = { name: 'AES-GCM', length: 128 };
  return crypto.subtle.deriveKey(how, from, what, false, ['encrypt', 'decrypt']);
}

// The length of what stays in the clear, which says what kind of frame it is.
function clear(kind, frame) {
  const length = kind === 'audio' ? 1 : (frame[0] & 1) === 0 ? 10 : 3;
  return Math.min(length, frame.length);
}

function joined(...parts) {
  const all = new Uint8Array(parts.reduce((sum, part) => sum + part.length, 0));
  let at = 0;
  for (const part of parts) {
    all.set(part, at);
    at += part.length;
  }
  return all.buffer;
}

async function lock(kind, frame) {
  if (!own) return null;
  const { index, key } = own;
  const nonce = new Uint8Array(NONCE);
  crypto.getRandomValues(nonce.subarray(0, 4));
  new DataView(nonce.buffer).setBigUint64(4, sent++);
  const header = frame.subarray(0, clear(kind, frame));
  const how = { name: 'AES-GCM', iv: nonce, additionalData: header, tagLength: TAG * 8 };
  const sealed = await crypto.subtle.encrypt(how, key, frame.subarray(header.length));
  return joined(header, new Uint8Array(sealed), nonce, [NONCE, index]);
}

function endsWith(frame, end) {
  const from = frame.length - end.length;
  return end.length > 0 && from >= 0 && end.every((byte, i) => frame[from + i] === byte);
}

async function unlock(id, kind, frame, ask) {
  const sender = senders.get(id);
  // What the server put in by itself.
  if (!sender || endsWith(frame, sender.injected)) return null;
  const end = frame.length - 2 - NONCE;
  if (end < TAG || frame[frame.length - 2] !== NONCE) return null;
  const key = theirs.get(sender.identity)?.get(frame[frame.length - 1]);
  if (!key) {
    if (kind === 'video') waiting.set(id, ask);
    return null;
  }
  const header = frame.subarray(0, Math.min(clear(kind, frame), end));
  const nonce = frame.subarray(end, end + NONCE);
  const how = { name: 'AES-GCM', iv: nonce, additionalData: header, tagLength: TAG * 8 };
  try {
    const open = await crypto.subtle.decrypt(how, key, frame.subarray(header.length, end));
    return joined(header, new Uint8Array(open));
  } catch {
    return null;
  }
}

function pipe({ readable, writable, options }, ask) {
  const { id, kind } = options;
  const change = async (frame, controller) => {
    const bytes = new Uint8Array(frame.data);
    // Pauses in the sound are empty, and stay so.
    if (bytes.length) {
      const changed = id ? await unlock(id, kind, bytes, ask) : await lock(kind, bytes);
      if (!changed) return;
      frame.data = changed;
    }
    controller.enqueue(frame);
  };
  readable.pipeThrough(new TransformStream({ transform: change })).pipeTo(writable).catch(() => {
    // The connection closed.
  });
}

onrtctransform = ({ transformer }) => {
  pipe(transformer, () => transformer.sendKeyFrameRequest?.()?.catch?.(() => {}));
};

onmessage = ({ data }) => {
  if (data.pipe) pipe(data.pipe, () => {});
  if (data.track) {
    const { id, identity, injected } = data.track;
    if (identity) senders.set(id, { identity, injected });
    else senders.delete(id);
  }
  if (data.key) deriving = deriving.then(() => learn(data.key)).catch(() => {});
};

async function learn({ identity, index, secret }) {
  const key = await derive(secret);
  if (!identity) {
    own = { index, key };
    return;
  }
  if (!theirs.has(identity)) theirs.set(identity, new Map());
  theirs.get(identity).set(index, key);
  for (const [id, ask] of [...waiting]) {
    if (senders.get(id)?.identity !== identity) continue;
    waiting.delete(id);
    ask();
  }
}
