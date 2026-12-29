mod app;

use app::App;
use gtk::{gio, glib, prelude::*};
use rustix::process::Signal;
use std::{cell::OnceCell, rc::Rc};

const HELP: &str = "Usage: clippy [toggle|quit]

  clippy          Start recording, or show history if already running
  clippy toggle   Show or hide history (bind this command to a shortcut)
  clippy quit     Stop recording and exit
  -h, --help      Show this help
  -V, --version   Print the version";

fn main() -> glib::ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [arg] if arg == "--help" || arg == "-h" => println!("{HELP}"),
        [arg] if arg == "--version" || arg == "-V" => {
            println!("Clippy {}", env!("CARGO_PKG_VERSION"))
        }
        [] => return run(),
        [arg] if arg == "toggle" || arg == "quit" => return run(),
        _ => {
            eprintln!("{HELP}");
            return glib::ExitCode::FAILURE;
        }
    }
    glib::ExitCode::SUCCESS
}

fn run() -> glib::ExitCode {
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
                if action == Some("toggle") || command.is_remote() {
                    app.show(action == Some("toggle"));
                }
            }
            Err(e) => {
                eprintln!("Clippy: failed to start: {e}");
                application.quit();
                return glib::ExitCode::FAILURE;
            }
        }
        glib::ExitCode::SUCCESS
    });
    application.connect_startup(|_| install_shutdown_signals());
    let status = application.run();
    // Release the history and clipboard even if GTK still holds the window.
    application.disconnect(handler);
    if matches!(state.get(), Some(Ok(app)) if app.disconnected.get()) {
        return glib::ExitCode::FAILURE;
    }
    status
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
