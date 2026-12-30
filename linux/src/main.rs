mod app;
mod ocr;

use app::App;
use gtk::{gio, glib, prelude::*};
use rustix::process::Signal;
use std::{cell::OnceCell, rc::Rc};

const HELP: &str = "Usage: clippy [--background|toggle|quit]

  clippy               Show history and start recording if needed
  clippy --background  Start hidden if not already running
  clippy toggle        Show or hide history (bind this command to a shortcut)
  clippy quit          Stop recording and exit
  -h, --help           Show this help
  -V, --version        Print the version";

fn main() -> glib::ExitCode {
    let args: Vec<_> = std::env::args_os()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    match &args[1..] {
        [arg] if arg == "--help" || arg == "-h" => println!("{HELP}"),
        [arg] if arg == "--version" || arg == "-V" => {
            println!("Clippy {}", env!("CARGO_PKG_VERSION"))
        }
        [] => return run(&args),
        [arg] if matches!(arg.as_str(), "--background" | "toggle" | "quit") => return run(&args),
        _ => {
            eprintln!("{HELP}");
            return glib::ExitCode::FAILURE;
        }
    }
    glib::ExitCode::SUCCESS
}

fn run(args: &[String]) -> glib::ExitCode {
    let application = gtk::Application::new(
        Some("io.github.wannabeepolymath.Clippy"),
        gio::ApplicationFlags::HANDLES_COMMAND_LINE,
    );
    let resident = Rc::new(OnceCell::new());
    let state = resident.clone();
    let handler = application.connect_command_line(move |application, command| {
        let args = command.arguments();
        let action = args.get(1).and_then(|s| s.to_str());
        if action == Some("quit") {
            application.quit();
            if !command.is_remote() {
                eprintln!("Clippy: no resident reached over D-Bus");
                return glib::ExitCode::FAILURE;
            }
            return glib::ExitCode::SUCCESS;
        }
        match resident.get_or_init(|| App::start(application)) {
            Ok(app) => {
                if action != Some("--background") {
                    app.show(action == Some("toggle"));
                }
            }
            Err(e) => {
                eprintln!("Clippy: failed to start: {e}");
                if action.is_none() && !command.is_remote() && e.is::<app::ClipboardUnavailable>() {
                    clipboard_error(application);
                }
                return glib::ExitCode::FAILURE;
            }
        }
        glib::ExitCode::SUCCESS
    });
    application.connect_startup(|_| install_shutdown_signals());
    let status = application.run_with_args(args);
    // Release the history and clipboard even if GTK still holds the window.
    application.disconnect(handler);
    match state.get() {
        Some(Err(_)) => glib::ExitCode::FAILURE,
        Some(Ok(app)) if app.disconnected.get() => glib::ExitCode::FAILURE,
        _ => status,
    }
}

fn clipboard_error(application: &gtk::Application) {
    let Some(display) = gtk::gdk::Display::default() else {
        return;
    };
    let detail = if display.backend().is_wayland() {
        "Clippy cannot read the clipboard in this Wayland session. Enable XWayland or use a compositor that supports data-control."
    } else {
        "Clippy cannot read the clipboard in this X11 session. Use an X server with the XFixes extension enabled."
    };
    let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
    content.set_margin_top(18);
    content.set_margin_bottom(18);
    content.set_margin_start(18);
    content.set_margin_end(18);
    let label = gtk::Label::new(Some(detail));
    label.set_max_width_chars(42);
    label.set_wrap(true);
    content.append(&label);
    let close = gtk::Button::with_label("Close");
    close.set_halign(gtk::Align::End);
    close.set_action_name(Some("app.close"));
    content.append(&close);
    let window = gtk::ApplicationWindow::builder()
        .application(application)
        .title("Clippy cannot start")
        .icon_name("io.github.wannabeepolymath.Clippy")
        .resizable(false)
        .child(&content)
        .build();
    let action = gio::SimpleAction::new("close", None);
    action.connect_activate(glib::clone!(
        #[weak]
        window,
        move |_, _| window.close()
    ));
    application.add_action(&action);
    application.set_accels_for_action("app.close", &["Escape"]);
    window.present();
}

// gtk-rs 0.11 does not re-export GLib's Unix signal sources.
fn install_shutdown_signals() {
    unsafe extern "C" {
        fn g_unix_signal_add(
            signal: i32,
            callback: glib::ffi::GSourceFunc,
            data: glib::ffi::gpointer,
        ) -> u32;
    }

    unsafe extern "C" fn quit(_: glib::ffi::gpointer) -> glib::ffi::gboolean {
        if let Some(app) = gio::Application::default() {
            app.quit();
        }
        glib::ffi::G_SOURCE_REMOVE
    }

    for signal in [Signal::TERM, Signal::INT] {
        // SAFETY: GLib dispatches this static callback on the default main
        // context, outside the signal handler. It takes no user data.
        unsafe { g_unix_signal_add(signal.as_raw(), Some(quit), std::ptr::null_mut()) };
    }
}

#[cfg(test)]
#[path = "../tests/support/startup.rs"]
mod startup;
