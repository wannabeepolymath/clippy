"""Inspect only Clippy's controls on the private test desktop."""
import gi, sys, time
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi

def find(obj):
    if obj.get_name() == sys.argv[2]:
        return obj
    for i in range(obj.get_child_count()):
        child = find(obj.get_child_at_index(i))
        if child:
            return child

for _ in range(30):
    desktop = Atspi.get_desktop(0)
    found = next((v for i in range(desktop.get_child_count())
                  if desktop.get_child_at_index(i).get_name().lower() == "clippy"
                  and (v := find(desktop.get_child_at_index(i)))), None)
    if found:
        break
    time.sleep(.05)
assert bool(found) == (sys.argv[1] != "absent"), sys.argv[2]
if sys.argv[1] == "click":
    assert found.get_action_iface().do_action(0)
