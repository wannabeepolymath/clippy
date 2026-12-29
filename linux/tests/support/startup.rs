// Run in a fresh linux/dev/headless session with temporary XDG directories.
use super::*;
use std::{cell::Cell, process::Command, time::Duration};

// Headless GNOME starts in the overview. Focus the only window with Alt+Tab,
// then send Escape through Mutter while the GTK main loop is running.
const ESCAPE: &str = r#"
import dbus, time
bus = dbus.SessionBus()
shell = dbus.Interface(bus.get_object("org.gnome.Shell", "/org/gnome/Shell"), "org.freedesktop.DBus.Properties")
shell.Set("org.gnome.Shell", "OverviewActive", dbus.Boolean(False))
name = "org.gnome.Mutter.RemoteDesktop"
manager = bus.get_object(name, "/org/gnome/Mutter/RemoteDesktop")
session = dbus.Interface(bus.get_object(name, manager.CreateSession(dbus_interface=name)), name + ".Session")
session.Start()
time.sleep(.5)
session.NotifyKeyboardKeycode(56, True)
session.NotifyKeyboardKeycode(15, True)
session.NotifyKeyboardKeycode(15, False)
session.NotifyKeyboardKeycode(56, False)
time.sleep(.5)
session.NotifyKeyboardKeycode(1, True)
session.NotifyKeyboardKeycode(1, False)
time.sleep(.1)
session.Stop()
"#;

#[test]
#[ignore = "isolated desktop"]
fn startup_windows() {
    assert!(glib::user_data_dir().starts_with(std::env::temp_dir()));
    let unsupported = std::env::var("XDG_CURRENT_DESKTOP").as_deref() == Ok("GNOME")
        && std::env::var_os("DISPLAY").is_none();
    if unsupported {
        assert!(glib::user_runtime_dir().join("desktop.log").is_file());
    }
    let seen = Rc::new(Cell::new(None));
    let observed = seen.clone();
    glib::timeout_add_local_once(Duration::from_secs(1), move || {
        let windows: Vec<_> = gtk::Window::list_toplevels()
            .into_iter()
            .filter(|w| w.is_mapped())
            .filter_map(|w| w.downcast::<gtk::Window>().ok())
            .collect();
        let escape = if unsupported
            && windows.len() == 1
            && windows[0].title().as_deref() == Some("Clippy cannot start")
        {
            Some(
                Command::new("python3")
                    .args(["-c", ESCAPE])
                    .spawn()
                    .unwrap(),
            )
        } else {
            gio::Application::default().unwrap().quit();
            None
        };
        observed.set(Some((windows.len(), escape)));
    });
    let timeout = seen.clone();
    glib::timeout_add_local_once(Duration::from_secs(6), move || {
        timeout.set(None);
        gio::Application::default().unwrap().quit();
    });
    let code = run(&["clippy".into()]);
    let (count, escape) = seen
        .take()
        .expect("startup exited early or Escape timed out");
    if unsupported {
        assert_eq!(count, 1);
        assert!(escape.unwrap().wait().unwrap().success());
        assert_eq!(code, glib::ExitCode::FAILURE);
    } else {
        assert_eq!(count, 1);
        assert_eq!(code, glib::ExitCode::SUCCESS);
    }
}
