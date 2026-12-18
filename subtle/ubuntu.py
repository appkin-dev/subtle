"""Ubuntu desktop window. GTK and WebKitGTK come from the distribution.

GTK owns its event loop. Device capture, file work and recognition stay on
the existing workers. A second invocation reaches the first through GApplication.
"""

from __future__ import annotations

import threading

from . import models
from .controller import Controller
from .dictation import Dictation
from .server import Server


def run(args) -> int:
    import gi

    gi.require_version("Gtk", "3.0")
    gi.require_version("Gdk", "3.0")
    gi.require_version("WebKit2", "4.1")
    from gi.repository import Gdk, Gio, GLib, Gtk, WebKit2

    app = Gtk.Application(application_id=models.APP_ID, flags=Gio.ApplicationFlags.HANDLES_COMMAND_LINE)
    controller = Controller(args.backend)
    window = server = indicator = None

    def show(*_):
        window.show_all()
        window.present()

    def copy(text):
        def set_text():
            clip = Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD)
            clip.set_text(text, -1)
            clip.store()

        GLib.idle_add(set_text)

    def toggle(action):
        if not controller.settings["welcome_done"]:
            show()
            return

        def perform():
            try:
                if action == "meeting":
                    controller.toggle_meeting()
                else:
                    controller.api_dictate("finish" if controller.dictation.listening else "start")
            except Exception as e:
                controller.emit("error", message=str(e))

        threading.Thread(target=perform, name="desktop-shortcut", daemon=True).start()

    def make_indicator():
        # A GNOME session without the indicator extension has no way to unhide a tray window.
        try:
            gi.require_version("AyatanaAppIndicator3", "0.1")
            from gi.repository import AyatanaAppIndicator3 as Indicator

            bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
            owner, = bus.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                                   "NameHasOwner", GLib.Variant("(s)", ("org.kde.StatusNotifierWatcher",)),
                                   None, Gio.DBusCallFlags.NONE, 1000, None).unpack()
            if not owner:
                return None
        except (ImportError, ValueError, GLib.Error):
            return None
        icon = Indicator.Indicator.new(models.APP_ID, "subtle", Indicator.IndicatorCategory.APPLICATION_STATUS)
        menu = Gtk.Menu()
        for title, callback in (("Open Subtle", show), ("Start or stop meeting", lambda *_: toggle("meeting")),
                                ("Start or finish dictation", lambda *_: toggle("dictation")),
                                ("Quit", lambda *_: app.quit())):
            item = Gtk.MenuItem.new_with_label(title)
            item.connect("activate", callback)
            menu.append(item)
        menu.show_all()
        icon.set_menu(menu)
        icon.set_status(Indicator.IndicatorStatus.ACTIVE)
        return icon

    def sync_settings():
        nonlocal indicator
        window.set_keep_above(bool(controller.settings["on_top"]))
        if controller.settings["tray"]:
            if indicator is None:
                indicator = make_indicator()
        elif indicator is not None:
            show()
            from gi.repository import AyatanaAppIndicator3 as Indicator

            indicator.set_status(Indicator.IndicatorStatus.PASSIVE)
            indicator = None

    def close(*_):
        if indicator is not None:
            window.hide()
        else:
            app.quit()
        return True

    def pick_file():
        # Called from the HTTP request thread. The response is sent after the dialog closes.
        done, chosen = threading.Event(), []

        def choose():
            dialog = Gtk.FileChooserNative.new("Choose audio or video", window, Gtk.FileChooserAction.OPEN,
                                               "Open", "Cancel")
            try:
                if dialog.run() == Gtk.ResponseType.ACCEPT:
                    chosen.append(dialog.get_filename())
            finally:
                dialog.destroy()
                done.set()

        GLib.idle_add(choose)
        done.wait()
        return chosen[0] if chosen else None

    def navigate(view, decision, kind):
        if kind != WebKit2.PolicyDecisionType.NAVIGATION_ACTION:
            return False
        url = decision.get_navigation_action().get_request().get_uri()
        if url == server.url:
            return False
        decision.ignore()
        if url.startswith("mailto:"):
            Gio.AppInfo.launch_default_for_uri(url, None)
        return True

    def create():
        nonlocal window, server
        window = Gtk.ApplicationWindow(application=app, title="Subtle")
        window.set_icon_name("subtle")
        window.set_default_size(1200, 780)
        window.set_size_request(720, 480)
        window.connect("delete-event", close)
        view = WebKit2.WebView.new_with_context(WebKit2.WebContext.new_ephemeral())
        view.connect("decide-policy", navigate)
        window.add(view)
        controller.pick_file = pick_file
        controller.dictation = Dictation(controller, copy)
        controller.listeners.append(lambda event: event["type"] == "settings" and GLib.idle_add(sync_settings))
        sync_settings()
        server = Server(controller)
        server.start()
        view.load_uri(server.url)
        threading.Thread(target=controller.boot, name="startup", daemon=True).start()

    def command(application, line):
        initial = window is None
        if initial:
            create()
        argv = line.get_arguments()[1:]
        if "meeting" in argv or "dictation" in argv:
            if controller.settings["welcome_done"]:
                toggle("meeting" if "meeting" in argv else "dictation")
                if not initial or indicator is not None:
                    return 0
            show()
        elif not (initial and indicator is not None and ("hidden" in argv or controller.settings["start_hidden"])):
            show()
        return 0

    app.connect("command-line", command)
    argv = ["subtle"]
    if args.hidden:
        argv.append("hidden")
    if args.toggle_meeting:
        argv.append("meeting")
    if args.toggle_dictation:
        argv.append("dictation")
    try:
        return app.run(argv)
    finally:
        if server:
            server.stop()
            controller.dictation.cancel()
            controller.shutdown()
