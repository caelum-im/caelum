"""An OMEMO echo bot on slixmpp-omemo, the other side of Conflux's live
interop test (tests/xmpp_live.rs).

It answers each OMEMO message with an encrypted "echo: <body>", and an
`aesgcm://` link with the bare link, as a file shared from another client
looks. With OMEMO_BOT_ROOM set to a room's address it also joins that room
as "echobot" and echoes encrypted group messages to every occupant. It
trusts every device (blind trust), keeps its keys in memory, and prints
READY once it is online with its OMEMO keys published (and the room
joined).

It speaks legacy OMEMO through slixmpp-omemo, and OMEMO 2 through
python-omemo's session manager with the SCE envelope (XEP-0420) built and
read here, which slixmpp-omemo does not do yet. It answers in the version
it was written to in, and says which in its output ("GOT <namespace> ...").
With OMEMO_BOT_VERSIONS=legacy it publishes legacy OMEMO only.

Needs slixmpp-omemo 2 (with python-omemo, oldmemo and twomemo). Usage:
    python omemo_echo_bot.py JID PASSWORD HOST PORT [CA_FILE]
"""

import asyncio
import logging
import os
import secrets
import sys
import xml.etree.ElementTree as ET
from typing import Any, Dict, FrozenSet, Optional, Set, Tuple

import omemo
import twomemo
import twomemo.etree
from omemo.storage import Just, Maybe, Nothing, Storage
from omemo.types import DeviceInformation, JSONType
from slixmpp import JID, ClientXMPP
from slixmpp.plugins import register_plugin
from slixmpp.stanza import Message
from slixmpp.xmlstream.handler import CoroutineCallback
from slixmpp.xmlstream.matcher import MatchXPath
from slixmpp_omemo import TrustLevel, XEP_0384


class MemoryStorage(Storage):
    def __init__(self) -> None:
        super().__init__()
        self.__data: Dict[str, JSONType] = {}

    async def _load(self, key: str) -> Maybe[JSONType]:
        return Just(self.__data[key]) if key in self.__data else Nothing()

    async def _store(self, key: str, value: JSONType) -> None:
        self.__data[key] = value

    async def _delete(self, key: str) -> None:
        self.__data.pop(key, None)


class XEP_0384Impl(XEP_0384):  # pylint: disable=invalid-name
    default_config = {"fallback_message": "This message is OMEMO encrypted."}

    def plugin_init(self) -> None:
        self.__storage = MemoryStorage()
        super().plugin_init()

    @property
    def storage(self) -> Storage:
        return self.__storage

    @property
    def _btbv_enabled(self) -> bool:
        return True

    async def _devices_blindly_trusted(
        self, blindly_trusted: FrozenSet[DeviceInformation], identifier: Optional[str]
    ) -> None:
        pass

    async def _prompt_manual_trust(
        self, manually_trusted: FrozenSet[DeviceInformation], identifier: Optional[str]
    ) -> None:
        session_manager = await self.get_session_manager()
        for device in manually_trusted:
            await session_manager.set_trust(
                device.bare_jid, device.identity_key, TrustLevel.TRUSTED.value
            )


register_plugin(XEP_0384Impl)

LEGACY = "eu.siacs.conversations.axolotl"
TWO = twomemo.twomemo.NAMESPACE
SCE = "urn:xmpp:sce:1"

LEGACY_ONLY = os.environ.get("OMEMO_BOT_VERSIONS") == "legacy"

if LEGACY_ONLY:
    # slixmpp-omemo always loads both backends; leave OMEMO 2 out.
    _create = omemo.SessionManager.create.__func__

    async def _legacy_create(cls, backends, *args, **kwargs):  # type: ignore
        backends = [b for b in backends if b.namespace != TWO]
        return await _create(cls, backends, *args, **kwargs)

    omemo.SessionManager.create = classmethod(_legacy_create)  # type: ignore

    # The plugin also refreshes OMEMO 2 device lists, which the session
    # manager then refuses; skip those.
    def _skip_two(original):  # type: ignore
        async def wrapper(self, namespace, *args, **kwargs):  # type: ignore
            if namespace == TWO:
                return None
            return await original(self, namespace, *args, **kwargs)

        return wrapper

    for _name in ("refresh_device_list", "update_device_list"):
        setattr(omemo.SessionManager, _name, _skip_two(getattr(omemo.SessionManager, _name)))


def envelope(body: str, to: str, sender: str) -> bytes:
    """An SCE envelope with the body, padding, and who it is from and to."""
    root = ET.Element(f"{{{SCE}}}envelope")
    content = ET.SubElement(root, f"{{{SCE}}}content")
    ET.SubElement(content, "{jabber:client}body").text = body
    ET.SubElement(root, f"{{{SCE}}}rpad").text = secrets.token_urlsafe(1 + secrets.randbelow(30))
    ET.SubElement(root, f"{{{SCE}}}to", {"jid": to})
    ET.SubElement(root, f"{{{SCE}}}from", {"jid": sender})
    return ET.tostring(root, encoding="unicode").encode("utf-8")


