//! A StatusNotifierItem and its static D-Bus menu, served on the GTK main context.
use clippy_core::Result;
use gtk::{
    gdk_pixbuf::{InterpType, Pixbuf},
    gio,
    glib::{self, prelude::*, variant::ObjectPath, Variant},
};
use std::{cell::Cell, collections::HashMap, fs, path::PathBuf, rc::Rc, time::Duration};

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const ITEM: &str = "org.kde.StatusNotifierItem";
const MENU: &str = "com.canonical.dbusmenu";
const MENU_PATH: &str = "/Menu";
const TITLE: &str = "Clippy";
const LABELS: [&str; 4] = ["Open Clippy", "Pause recording", "Preferences", "Quit"];
const OPEN: i32 = 1;
const PAUSE: i32 = 2;
const ICON: &[u8] = include_bytes!("../../assets/clippy-tray.png");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayAction {
    Toggle,
    PauseChanged(bool),
    Preferences,
    Quit,
}

pub struct Tray {
    bus: gio::DBusConnection,
    watch: Option<gio::WatcherId>,
    registration: Rc<Cell<Option<glib::JoinHandle<()>>>>,
    _click: Rc<dyn Fn(i32)>,
    _theme: Option<Theme>,
    paused: Rc<Cell<bool>>,
}

impl Tray {
    /// Export the item now, registering whenever a watcher appears. Keep this
    /// handle alive on the main thread for as long as the icon should be shown.
    pub fn new(on_action: impl Fn(TrayAction) + 'static) -> Result<Self> {
        // A private connection gives the item its own lifetime. Closing it
        // removes the icon even while GApplication still owns its bus name.
        let address =
            gio::dbus_address_get_for_bus_sync(gio::BusType::Session, gio::Cancellable::NONE)?;
        let bus = gio::DBusConnection::for_address_sync(
            &address,
            gio::DBusConnectionFlags::AUTHENTICATION_CLIENT
                | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION,
            None,
            gio::Cancellable::NONE,
        )?;
        let name = bus.unique_name().ok_or("No D-Bus unique name")?;
        let info = gio::DBusNodeInfo::for_xml(include_str!("interfaces.xml"))?;
        let paused = Rc::new(Cell::new(false));
        let current = paused.clone();
        let click: Rc<dyn Fn(i32)> = Rc::new(move |id| {
            on_action(match id {
                OPEN => TrayAction::Toggle,
                PAUSE => TrayAction::PauseChanged(!current.get()),
                3 => TrayAction::Preferences,
                4 => TrayAction::Quit,
                _ => unreachable!(),
            });
        });
        // Flush the reply before a click can quit the process. The previous
        // click in a group may have dropped the tray and its callback.
        let weak = Rc::downgrade(&click);
        let dispatch = move |bus: gio::DBusConnection, ids: Vec<i32>| {
            let weak = weak.clone();
            bus.flush(gio::Cancellable::NONE, move |_| {
                for id in ids {
                    let Some(click) = weak.upgrade() else { break };
                    click(id);
                }
            });
        };
        let activate = dispatch.clone();
        let pixmaps = icon_pixmaps()?;
        let theme = Theme::create();
        let path = theme
            .as_ref()
            .and_then(|t| t.0.to_str())
            .unwrap_or_default()
            .to_owned();
        bus.register_object(
            "/StatusNotifierItem",
            &info.lookup_interface(ITEM).expect("item XML"),
        )
        .property(move |_, _, _, _, key| item_property(key, &pixmaps, &path))
        .method_call(move |bus, _, _, _, method, _, reply| {
            reply.return_value(None);
            // ponytail: Hosts without dbusmenu get the popup. Draw an application
            // menu instead if Pause is needed there.
            match method {
                "Activate" | "SecondaryActivate" | "ContextMenu" => activate(bus, vec![OPEN]),
                "Scroll" => {}
                _ => unreachable!(),
            }
        })
        .build()?;

        let state = paused.clone();
        bus.register_object(MENU_PATH, &info.lookup_interface(MENU).expect("menu XML"))
            .property(|_, _, _, _, key| match key {
                "Version" => 3u32.to_variant(),
                "TextDirection" => "ltr".to_variant(),
                "Status" => "normal".to_variant(),
                "IconThemePath" => Vec::<String>::new().to_variant(),
                _ => unreachable!(),
            })
            .method_call(move |bus, _, _, _, method, args, reply| {
                let mut clicks = Vec::new();
                let result = menu_call(method, args, &state, &mut clicks);
                reply.return_value(Some(&result));
                if !clicks.is_empty() {
                    dispatch(bus, clicks);
                }
            })
            .build()?;

        let registration = Rc::new(Cell::new(None));
        let started = registration.clone();
        let lost = registration.clone();
        let watch = gio::bus_watch_name_on_connection(
            &bus,
            WATCHER,
            gio::BusNameWatcherFlags::NONE,
            move |bus, _, owner| {
                let owner = owner.to_owned();
                let args = (name.as_str(),).to_variant();
                started.set(Some(glib::spawn_future_local(async move {
                    // The watcher may own its name before exporting its object.
                    for delay in [0, 350, 1000] {
                        if delay != 0 {
                            glib::timeout_future(Duration::from_millis(delay)).await;
                        }
                        let result = bus
                            .call_future(
                                Some(&owner),
                                "/StatusNotifierWatcher",
                                WATCHER,
                                "RegisterStatusNotifierItem",
                                Some(&args),
                                None,
                                gio::DBusCallFlags::NO_AUTO_START,
                                1000,
                            )
                            .await;
                        if result.is_ok() {
                            break;
                        }
                    }
                })));
            },
            move |_, _| {
                if let Some(task) = lost.take() {
                    task.abort();
                }
            },
        );
        Ok(Self {
            bus,
            watch: Some(watch),
            registration,
            _click: click,
            _theme: theme,
            paused,
        })
    }

