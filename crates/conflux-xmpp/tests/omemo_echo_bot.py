"""An OMEMO echo bot on slixmpp-omemo, the other side of Conflux's live
interop test (tests/xmpp_live.rs).

It answers each OMEMO message with an encrypted "echo: <body>", and an
`aesgcm://` link with the bare link, as a file shared from another client
looks. With OMEMO_BOT_ROOM set to a room's address it also joins that room
as "echobot" and echoes encrypted group messages to every occupant. It
trusts every device (blind trust), keeps its keys in memory, and prints
READY once it is online with its OMEMO keys published (and the room
joined).

Needs slixmpp-omemo 2 (with python-omemo and oldmemo). Usage:
    python omemo_echo_bot.py JID PASSWORD HOST PORT [CA_FILE]
"""

import asyncio
import logging
import os
import sys
from typing import Any, Dict, FrozenSet, Optional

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

    async def __on_message(self, stanza: Message) -> None:
        xep_0384: XEP_0384 = self["xep_0384"]
        if stanza["type"] == "groupchat":
            await self.__on_group_message(stanza)
            return
        if stanza["type"] not in {"chat", "normal"} or not xep_0384.is_encrypted(stanza):
            return
        try:
            message, device = await xep_0384.decrypt_message(stanza)
        except Exception as e:  # pylint: disable=broad-except
            print(f"DECRYPT-FAILED {type(e).__name__}: {e}", flush=True)
            return
        body = message["body"]
        if not body:
            return
        print(f"GOT {device.device_id} {body}", flush=True)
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


    async def __on_group_message(self, stanza: Message) -> None:
        xep_0384: XEP_0384 = self["xep_0384"]
        xep_0045 = self["xep_0045"]
        room = JID(stanza["from"].bare)
        if room != self.__room or stanza["from"].resource == NICK:
            return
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
        print(f"GOT-GROUP {device.device_id} {body}", flush=True)
        members = set()
        for nick in xep_0045.get_roster(room):
            jid = xep_0045.get_jid_property(room, nick, "jid")
            if nick != NICK and jid:
                members.add(JID(JID(jid).bare))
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
