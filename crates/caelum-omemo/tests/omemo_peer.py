# SPDX-License-Identifier: AGPL-3.0-or-later
# Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.
"""
An OMEMO device run by python-omemo with its oldmemo (legacy OMEMO) or
twomemo (OMEMO 2) backend, chosen by the first argument, driven over stdin
and stdout with one JSON object per line. tests/interop.rs runs it to check
Vireo against an independent implementation of both.

Requests (each answered with one JSON line, or {"error": ...}):
  {"op": "init", "jid": J}               -> {"device_id", "bundle", "device_list"}
  {"op": "publish", "jid": J, "device_list": XML, "bundles": {id: XML}}
                                          -> {} (another account's PEP data)
  {"op": "encrypt", "to": J, "body": S}  -> {"xml"}
  {"op": "decrypt", "from": J, "xml": X} -> {"body", "device", "sent"}
  {"op": "bundle"}                       -> {"bundle"} (after pre key changes)

"sent" lists messages python-omemo sent by itself, such as the empty
message that completes a session.
"""

import asyncio
import json
import sys
import xml.etree.ElementTree as ET

import omemo
import oldmemo
import oldmemo.etree
import twomemo
import twomemo.etree

if sys.argv[1:] == ["twomemo"]:
    BACKEND, ETREE, NS = twomemo.Twomemo, twomemo.etree, twomemo.twomemo.NAMESPACE
else:
    BACKEND, ETREE, NS = oldmemo.Oldmemo, oldmemo.etree, oldmemo.oldmemo.NAMESPACE
ET.register_namespace("", NS)


def to_xml(element):
    return ET.tostring(element, encoding="unicode")


class MemoryStorage(omemo.Storage):
    def __init__(self):
        super().__init__()
        self.data = {}

    async def _load(self, key):
        if key in self.data:
            return omemo.Just(self.data[key])
        return omemo.Nothing()

    async def _store(self, key, value):
        self.data[key] = value

    async def _delete(self, key):
        self.data.pop(key, None)


# PEP as the peer sees it: (jid -> device list XML), ((jid, id) -> bundle XML)
DEVICE_LISTS = {}
BUNDLES = {}
OWN = {"jid": None, "bundle": None, "device_list": None}
SENT = []


class Manager(omemo.SessionManager):
    @staticmethod
    async def _upload_bundle(bundle):
        OWN["bundle"] = to_xml(ETREE.serialize_bundle(bundle))

    @staticmethod
    async def _download_bundle(namespace, bare_jid, device_id):
        xml = BUNDLES.get((bare_jid, device_id))
        if xml is None:
            raise omemo.BundleNotFound(f"no bundle for {bare_jid}/{device_id}")
        return ETREE.parse_bundle(ET.fromstring(xml), bare_jid, device_id)

    @staticmethod
    async def _delete_bundle(namespace, device_id):
        pass

    @staticmethod
    async def _upload_device_list(namespace, device_list):
        OWN["device_list"] = to_xml(ETREE.serialize_device_list(device_list))

    @staticmethod
    async def _download_device_list(namespace, bare_jid):
        xml = DEVICE_LISTS.get(bare_jid)
        if xml is None:
            return {}
        return ETREE.parse_device_list(ET.fromstring(xml))

    async def _evaluate_custom_trust_level(self, device):
        return omemo.TrustLevel.TRUSTED

    async def _make_trust_decision(self, undecided, identifier):
        pass

    @staticmethod
    async def _send_message(message, bare_jid):
        SENT.append(to_xml(ETREE.serialize_message(message)))


async def main():
    manager = None
    for line in sys.stdin:
        request = json.loads(line)
        op = request["op"]
        try:
            if op == "init":
                OWN["jid"] = request["jid"]
                manager = await Manager.create(
                    [BACKEND(MemoryStorage())],
                    MemoryStorage(),
                    request["jid"],
                    None,
                    "trusted",
                )
                device, _ = await manager.get_own_device_information()
                reply = {
                    "device_id": device.device_id,
                    "bundle": OWN["bundle"],
                    "device_list": OWN["device_list"],
                }
            elif op == "publish":
                jid = request["jid"]
                DEVICE_LISTS[jid] = request["device_list"]
                for device_id, xml in request["bundles"].items():
                    BUNDLES[(jid, int(device_id))] = xml
                await manager.refresh_device_lists(jid)
                reply = {}
            elif op == "encrypt":
                messages, errors = await manager.encrypt(
                    frozenset([request["to"]]),
                    {NS: request["body"].encode("utf-8")},
                )
                if errors:
                    raise RuntimeError(f"encryption errors: {errors}")
                (message,) = [m for m in messages if m.namespace == NS]
                reply = {"xml": to_xml(ETREE.serialize_message(message))}
            elif op == "decrypt":
                SENT.clear()
                element = ET.fromstring(request["xml"])
                if NS == twomemo.twomemo.NAMESPACE:
                    message = ETREE.parse_message(element, request["from"])
                else:
                    message = await ETREE.parse_message(
                        element, request["from"], OWN["jid"], manager
                    )
                body, device, _ = await manager.decrypt(message)
                reply = {
                    "body": None if body is None else body.decode("utf-8"),
                    "device": device.device_id,
                    "sent": list(SENT),
                }
            elif op == "bundle":
                reply = {"bundle": OWN["bundle"]}
            else:
                raise ValueError(f"unknown op {op}")
        except Exception as e:  # reported to the test, which fails on it
            reply = {"error": f"{type(e).__name__}: {e}"}
        print(json.dumps(reply), flush=True)


asyncio.run(main())
