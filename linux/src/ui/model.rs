//! Back the GTK list with the supplied Vec. Avoid allocating one GObject
//! per clip on every keystroke. GListModel requires stable identity as long
//! as anyone holds an item, including during unbind after a search.
use super::Row;
use gtk::{gio, glib, prelude::*, subclass::prelude::*};
use std::{cell::RefCell, collections::HashMap};

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Rows {
        pub(super) rows: RefCell<Vec<Row>>,
        pub(super) objects: RefCell<HashMap<u32, glib::WeakRef<glib::Object>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Rows {
        const NAME: &'static str = "ClippyPopupRows";
        type Type = super::Rows;
        type Interfaces = (gio::ListModel,);
    }

    impl ObjectImpl for Rows {}

    impl ListModelImpl for Rows {
        fn item_type(&self) -> glib::Type {
            glib::BoxedAnyObject::static_type()
        }

        fn n_items(&self) -> u32 {
            self.rows.borrow().len() as u32
        }

        fn item(&self, position: u32) -> Option<glib::Object> {
            let rows = self.rows.borrow();
            let row = rows.get(position as usize)?;
            let mut objects = self.objects.borrow_mut();
            let slot = objects.entry(position).or_default();
            Some(slot.upgrade().unwrap_or_else(|| {
                let object = glib::BoxedAnyObject::new(row.clone()).upcast();
                slot.set(Some(&object));
                object
            }))
        }
    }
}

glib::wrapper! {
    pub struct Rows(ObjectSubclass<imp::Rows>) @implements gio::ListModel;
}

impl Rows {
    pub(super) fn replace(&self, rows: Vec<Row>) {
        let count = rows.len() as u32;
        let old = self.imp().rows.replace(rows);
        self.imp().objects.borrow_mut().clear();
        self.items_changed(0, old.len() as u32, count);
    }

    pub(super) fn id(&self, position: u32) -> Option<i64> {
        self.imp()
            .rows
            .borrow()
            .get(position as usize)
            .map(|row| row.id)
    }

    pub(super) fn find_pin(&self, key: &str) -> Option<u32> {
        self.imp()
            .rows
            .borrow()
            .iter()
            .position(|row| {
                row.pin
                    .as_ref()
                    .is_some_and(|pin| pin.to_lowercase() == key)
            })
            .map(|pos| pos as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_materializes_requested_items_and_retains_old_bindings() {
        let model = glib::Object::new::<Rows>();
        let sample = |id| Row {
            id,
            title: format!("clip {id}"),
            pin: None,
            ranges: vec![],
            has_image: false,
            has_recognized_text: false,
        };
        model.replace((0..10_000).map(sample).collect());
        let first = model.item(0).expect("first item");
        assert_eq!(Some(&first), model.item(0).as_ref());
        assert_eq!(model.imp().objects.borrow().len(), 1);
        assert_eq!(model.id(9999), Some(9999));
        assert_eq!(model.item(10_000), None);
        model.replace(vec![sample(23)]);
        assert_eq!(model.id(0), Some(23));
        assert_ne!(model.item(0), Some(first.clone()));
        assert_eq!(
            first
                .downcast_ref::<glib::BoxedAnyObject>()
                .expect("old item")
                .borrow::<Row>()
                .id,
            0
        );
    }
}
