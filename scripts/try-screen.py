#!/usr/bin/env python3
"""Runs a command where a desktop seems to share its screen.

It gets a PipeWire server and a D-Bus session of its own, with speakers that
are not there and a portal that asks nobody. The first time an app asks for a screen, the user "declines".
The second time it gets GStreamer's test pattern, until the desktop ends that
after three seconds. From then on it gets the pattern until its window is
"closed", ten seconds later.

    scripts/try-screen.py cargo test -p caelum-camera -- --ignored screen

Needs pipewire, wireplumber, gst-launch-1.0 with pipewiresink, and dbus and gi
for Python.
"""

import os
import re
import signal
import socket
import subprocess
import sys
import tempfile
import time

NAME = "org.freedesktop.portal.Desktop"
PATH = "/org/freedesktop/portal/desktop"
CAST = "org.freedesktop.portal.ScreenCast"
SOURCE = (
    "videotestsrc is-live=true pattern=smpte ! "
    "video/x-raw,format=BGRx,width=1366,height=768,framerate=30/1 ! "
    "pipewiresink mode=provide "
    "stream-properties=props,media.class=Video/Source,node.name=screen"
)

SPEAKERS = (
    "{ factory.name=support.null-audio-sink node.name=speakers "
    "media.class=Audio/Sink audio.position=[FL FR] object.linger=true }"
)


def without_bus():
    """PipeWire's own programs would ask the portal, which waits for them."""
    return {k: v for k, v in os.environ.items() if k != "DBUS_SESSION_BUS_ADDRESS"}


def quiet(*command):
    log = open(os.path.join(os.environ["XDG_RUNTIME_DIR"], command[0] + ".log"), "ab")
    return subprocess.Popen(command, stdout=log, stderr=log, env=without_bus())


def node():
    """The pattern's node, once it is there."""
    for _ in range(100):
        listed = subprocess.run(
            ["pw-cli", "ls", "Node"], capture_output=True, text=True, env=without_bus()
        )
        for it in re.split(r"^\s*id ", listed.stdout, flags=re.MULTILINE):
            if 'node.name = "screen"' in it:
                return int(it.split(",")[0])
        time.sleep(0.1)
    sys.exit("The test pattern does not start.")


def portal(ready):
    import dbus
    import dbus.service
    from dbus.mainloop.glib import DBusGMainLoop
    from gi.repository import GLib

    DBusGMainLoop(set_as_default=True)
    bus = dbus.SessionBus()

    class Request(dbus.service.Object):
        @dbus.service.signal("org.freedesktop.portal.Request", signature="ua{sv}")
        def Response(self, response, results):
            pass

    class Session(dbus.service.Object):
        @dbus.service.signal("org.freedesktop.portal.Session", signature="a{sv}")
        def Closed(self, details):
            pass

        @dbus.service.method("org.freedesktop.portal.Session")
        def Close(self):
            print("portal: the app ended it", flush=True)
            self.remove_from_connection()

    class Portal(dbus.service.Object):
        def __init__(self):
            super().__init__(bus, PATH)
            self.sessions = {}
            self.asked = 0
            self.pattern = None

        def path(self, kind, sender, token):
            return f"{PATH}/{kind}/{sender[1:].replace('.', '_')}/{token}"

        def answer(self, sender, options, response, results):
            path = self.path("request", sender, options["handle_token"])
            request = Request(bus, path)

            def respond():
                request.Response(response, dbus.Dictionary(results, signature="sv"))
                request.remove_from_connection()

            GLib.timeout_add(50, respond)
            return dbus.ObjectPath(path)

        @dbus.service.method(CAST, "a{sv}", "o", sender_keyword="sender")
        def CreateSession(self, options, sender):
            path = self.path("session", sender, options["session_handle_token"])
            self.sessions[path] = Session(bus, path)
            return self.answer(sender, options, dbus.UInt32(0), {"session_handle": path})

        @dbus.service.method(CAST, "oa{sv}", "o", sender_keyword="sender")
        def SelectSources(self, session, options, sender):
            print("portal: wanted", dict(options), flush=True)
            return self.answer(sender, options, dbus.UInt32(0), {})

        @dbus.service.method(CAST, "osa{sv}", "o", sender_keyword="sender")
        def Start(self, session, parent, options, sender):
            self.asked += 1
            if self.asked == 1:
                return self.answer(sender, options, dbus.UInt32(1), {})
            if self.pattern is None or self.pattern.poll() is not None:
                self.pattern = quiet("gst-launch-1.0", *SOURCE.split())
            shown = node()
            if self.asked == 2:
                closed = self.sessions[session].Closed
                GLib.timeout_add(3000, lambda: closed(dbus.Dictionary(signature="sv")))
            else:
                GLib.timeout_add(10000, lambda: self.pattern.terminate())
            stream = dbus.Struct(
                (dbus.UInt32(shown), dbus.Dictionary({"source_type": dbus.UInt32(1)}, signature="sv")), signature="ua{sv}"
            )
            streams = dbus.Array([stream], signature="(ua{sv})")
            return self.answer(sender, options, dbus.UInt32(0), {"streams": streams})

        @dbus.service.method(CAST, "oa{sv}", "h")
        def OpenPipeWireRemote(self, session, options):
            remote = socket.socket(socket.AF_UNIX)
            remote.connect(os.path.join(os.environ["XDG_RUNTIME_DIR"], "pipewire-0"))
            return dbus.types.UnixFd(remote)

        @dbus.service.method(dbus.PROPERTIES_IFACE, "ss", "v")
        def Get(self, interface, name):
            return self.GetAll(interface)[name]

        @dbus.service.method(dbus.PROPERTIES_IFACE, "s", "a{sv}")
        def GetAll(self, interface):
            return {
                "version": dbus.UInt32(5),
                "AvailableSourceTypes": dbus.UInt32(3),
                "AvailableCursorModes": dbus.UInt32(7),
            }

    name = dbus.service.BusName(NAME, bus)
    served = Portal()
    os.write(ready, b"1")

    def end():
        if served.pattern:
            served.pattern.terminate()
            served.pattern.wait()
        loop.quit()

    loop = GLib.MainLoop()
    GLib.unix_signal_add(GLib.PRIORITY_HIGH, signal.SIGTERM, end)
    loop.run()
    del name


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    if "CAELUM_TRY_SCREEN" not in os.environ:
        os.environ["CAELUM_TRY_SCREEN"] = "1"
        os.execvp("dbus-run-session", ["dbus-run-session", "--", *sys.argv])
    with tempfile.TemporaryDirectory() as runtime:
        os.environ["XDG_RUNTIME_DIR"] = runtime
        started = [quiet("pipewire")]
        time.sleep(0.5)
        started.append(quiet("wireplumber"))
        # Without speakers, programs that play something give up.
        quiet("pw-cli", "create-node", "adapter", SPEAKERS).wait()
        is_ready, ready = os.pipe()
        child = os.fork()
        if child == 0:
            portal(ready)
            os._exit(0)
        os.close(ready)
        try:
            if not os.read(is_ready, 1):
                sys.exit("The portal does not start.")
            return subprocess.run(sys.argv[1:]).returncode
        finally:
            os.kill(child, signal.SIGTERM)
            os.waitpid(child, 0)
            for process in reversed(started):
                process.terminate()
                process.wait()


if __name__ == "__main__":
    sys.exit(main())
