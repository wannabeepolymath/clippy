//! Run under linux/dev/headless {wayland,x11} with --test-threads=1.
use clippy::paste::{Backend, Keys, Paster};
use gtk::{
    gdk::{Key, ModifierType as Mods},
    glib::{MainContext, Propagation},
    prelude::*,
};
use std::{
    cell::RefCell,
    env,
    io::{self, Write},
    process::{Child, Command, Stdio},
    rc::Rc,
    thread,
    time::{Duration, Instant},
};

#[test]
fn backend_selection() {
    // Isolate environment changes from GTK and the rest of the test suite.
    let Ok(scenario) = env::var("CLIPPY_TEST_PASTE") else {
        let check = |scenario: &str| {
            let mut command = Command::new(env::current_exe().unwrap());
            command
                .args(["--exact", "backend_selection"])
                .env("CLIPPY_TEST_PASTE", scenario)
                .env_remove("WAYLAND_SOCKET");
            if scenario == "no display" {
                command.env_remove("WAYLAND_DISPLAY").env_remove("DISPLAY");
            } else {
                command
                    .env("WAYLAND_DISPLAY", "/nonexistent/wayland")
                    .env("XDG_CURRENT_DESKTOP", scenario);
            }
            assert!(command.status().unwrap().success(), "{scenario}");
        };
        check("no display");
        if env::var("XAUTHORITY").is_ok_and(|s| s.contains("/xvfb-run.")) {
            check("fallback");
            check("KDE");
            check("ubuntu:GNOME");
        }
        return;
    };
    if scenario == "fallback" {
        assert_eq!(Paster::connect().unwrap().backend(), Backend::X11Test);
        return;
    }
    let error = Paster::connect().err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    assert!(error
        .to_string()
        .contains("Automatic paste is not available on this desktop yet"));
    assert!(error.to_string().contains("Ctrl+V"));
}

fn wait(label: &str, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "waiting for {label}"
        );
        if !MainContext::default().iteration(false) {
            thread::sleep(Duration::from_millis(1));
        }
    }
}

fn run(program: &str, args: &[&str]) {
    assert!(Command::new(program).args(args).status().unwrap().success());
}

