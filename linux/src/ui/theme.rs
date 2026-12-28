use gtk::{gio, glib, prelude::*};

pub(super) fn install(window: &gtk::ApplicationWindow) {
    let css = gtk::CssProvider::new();
    css.load_from_string(include_str!("../../assets/popup.css"));
    gtk::style_context_add_provider_for_display(
        &gtk::prelude::WidgetExt::display(window),
        &css,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    if std::env::var_os("GTK_THEME").is_some() {
        return;
    }
    // GTK 4.12 has no interface-color-scheme property. Ask the desktop
    // asynchronously and keep the theme's own colors if no portal exists.
    let Some(bus) = window.application().and_then(|app| app.dbus_connection()) else {
        return;
    };
    const NAME: &str = "org.freedesktop.portal.Desktop";
    const PATH: &str = "/org/freedesktop/portal/desktop";
    const SETTINGS: &str = "org.freedesktop.portal.Settings";
    const APPEARANCE: &str = "org.freedesktop.appearance";
    const SCHEME: &str = "color-scheme";
    let settings = window.settings();
    let apply = move |value: glib::Variant| {
        if let Some(scheme) = value.get::<u32>() {
            settings.set_gtk_application_prefer_dark_theme(scheme == 1);
        }
    };
    let changed = apply.clone();
    let subscription = bus.subscribe_to_signal(
        Some(NAME),
        Some(SETTINGS),
        Some("SettingChanged"),
        Some(PATH),
        Some(APPEARANCE),
        gio::DBusSignalFlags::NONE,
        move |signal| {
            if let Some((_, key, value)) =
                signal.parameters.get::<(String, String, glib::Variant)>()
            {
                if key == SCHEME {
                    changed(value);
                }
            }
        },
    );
    bus.call(
        Some(NAME),
        PATH,
        SETTINGS,
        "Read",
        Some(&(APPEARANCE, SCHEME).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        1000,
        gio::Cancellable::NONE,
        move |result| {
            if let Ok(reply) = result {
                if let Some((value,)) = reply.get::<(glib::Variant,)>() {
                    apply(value.as_variant().unwrap_or(value));
                }
            }
        },
    );
    let subscription = std::cell::Cell::new(Some(subscription));
    window.connect_destroy(move |_| {
        if let Some(id) = subscription.take() {
            drop(id);
        }
    });
}