def open_envelope(plaintext: bytes, sender: str) -> str:
    """The body of an SCE envelope, after checking who it is from."""
    root = ET.fromstring(plaintext.decode("utf-8"))
    if root.tag != f"{{{SCE}}}envelope":
        raise ValueError(f"not an SCE envelope: {root.tag}")
    affix = root.find(f"{{{SCE}}}from")
    if affix is not None and affix.get("jid") != sender:
        raise ValueError(f"the envelope says it is from {affix.get('jid')}, not {sender}")
    body = root.find(f"{{{SCE}}}content/{{jabber:client}}body")
    if body is None or body.text is None:
        raise ValueError("no body in the envelope")
    return body.text


NICK = "echobot"


class EchoBot(ClientXMPP):
    def __init__(self, jid: str, password: str, room: Optional[str]) -> None:
        super().__init__(jid, password)
        self.__room = JID(room) if room else None
        self.__online = False
        self.__omemo = False
        self.__joined = room is None
        self.add_event_handler("session_start", self.__start)
        self.add_event_handler("omemo_initialized", self.__omemo_ready)
        self.register_handler(
            CoroutineCallback(
                "Messages", MatchXPath(f"{{{self.default_ns}}}message"), self.__on_message
            )
        )

    def __ready(self) -> None:
        if self.__online and self.__omemo and self.__joined:
            print("READY", flush=True)

    def __start(self, _event: Any) -> None:
        self.send_presence()
        self.get_roster()
        self.__online = True
        if self.__room is not None:
            asyncio.ensure_future(self.__join())
        self.__ready()

    async def __join(self) -> None:
        await self["xep_0045"].join_muc_wait(self.__room, NICK, maxstanzas=0)
        self.__joined = True
        self.__ready()

    def __omemo_ready(self, _event: Any) -> None:
        self.__omemo = True
        self.__ready()

    async def __for_me_in_two(self, stanza: Message) -> bool:
        """Whether the stanza has an OMEMO 2 key for this device; a message
        to several devices can carry one element per version."""
        if LEGACY_ONLY:
            return False
        element = stanza.xml.find(f"{{{TWO}}}encrypted")
        if element is None:
            return False
        session_manager = await self["xep_0384"].get_session_manager()
        own = (await session_manager.get_own_device_information())[0].device_id
        return any(
            key.get("rid") == str(own)
            for keys in element.iter(f"{{{TWO}}}keys")
            if keys.get("jid") == self.boundjid.bare
            for key in keys.iter(f"{{{TWO}}}key")
        )

    @staticmethod
    def drop_two(stanza: Message) -> None:
        """Leaves the legacy element for slixmpp-omemo, which would pick an
        OMEMO 2 one first even when it holds no key for this device."""
        for element in stanza.xml.findall(f"{{{TWO}}}encrypted"):
            stanza.xml.remove(element)

    async def __decrypt_two(self, stanza: Message, sender: str) -> Optional[Tuple[str, int]]:
        """Decrypts an OMEMO 2 message: its body and sending device."""
        element = stanza.xml.find(f"{{{TWO}}}encrypted")
        session_manager = await self["xep_0384"].get_session_manager()
        message = twomemo.etree.parse_message(element, sender)
        plaintext, device, _ = await session_manager.decrypt(message)
        if plaintext is None:
            return None
        return open_envelope(plaintext, sender), device.device_id

    async def __send_two(self, to: JID, mtype: str, body: str, recipients: Set[JID]) -> None:
        """Sends `body` encrypted with OMEMO 2 to `recipients`' devices."""
        session_manager = await self["xep_0384"].get_session_manager()
        messages, errors = await session_manager.encrypt(
            frozenset(r.bare for r in recipients),
            {TWO: envelope(body, to.bare, self.boundjid.bare)},
            backend_priority_order=[TWO],
        )
        for error in errors:
            print(f"ENCRYPT-ERROR {error}", flush=True)
        for message in messages:
            if message.namespace != TWO:
                continue
            reply = self.make_message(mto=to, mtype=mtype)
            reply.xml.append(twomemo.etree.serialize_message(message))
            reply.xml.append(ET.Element("{urn:xmpp:hints}store"))
            reply["eme"]["namespace"] = TWO
            reply["eme"]["name"] = "OMEMO"
            reply.send()

    async def __on_message(self, stanza: Message) -> None:
        xep_0384: XEP_0384 = self["xep_0384"]
        if stanza["type"] == "groupchat":
            await self.__on_group_message(stanza)
            return
        if stanza["type"] not in {"chat", "normal"}:
            return
        if await self.__for_me_in_two(stanza):
            await self.__on_two(stanza)
            return
        self.drop_two(stanza)
        if not xep_0384.is_encrypted(stanza):
            return
        try:
            message, device = await xep_0384.decrypt_message(stanza)
        except Exception as e:  # pylint: disable=broad-except
            print(f"DECRYPT-FAILED {type(e).__name__}: {e}", flush=True)
            return
        body = message["body"]
        if not body:
            return
        print(f"GOT {LEGACY} {device.device_id} {body}", flush=True)
        reply_body = body if body.startswith("aesgcm://") else f"echo: {body}"
        sender = JID(stanza["from"].bare)
        # Fetch the sender's devices afresh, so a device they added since is
        # encrypted for: this bot's caps don't ask for device list
        # notifications ("+notify"), so the server pushes it none.
        await xep_0384.refresh_device_lists({sender}, force_download=True)
        reply = self.make_message(mto=sender, mtype="chat")
        reply["body"] = reply_body
        encrypted, errors = await xep_0384.encrypt_message(reply, sender)
        for error in errors:
            print(f"ENCRYPT-ERROR {error}", flush=True)
        if encrypted is not None:
            encrypted["eme"]["namespace"] = "eu.siacs.conversations.axolotl"
            encrypted["eme"]["name"] = "OMEMO"
            encrypted.send()
            print(f"SENT {reply_body}", flush=True)

    async def __on_two(self, stanza: Message) -> None:
        sender = JID(stanza["from"].bare)
        try:
            got = await self.__decrypt_two(stanza, sender.bare)
        except Exception as e:  # pylint: disable=broad-except
            print(f"DECRYPT-FAILED {type(e).__name__}: {e}", flush=True)
            return
        if got is None:
            return
        body, device = got
        print(f"GOT {TWO} {device} {body}", flush=True)
        reply_body = body if body.startswith("aesgcm://") else f"echo: {body}"
        await self["xep_0384"].refresh_device_lists({sender}, force_download=True)
        await self.__send_two(sender, "chat", reply_body, {sender})
        print(f"SENT {reply_body}", flush=True)
    async def __on_group_message(self, stanza: Message) -> None:
        xep_0384: XEP_0384 = self["xep_0384"]
        xep_0045 = self["xep_0045"]
        room = JID(stanza["from"].bare)
        if room != self.__room or stanza["from"].resource == NICK:
            return
        members = set()
        for nick in xep_0045.get_roster(room):
            jid = xep_0045.get_jid_property(room, nick, "jid")
            if nick != NICK and jid:
                members.add(JID(JID(jid).bare))
        if await self.__for_me_in_two(stanza):
            sender = xep_0045.get_jid_property(room, stanza["from"].resource, "jid")
            try:
                got = await self.__decrypt_two(stanza, JID(sender).bare)
            except Exception as e:  # pylint: disable=broad-except
                print(f"DECRYPT-FAILED {type(e).__name__}: {e}", flush=True)
                return
            if got is None:
                return
            body, device = got
            print(f"GOT-GROUP {TWO} {device} {body}", flush=True)
            await xep_0384.refresh_device_lists(members, force_download=True)
            await self.__send_two(room, "groupchat", f"echo: {body}", members)
            print(f"SENT-GROUP echo: {body}", flush=True)
            return
        self.drop_two(stanza)
        if not xep_0384.is_encrypted(stanza):
            return
        try:
            message, device = await xep_0384.decrypt_message(stanza)
        except Exception as e:  # pylint: disable=broad-except
            print(f"DECRYPT-FAILED {type(e).__name__}: {e}", flush=True)
            return
        body = message["body"]
        if not body:
            return
        print(f"GOT-GROUP {LEGACY} {device.device_id} {body}", flush=True)
        await xep_0384.refresh_device_lists(members, force_download=True)
        reply = self.make_message(mto=room, mtype="groupchat")
        reply["body"] = f"echo: {body}"
        encrypted, errors = await xep_0384.encrypt_message(reply, members)
        for error in errors:
            print(f"ENCRYPT-ERROR {error}", flush=True)
        if encrypted is not None:
            encrypted["eme"]["namespace"] = "eu.siacs.conversations.axolotl"
            encrypted["eme"]["name"] = "OMEMO"
            encrypted.send()
            print(f"SENT-GROUP echo: {body}", flush=True)


def main() -> None:
    jid, password, host, port = sys.argv[1:5]
    debug = os.environ.get("OMEMO_BOT_DEBUG")
    logging.basicConfig(level=logging.DEBUG if debug else logging.WARNING, stream=sys.stderr)
    bot = EchoBot(jid, password, os.environ.get("OMEMO_BOT_ROOM"))
    if len(sys.argv) > 5:
        bot.ca_certs = sys.argv[5]
    bot.register_plugin("xep_0045")
    bot.register_plugin("xep_0199")
    bot.register_plugin("xep_0380")
    bot.register_plugin("xep_0384", module=sys.modules[__name__])
    bot.connect(host, int(port))
    asyncio.get_event_loop().run_until_complete(bot.disconnected)


if __name__ == "__main__":
    main()
