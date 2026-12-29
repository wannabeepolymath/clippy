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
                    .env("XDG_SESSION_TYPE", "x11")
                    .env("XDG_CURRENT_DESKTOP", scenario);
            }
            assert!(command.status().unwrap().success(), "{scenario}");
        };
        check("no display");
        if env::var("XAUTHORITY").is_ok_and(|s| s.contains("/xvfb-run.")) {
            // A stale Wayland socket must not disable XTEST on X11. The
            // live KDE case is covered by portal::permission_and_paste.
            check("XFCE");
            check("KDE");
            check("Plasma");
            check("ubuntu:GNOME");
        }
        return;
    };
    if scenario != "no display" {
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
    let layout = env::var("CLIPPY_TEST_PORTAL_LAYOUT").ok();
    let portal = layout.is_some();
    if !portal && !wayland && !env::var("XAUTHORITY").is_ok_and(|s| s.contains("/xvfb-run.")) {
        eprintln!("Skipping keyboard injection outside linux/dev/headless");
        return;
    }
    let mut paster = Paster::connect().unwrap();
    assert_eq!(
        paster.backend(),
        if portal {
            Backend::RemoteDesktop
        } else if wayland {
            Backend::WaylandVirtualKeyboard
        } else {
            Backend::X11Test
        }
    );
    if portal {
        let dir = std::path::PathBuf::from(env::var_os("XDG_RUNTIME_DIR").unwrap());
        MainContext::new().block_on(paster.authorize(&dir)).unwrap();
        assert!(dir.join("paste-restore-token").exists());
    }
    gtk::init().unwrap();
    let entry = gtk::Entry::new();
    let window = gtk::Window::builder()
        .title("PasteTarget")
        .child(&entry)
        .build();
    let events = Rc::new(RefCell::new(Vec::new()));
    let matrix = env::var_os("CLIPPY_TEST_KEYCODE").is_some();
    let group = i32::from(layout.as_deref() == Some("ru-active"));
    let (lower, upper) = if matches!(layout.as_deref(), Some("ru-active" | "ru")) {
        (Key::Cyrillic_em, Key::Cyrillic_EM)
    } else {
        (Key::v, Key::V)
    };
    let controller = gtk::EventControllerKey::new();
    controller.set_propagation_phase(gtk::PropagationPhase::Capture);
    let log = events.clone();
    let expected = if layout.as_deref() == Some("dvorak") {
        60
    } else {
        55
    };
    let text = entry.first_child().unwrap();
    controller.connect_key_pressed(move |c, key, code, state| {
        if portal && (key == lower || key == upper) {
            assert_eq!(code, expected);
            let event = c
                .current_event()
                .unwrap()
                .downcast::<gtk::gdk::KeyEvent>()
                .unwrap();
            assert_eq!(event.layout() as i32, group);
            // Add a terminal-style binding for the shifted shortcut.
            if key == upper {
                text.emit_by_name::<()>("paste-clipboard", &[]);
            }
        }
        log.borrow_mut().push((true, key, state));
        if matches!(key, Key::F1 | Key::F2) || (key == upper && state.contains(Mods::SHIFT_MASK)) {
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
    if !wayland && !portal {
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
    if portal {
        entry.clipboard().set_text("ok");
    }
    let owner = (!portal).then(|| copy(wayland));
    wait("text clipboard", || {
        entry
            .clipboard()
            .formats()
            .contains_type(String::static_type())
    });

    let saw = |key, state| events.borrow().contains(&(true, key, state));
    let code = if matrix {
        let code = gtk::prelude::WidgetExt::display(&window)
            .map_keyval(Key::v)
            .unwrap_or_default()
            .into_iter()
            .filter(|k| k.level() == 0)
            .min_by_key(|k| k.group() != group)
            .map_or(55, |k| k.keycode());
        assert_eq!(code, expected);
        Some(code)
    } else {
        (!portal).then_some(0) // XTEST and virtual keyboard ignore the hint.
    };
    let checks = std::cell::Cell::new(0);
    let paste = |keys| {
        paster
            .paste_checked(keys, code, &|| {
                checks.set(checks.get() + 1);
                true
            })
            .unwrap()
    };
    assert!(paster.paste_until(Keys::CtrlV, Instant::now()).is_err());
    paste(Keys::CtrlV);
    assert!(checks.get() >= if portal { 4 } else { 5 });
    wait("Ctrl+V event", || saw(lower, Mods::CONTROL_MASK));
    // With no Latin group, even physical Ctrl+V does not paste in GTK on KWin.
    if layout.as_deref() == Some("ru") && env::var("XDG_CURRENT_DESKTOP").unwrap() == "KDE" {
        wait("Control released", || {
            events
                .borrow()
                .iter()
                .any(|e| !e.0 && e.1 == Key::Control_L)
        });
        assert!(entry.text().is_empty());
        return;
    }
    wait("Ctrl+V", || entry.text() == "ok");
    paste(Keys::CtrlShiftV);
    wait("Ctrl+Shift+V", || {
        saw(upper, Mods::CONTROL_MASK | Mods::SHIFT_MASK)
    });
    let keyboard = gtk::prelude::WidgetExt::display(&window)
        .default_seat()
        .unwrap()
        .keyboard()
        .unwrap();
    wait("modifiers released", || {
        keyboard.modifier_state().is_empty()
    });

    if portal {
        wait("Ctrl+Shift+V paste", || entry.text() == "okok");
        window.close();
        return;
    }
    let mut owner = owner.unwrap();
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
    let after = if wayland {
        Mods::ALT_MASK
    } else {
        Mods::empty()
    };
    wait("Alt state after paste", || saw(Key::F2, after));
    wait("unmodified character", || entry.text() == "okokq");
    assert!(saw(Key::q, Mods::empty()));
    assert!(other.wait().unwrap().success());

    entry.set_text("");
    // Headless sway has no physical keyboard. Keep the seat alive when a
    // cancelled batch drops its virtual keyboard, or GTK loses keyboard focus.
    let _seat = wayland.then(|| Paster::connect().unwrap());
    // Withdraw once at each press or before the Wayland flush. The 100
    // subsequent pastes fence stray events and check the keyboard recovers.
    events.take();
    for stop in 3..=if wayland { 4 } else { 5 } {
        checks.set(0);
        let proceed = || {
            checks.set(checks.get() + 1);
            checks.get() != stop
        };
        assert!(paster
            .paste_checked(Keys::CtrlShiftV, None, &proceed)
            .is_err());
    }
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
    let repeated = "ok".repeat(100);
    wait("100 pastes", || entry.text().as_str() == repeated);
    assert!(!saw(Key::V, both));

    if !wayland {
        entry.set_text("");
        run("xdotool", &["keydown", "v"]);
        wait("held v", || entry.text() == "v");
        paster.paste(Keys::CtrlV).unwrap();
        wait("paste with V down", || entry.text() == "vok");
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

        // Fence each call so a refused chord cannot hide even a modifier press.
        use x11rb::protocol::xkb::{ConnectionExt as _, ID};
        let (c, _) = x11rb::connect(None).unwrap();
        c.xkb_use_extension(1, 0).unwrap().reply().unwrap();
        let state = || {
            c.xkb_get_state(ID::USE_CORE_KBD.into())
                .unwrap()
                .reply()
                .unwrap()
        };
        let fence = [(true, Key::F1, none), (false, Key::F1, none)];
        let check = |keys, wanted: &[_]| {
            let before = state();
            events.take();
            let result = paster.paste(keys);
            run("xdotool", &["key", "F1"]);
            wait("event fence", || events.borrow().ends_with(&fence));
            let log = events.take();
            assert!(log.strip_suffix(&fence) == Some(wanted));
            assert_eq!(state().group, before.group);
            if wanted.is_empty() {
                assert!(result
                    .unwrap_err()
                    .to_string()
                    .contains("prevents Ctrl+Shift+V"));
            } else {
                result.unwrap();
            }
        };
        let (plain, shifted) = expected.split_at(4);
        for (layout, variant) in [("us,us", ",dvorak"), ("us,ru", "")] {
            for (option, wanted) in [
                ("", shifted),
                ("grp:alt_shift_toggle", shifted),
                ("grp:ctrl_shift_toggle", &[]),
            ] {
                run(
                    "setxkbmap",
                    &[
                        "-option", "", "-layout", layout, "-variant", variant, "-option", option,
                    ],
                );
                check(Keys::CtrlV, plain);
                check(Keys::CtrlShiftV, wanted);
            }
        }
        run("setxkbmap", &["-option", "", "-layout", "us"]);
    }
    owner.kill().unwrap();
    owner.wait().unwrap();
    window.close();
}

// These change the entire server's keyboard. Run single-threaded only under Xvfb.
mod x11 {
    use super::*;
    use x11rb::{
        protocol::{
            xkb::{ConnectionExt as _, Group, ID},
            xproto::ModMask,
        },
        rust_connection::RustConnection,
    };

    fn session() -> Option<(Paster, RustConnection)> {
        if !env::var("XAUTHORITY").is_ok_and(|s| s.contains("/xvfb-run.")) {
            return None;
        }
        let (c, _) = x11rb::connect(None).unwrap();
        c.xkb_use_extension(1, 0).unwrap().reply().unwrap();
        run("setxkbmap", &["-option", "", "-layout", "us"]);
        Some((Paster::connect().unwrap(), c))
    }

    fn set(c: &RustConnection, group: Group, lock: ModMask) {
        c.xkb_latch_lock_state(
            ID::USE_CORE_KBD.into(),
            255u16.into(),
            lock,
            true,
            group,
            255u16.into(),
            false,
            0,
        )
        .unwrap()
        .check()
        .unwrap();
    }

    #[test]
    fn layout_shortcut() {
        let Some((p, c)) = session() else { return };
        p.paste(Keys::CtrlShiftV).unwrap();
        run(
            "setxkbmap",
            &["-layout", "us,ru", "-option", "grp:ctrl_shift_toggle"],
        );
        // With Shift already down, it is Control that switches layout.
        run("xdotool", &["keydown", "Shift_L"]);
        let result = p.paste(Keys::CtrlShiftV);
        run("xdotool", &["keyup", "Shift_L"]);
        let state = c
            .xkb_get_state(ID::USE_CORE_KBD.into())
            .unwrap()
            .reply()
            .unwrap();
        assert_eq!(u8::from(state.locked_group), 0, "paste result: {result:?}");
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("prevents Ctrl+Shift+V"));
    }

    #[test]
    fn locked_modifiers() {
        let Some((p, c)) = session() else { return };
        for (mask, name) in [
            (ModMask::M1, "Alt"),
            (ModMask::SHIFT, "Shift"),
            (ModMask::M4, "Super"),
        ] {
            set(&c, Group::M1, mask);
            let result = p.paste(Keys::CtrlV);
            set(&c, Group::M1, ModMask::default());
            assert!(result.unwrap_err().to_string().contains(name));
        }
        for mask in [ModMask::LOCK, ModMask::M2, ModMask::CONTROL] {
            set(&c, Group::M1, mask);
            p.paste(Keys::CtrlV).unwrap();
        }
        set(&c, Group::M1, ModMask::SHIFT);
        p.paste(Keys::CtrlShiftV).unwrap();
        set(&c, Group::M1, ModMask::default());
    }

    fn layout(v: &str) {
        let map = r#"xkb_keymap {
            xkb_keycodes { include "evdev+aliases(qwerty)" };
            xkb_types { include "complete"
                type "INVERTED" { modifiers=Shift; map[None]=Level2; map[Shift]=Level1; level_name[Level1]="Shift"; level_name[Level2]="None"; };
            };
            xkb_compatibility { include "complete" };
            xkb_symbols { include "pc+us+inet(evdev)" name[Group2]="Two"; name[Group3]="Three";
                replace key <AB04> { V_SYMBOLS };
                replace key <FK10> { [ F10 ], actions[Group1]=[LatchMods(modifiers=Mod1)] };
                replace key <AC01> { [a,A], [b,B], [c,C] };
            };
            xkb_geometry { include "pc(pc105)" };
        };"#
        .replace("V_SYMBOLS", v);
        let mut child = Command::new("xkbcomp")
            .args(["-w", "0", "-", &env::var("DISPLAY").unwrap()])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(map.as_bytes())
            .unwrap();
        assert!(child.wait().unwrap().success());
    }

    #[test]
    fn latched_alt() {
        let Some((p, c)) = session() else { return };
        layout("[ v,V ]");
        run("xdotool", &["key", "F10"]);
        let state = c
            .xkb_get_state(ID::USE_CORE_KBD.into())
            .unwrap()
            .reply()
            .unwrap();
        assert!(state.latched_mods.contains(ModMask::M1));
        let result = p.paste(Keys::CtrlV);
        set(&c, Group::M1, ModMask::default());
        assert!(result.unwrap_err().to_string().contains("Alt"));
        p.paste(Keys::CtrlV).unwrap();
    }

    #[test]
    fn effective_group() {
        let Some((p, c)) = session() else { return };
        for action in ["groupsWrap", "groupsClamp", "groupsRedirect=Group2"] {
            layout(&format!("{action}, [ v,V ], [ x,X ]"));
            set(&c, Group::M3, ModMask::default());
            let result = p.paste(Keys::CtrlV);
            if action == "groupsWrap" {
                result.unwrap();
            } else {
                assert!(result
                    .unwrap_err()
                    .to_string()
                    .contains("no key producing 'v'"));
            }
        }
    }

    #[test]
    fn effective_level() {
        let Some((p, _c)) = session() else { return };
        layout(r#"type="INVERTED", [ v, x ]"#);
        assert!(p
            .paste(Keys::CtrlV)
            .unwrap_err()
            .to_string()
            .contains("no key producing 'v'"));
        layout(r#"type="INVERTED", [ x, v ]"#);
        p.paste(Keys::CtrlV).unwrap();
    }
    #[test]
    fn released_alt_stays_up() {
        let Some((p, c)) = session() else { return };
        run("xdotool", &["keydown", "Alt_L"]);
        p.paste(Keys::CtrlV).unwrap();
        drop(p);
        let state = c
            .xkb_get_state(ID::USE_CORE_KBD.into())
            .unwrap()
            .reply()
            .unwrap();
        run("xdotool", &["keyup", "Alt_L"]);
        assert!(!state.mods.contains(ModMask::M1));
    }
}

#[path = "support/portal.rs"]
mod portal;