    /// The app owns the state. A menu click requests a change and the app
    /// confirms the new value here, including changes made outside the menu.
    pub fn set_paused(&self, paused: bool) {
        if self.paused.replace(paused) == paused {
            return;
        }
        let update = HashMap::from([("toggle-state", i32::from(paused).to_variant())]);
        let removed = Vec::<(i32, Vec<String>)>::new();
        let _ = self.bus.emit_signal(
            None,
            MENU_PATH,
            MENU,
            "ItemsPropertiesUpdated",
            Some(&(vec![(PAUSE, update)], removed).to_variant()),
        );
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        if let Some(watch) = self.watch.take() {
            gio::bus_unwatch_name(watch);
        }
        if let Some(task) = self.registration.take() {
            task.abort();
        }
        self.bus.close(gio::Cancellable::NONE, |_| {});
    }
}

type Properties = HashMap<&'static str, Variant>;

fn properties(id: i32, paused: bool, keys: &[String]) -> Properties {
    let mut props = Properties::new();
    if id == 0 {
        props.insert("children-display", "submenu".to_variant());
    } else if let Some(label) = LABELS.get(id as usize - 1) {
        props.insert("label", label.to_variant());
        props.insert("type", "standard".to_variant());
        props.insert("enabled", true.to_variant());
        props.insert("visible", true.to_variant());
        if id == PAUSE {
            props.insert("toggle-type", "checkmark".to_variant());
            props.insert("toggle-state", i32::from(paused).to_variant());
        }
    }
    if !keys.is_empty() {
        props.retain(|name, _| keys.iter().any(|key| key == name));
    }
    props
}