fn copy(wayland: bool) -> Child {
    let mut command = Command::new(if wayland { "wl-copy" } else { "xclip" });
    if wayland {
        command.arg("--foreground");
    } else {
        // Foreground xclip otherwise logs every selection request.
        command.stderr(Stdio::null()).args([
            "-quiet",
            "-selection",
            "clipboard",
            "-target",
            "UTF8_STRING",
        ]);
    }
    let mut child = command.stdin(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(b"ok").unwrap();
    child
}

#[test]
fn focused_entry() {
    let wayland = env::var("WLR_BACKENDS").as_deref() == Ok("headless");
    if !wayland && !env::var("XAUTHORITY").is_ok_and(|s| s.contains("/xvfb-run.")) {
        eprintln!("Skipping keyboard injection outside linux/dev/headless");
        return;
    }
    let paster = Paster::connect().unwrap();
    assert_eq!(
        paster.backend(),
        if wayland {
            Backend::WaylandVirtualKeyboard
        } else {
            Backend::X11Test
        }
    );
    gtk::init().unwrap();
    let entry = gtk::Entry::new();
    let window = gtk::Window::builder()
        .title("PasteTarget")
        .child(&entry)
        .build();
    let events = Rc::new(RefCell::new(Vec::new()));
    let controller = gtk::EventControllerKey::new();
    controller.set_propagation_phase(gtk::PropagationPhase::Capture);
    let log = events.clone();
    controller.connect_key_pressed(move |_, key, _, state| {
        log.borrow_mut().push((true, key, state));
        if matches!(key, Key::F1 | Key::F2) || (key == Key::V && state.contains(Mods::SHIFT_MASK)) {
            Propagation::Stop
        } else {
            Propagation::Proceed
        }
    });
    let log = events.clone();
    controller.connect_key_released(move |_, key, _, state| {
        log.borrow_mut().push((false, key, state));
    });
    window.add_controller(controller);
    window.present();
    entry.grab_focus();
    wait("mapped window", || window.is_mapped());
    if !wayland {
        gtk::prelude::WidgetExt::display(&window).sync();
        run(
            "xdotool",
            &[
                "search",
                "--onlyvisible",
                "--name",
                "^PasteTarget$",
                "windowfocus",
            ],
        );
    }
    wait("keyboard focus", || window.is_active());
    let mut owner = copy(wayland);
    wait("text clipboard", || {
        entry
            .clipboard()
            .formats()
            .contains_type(String::static_type())
    });

    let saw = |key, state| events.borrow().contains(&(true, key, state));
    paster.paste(Keys::CtrlV).unwrap();
    wait("Ctrl+V", || entry.text() == "ok");
    assert!(saw(Key::v, Mods::CONTROL_MASK));
    paster.paste(Keys::CtrlShiftV).unwrap();
    wait("Ctrl+Shift+V", || {
        saw(Key::V, Mods::CONTROL_MASK | Mods::SHIFT_MASK)
    });
    let keyboard = gtk::prelude::WidgetExt::display(&window)
        .default_seat()
        .unwrap()
        .keyboard()
        .unwrap();
    wait("modifiers released", || {
        keyboard.modifier_state().is_empty()
    });

    // F1 and F2 come from the same other keyboard, on either side of the
    // paste. Verify its modifier state at the target, not just in the sender.
    let mut other = if wayland {
        Command::new("wtype")
            .args([
                "-M", "alt", "-k", "F1", "-s", "1000", "-k", "F2", "-m", "alt", "q",
            ])
            .spawn()
            .unwrap()
    } else {
        Command::new("xdotool")
            .args([
                "keydown", "Alt_L", "key", "F1", "sleep", "1", "key", "F2", "keyup", "Alt_L",
                "key", "q",
            ])
            .spawn()
            .unwrap()
    };
    wait("held Alt", || saw(Key::F1, Mods::ALT_MASK));
    // F1 is a fence: a duplicate shortcut queued before it must also be in the log.
    let log = events.take();
    let end = log
        .iter()
        .position(|(_, key, _)| matches!(*key, Key::Alt_L | Key::F1))
        .unwrap();
    let ctrl = Mods::CONTROL_MASK;
    let both = ctrl | Mods::SHIFT_MASK;
    let none = Mods::empty();
    let mut expected = Vec::new();
    for (v, mask) in [(Key::v, ctrl), (Key::V, both)] {
        if !wayland {
            expected.push((true, Key::Control_L, none));
            if mask == both {
                expected.push((true, Key::Shift_L, ctrl));
            }
        }
        expected.extend([(true, v, mask), (false, v, mask)]);
        if !wayland {
            if mask == both {
                expected.push((false, Key::Shift_L, both));
            }
            expected.push((false, Key::Control_L, ctrl));
        }
    }
    assert_eq!(&log[..end], expected);
    paster.paste(Keys::CtrlShiftV).unwrap();
    wait("Ctrl+Shift+V with Alt down", || {
        saw(Key::V, Mods::CONTROL_MASK | Mods::SHIFT_MASK)
    });
    paster.paste(Keys::CtrlV).unwrap();
    wait("paste with Alt down", || entry.text() == "okok");
    assert!(!saw(Key::F2, Mods::ALT_MASK));
    wait("Alt restored", || saw(Key::F2, Mods::ALT_MASK));
    wait("unmodified character", || entry.text() == "okokq");
    assert!(saw(Key::q, Mods::empty()));
    assert!(other.wait().unwrap().success());

    entry.set_text("");
    let mut times = Vec::new();
    for _ in 0..100 {
        let start = Instant::now();
        paster.paste(Keys::CtrlV).unwrap();
        times.push(start.elapsed());
    }
    times.sort();
    eprintln!(
        "{:?} median {:?}, p95 {:?}, max {:?}",
        paster.backend(),
        times[50],
        times[94],
        times[99]
    );
    let expected = "ok".repeat(100);
    wait("100 pastes", || entry.text().as_str() == expected);

    if !wayland {
        run("setxkbmap", &["-layout", "us", "-variant", "dvorak"]);
        entry.set_text("");
        paster.paste(Keys::CtrlV).unwrap();
        wait("Dvorak paste", || entry.text() == "ok");
        run("setxkbmap", &["ru"]);
        let error = paster.paste(Keys::CtrlV).unwrap_err();
        assert!(error.to_string().contains("no key producing 'v'"));
        run("setxkbmap", &["us"]);
        paster.paste(Keys::CtrlV).unwrap();
        wait("paste after layout error", || entry.text() == "okok");
    }
    owner.kill().unwrap();
    owner.wait().unwrap();
    window.close();
}
