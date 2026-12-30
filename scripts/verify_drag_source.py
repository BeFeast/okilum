"""A separate GTK 3 Wayland client with selected text for scripts/verify."""
import ctypes
import sys

# The rig has the GTK runtime but no Python GI bindings.
gtk = ctypes.CDLL('libgtk-3.so.0')
gtk.gtk_window_new.restype = ctypes.c_void_p
gtk.gtk_label_new.restype = ctypes.c_void_p
gtk.gtk_init(None, None)
window = ctypes.c_void_p(gtk.gtk_window_new(0))
label = ctypes.c_void_p(gtk.gtk_label_new(sys.argv[1].encode()))
gtk.gtk_window_set_title(window, b'VerifyDragSource')
gtk.gtk_window_set_decorated(window, 0)
gtk.gtk_window_set_default_size(window, 240, 120)
gtk.gtk_container_add(window, label)
gtk.gtk_label_set_selectable(label, 1)
gtk.gtk_widget_show_all(window)
gtk.gtk_label_select_region(label, 0, -1)
gtk.gtk_main()
