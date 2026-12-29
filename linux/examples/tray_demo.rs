//! Run on a desktop with a tray host using cargo run -p clippy --example tray_demo.
use clippy::tray::{Tray, TrayAction};
use gtk::glib;

fn main() -> clippy_core::Result<()> {
    glib::MainContext::default().block_on(async {
        let (tx, rx) = async_channel::unbounded();
        let tray = Tray::new(move |action| {
            let _ = tx.try_send(action);
        })?;
        while let Ok(action) = rx.recv().await {
            println!("{action:?}");
            match action {
                TrayAction::PauseChanged(paused) => tray.set_paused(paused),
                TrayAction::Quit => break,
                _ => {}
            }
        }
        Ok(())
    })
}