fn menu_call(method: &str, args: Variant, paused: &Cell<bool>, clicks: &mut Vec<i32>) -> Variant {
    let ids = 1..=LABELS.len() as i32;
    // ponytail: Defer full unknown-ID reporting for both grouped methods,
    // GetProperty and a limit on group size for this static menu.
    let mut event = |args: &Variant| {
        let id = args.child_get::<i32>(0);
        if args.child_value(1).str() == Some("clicked") {
            if !(1..=LABELS.len() as i32).contains(&id) {
                return Some(id);
            }
            clicks.push(id);
        }
        None
    };
    match method {
        "GetLayout" => {
            let parent = args.child_get::<i32>(0);
            let keys = args.child_get::<Vec<String>>(2);
            let props = |id| properties(id, paused.get(), &keys);
            let mut children = Vec::new();
            if parent == 0 && args.child_get::<i32>(1) != 0 {
                for id in ids {
                    children.push((id, props(id), Vec::<Variant>::new()).to_variant());
                }
            }
            (1u32, (parent, props(parent), children)).to_variant()
        }
        "GetGroupProperties" => {
            let selected = args.child_get::<Vec<i32>>(0);
            let keys = args.child_get::<Vec<String>>(1);
            let items: Vec<_> = (0..=LABELS.len() as i32)
                .filter(|id| selected.is_empty() || selected.contains(id))
                .map(|id| (id, properties(id, paused.get(), &keys)))
                .collect();
            (items,).to_variant()
        }
        "Event" => {
            event(&args);
            ().to_variant()
        }
        "EventGroup" => {
            let errors: Vec<_> = args
                .child_value(0)
                .iter()
                .filter_map(|args| event(&args))
                .collect();
            (errors,).to_variant()
        }
        "AboutToShow" => (false,).to_variant(),
        "AboutToShowGroup" => (Vec::<i32>::new(), Vec::<i32>::new()).to_variant(),
        _ => unreachable!(),
    }
}

fn icon_pixmaps() -> Result<Variant> {
    let source = Pixbuf::from_read(ICON)?;
    let mut images = Vec::new();
    for size in [16, 22, 24, 32, 48, 64] {
        let image = source
            .scale_simple(size, size, InterpType::Bilinear)
            .ok_or("Cannot scale tray icon")?;
        // The embedded PNG is RGBA, so each row is already 4-byte aligned.
        // StatusNotifierItem expects ARGB32 in network byte order.
        let mut bytes = image.read_pixel_bytes().to_vec();
        for pixel in bytes.as_chunks_mut::<4>().0 {
            pixel.rotate_right(1);
        }
        images.push(Variant::tuple_from_iter([
            size.to_variant(),
            size.to_variant(),
            Variant::array_from_fixed_array(&bytes),
        ]));
    }

    Ok(Variant::array_from_iter_with_type(
        images[0].type_(),
        images.iter(),
    ))
}

// Some panels prefer a named icon. Only advertise it if the runtime directory
// is usable. The embedded pixmaps work independently.
struct Theme(PathBuf);

impl Theme {
    fn create() -> Option<Self> {
        let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?)
            .join(format!("clippy-tray-{}", std::process::id()));
        if !dir.is_absolute() {
            return None;
        }
        fs::create_dir(&dir).ok()?;
        let theme = Self(dir);
        fs::write(theme.0.join("clippy-tray.png"), ICON).ok()?;
        Some(theme)
    }
}

impl Drop for Theme {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.join("clippy-tray.png"));
        let _ = fs::remove_dir(&self.0);
    }
}

fn item_property(key: &str, pixmaps: &Variant, path: &str) -> Variant {
    match key {
        "Category" => "ApplicationStatus".to_variant(),
        "Id" => "clippy".to_variant(),
        "Title" | "IconAccessibleDesc" => TITLE.to_variant(),
        "Status" => "Active".to_variant(),
        "WindowId" => 0i32.to_variant(),
        "IconName" if path.is_empty() => "".to_variant(),
        "IconName" => "clippy-tray".to_variant(),
        "IconThemePath" => path.to_variant(),
        "IconPixmap" => pixmaps.clone(),
        "AttentionIconName" | "OverlayIconName" => "".to_variant(),
        "AttentionIconPixmap" | "OverlayIconPixmap" => {
            Vec::<(i32, i32, Vec<u8>)>::new().to_variant()
        }
        "ToolTip" => ("", Vec::<(i32, i32, Vec<u8>)>::new(), TITLE, "").to_variant(),
        "ItemIsMenu" => false.to_variant(),
        "Menu" => ObjectPath::try_from(MENU_PATH)
            .expect("menu path")
            .to_variant(),
        _ => unreachable!(),
    }
}
