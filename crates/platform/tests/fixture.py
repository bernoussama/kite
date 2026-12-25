"""A fullscreen GTK window that logs the input it receives, one event per line."""
import sys

import gi

gi.require_version("Gdk", "3.0")
gi.require_version("Gtk", "3.0")
from gi.repository import Gdk, Gtk

log = open(sys.argv[1], "a", buffering=1)


def say(*words):
    print(*words, file=log)
    print("fixture:", *words, file=sys.stderr)


window = Gtk.Window(title="Kite fixture")
window.add_events(Gdk.EventMask.SCROLL_MASK | Gdk.EventMask.BUTTON_PRESS_MASK
                  | Gdk.EventMask.BUTTON_RELEASE_MASK)
window.connect("button-press-event", lambda _, e: say("press", round(e.x_root), round(e.y_root)))
window.connect("button-release-event", lambda _, e: say("release", round(e.x_root), round(e.y_root)))
window.connect("scroll-event", lambda _, e: say("scroll", e.get_scroll_deltas()[2]))
window.connect("key-press-event", lambda _, e: say(
    "key", Gdk.keyval_name(e.keyval), int(e.state), e.hardware_keycode))
window.connect("destroy", Gtk.main_quit)

box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=20, margin=40)
email = Gtk.Entry(text="old", name="email")
email.get_accessible().set_name("Email")
email.connect("changed", lambda e: say("email", e.get_text()))
password = Gtk.Entry(text="correct-horse", visibility=False)
box.add(email)
box.add(password)
for label in ("Save", "Delete account"):
    button = Gtk.Button(label=label, halign=Gtk.Align.START)
    button.connect("clicked", lambda _, l=label: say("clicked", l))
    box.add(button)
# Gtk.Label has no GdkWindow, so raw clicks/drags/scrolls still reach `window`
# while AT-SPI reports a named label instead of an unknown empty box.
area = Gtk.Label(label="Open area")
area.set_halign(Gtk.Align.FILL)
area.set_valign(Gtk.Align.FILL)
area.set_hexpand(True)
area.set_vexpand(True)
box.pack_end(area, True, True, 0)
window.add(box)
window.show_all()

screen = window.get_screen()
display = screen.get_display()
left = min(range(display.get_n_monitors()), key=lambda i: display.get_monitor(i).get_geometry().x)
window.fullscreen_on_monitor(screen, left)
Gtk.main()
