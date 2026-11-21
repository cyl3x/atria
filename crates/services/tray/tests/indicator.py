# A real libayatana-appindicator item for tests/headless.rs, what nm-applet and others use: a
# menu with a mnemonic, a separator, a check box, and a submenu; it asks for attention after
# the seconds given, and prints what is clicked.
import sys
import gi
gi.require_version("Gtk", "3.0")
gi.require_version("AyatanaAppIndicator3", "0.1")
from gi.repository import Gtk, GLib, AyatanaAppIndicator3 as AppIndicator

indicator = AppIndicator.Indicator.new(
    "atria-e2e", "network-wireless", AppIndicator.IndicatorCategory.HARDWARE
)
indicator.set_status(AppIndicator.IndicatorStatus.ACTIVE)
indicator.set_title("E2E Indicator")

menu = Gtk.Menu()
open_item = Gtk.MenuItem.new_with_mnemonic("_Open")
open_item.connect("activate", lambda _: print("clicked: Open", flush=True))
menu.append(open_item)
menu.append(Gtk.SeparatorMenuItem())
check = Gtk.CheckMenuItem.new_with_label("Enabled")
check.set_active(True)
menu.append(check)
more = Gtk.MenuItem.new_with_label("More")
submenu = Gtk.Menu()
submenu.append(Gtk.MenuItem.new_with_label("Inner"))
more.set_submenu(submenu)
menu.append(more)
menu.show_all()
indicator.set_menu(menu)

def attention():
    indicator.set_status(AppIndicator.IndicatorStatus.ATTENTION)
    indicator.set_attention_icon_full("dialog-warning", "attention")
    print("status: attention", flush=True)
    return False

GLib.timeout_add_seconds(int(sys.argv[1]) if len(sys.argv) > 1 else 5, attention)
print("indicator running", flush=True)
Gtk.main()
