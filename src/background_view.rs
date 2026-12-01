// loka -- a lock screen and session authenticator written in Rust, GTK4 and
// GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The moving half of a wallpaper: one widget that paints a media paintable,
//! fits it, and blurs it with a GSK node.
//!
//! A CSS `filter: blur()` on a `GtkPicture` is simple, but the blur samples
//! transparent pixels outside the picture and leaves a dark frame at every
//! edge.  Enlarging the picture with negative margins fixes the frame and
//! makes GTK warn about a negative adjusted minimum size.  This widget draws
//! the picture into an oversized snapshot, blurs that render node, and clips
//! the result to its own allocation: no CSS filter and no negative margins.
//!
//! The widget owns no media stream.  It paints whatever `GdkPaintable` it is
//! given, and stays a presentation object: no controls, no focus, no input.

use std::cell::{Cell, RefCell};

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk4 as gtk;

mod imp {
    use super::*;

    pub struct BackgroundView {
        pub paintable: RefCell<Option<gtk::gdk::Paintable>>,
        pub blur: Cell<f64>,
        pub fit: Cell<gtk::ContentFit>,
    }

    impl Default for BackgroundView {
        fn default() -> Self {
            Self {
                paintable: RefCell::new(None),
                blur: Cell::new(0.0),
                fit: Cell::new(gtk::ContentFit::Cover),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for BackgroundView {
        const NAME: &'static str = "LokaBackgroundView";
        type Type = super::BackgroundView;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for BackgroundView {}

    impl WidgetImpl for BackgroundView {
        fn measure(&self, _orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            (0, 0, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let view = self.obj();
            let width = f64::from(view.width());
            let height = f64::from(view.height());

            if width <= 0.0 || height <= 0.0 {
                return;
            }

            let Some(paintable) = self.paintable.borrow().clone() else {
                return;
            };

            let blur = self.blur.get();
            let (image_width, image_height) = image_size(&paintable, width, height);
            let (x, y, draw_width, draw_height) = fit(
                self.fit.get(),
                width + blur * 2.0,
                height + blur * 2.0,
                image_width,
                image_height,
            );
            let child = gtk::Snapshot::new();

            // The snapshot is larger than the widget by BLUR on every side.
            // The blurred edges land outside the clip below.
            child.translate(&gtk::graphene::Point::new(
                (x - blur) as f32,
                (y - blur) as f32,
            ));
            paintable.snapshot(&child, draw_width, draw_height);

            let Some(node) = child.to_node() else {
                return;
            };
            let node: gtk::gsk::RenderNode = if blur > 0.0 {
                gtk::gsk::BlurNode::new(node, blur as f32).upcast()
            } else {
                node
            };

            snapshot.push_clip(&gtk::graphene::Rect::new(
                0.0,
                0.0,
                width as f32,
                height as f32,
            ));
            snapshot.append_node(node);
            snapshot.pop();
        }
    }
}

glib::wrapper! {
    pub struct BackgroundView(ObjectSubclass<imp::BackgroundView>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl BackgroundView {
    /// A non-interactive view of `paintable`, fitted and blurred by `blur`.
    pub fn new(paintable: &gtk::gdk::Paintable, blur: u32, fit: gtk::ContentFit) -> Self {
        let view: Self = glib::Object::builder().build();

        view.add_css_class("loka-lock-video");
        view.set_hexpand(true);
        view.set_vexpand(true);
        view.set_halign(gtk::Align::Fill);
        view.set_valign(gtk::Align::Fill);
        view.set_can_target(false);
        view.set_can_focus(false);
        view.imp().blur.set(f64::from(blur));
        view.imp().fit.set(fit);
        view.set_paintable(paintable);

        view
    }

    /// Paint a new paintable.  Used for the still-image fallback.
    pub fn set_paintable(&self, paintable: &gtk::gdk::Paintable) {
        let weak = self.downgrade();

        paintable.connect_invalidate_contents(move |_| {
            if let Some(view) = weak.upgrade() {
                view.queue_draw();
            }
        });

        let weak = self.downgrade();

        paintable.connect_invalidate_size(move |_| {
            if let Some(view) = weak.upgrade() {
                view.queue_resize();
                view.queue_draw();
            }
        });

        *self.imp().paintable.borrow_mut() = Some(paintable.clone());
        self.queue_draw();
    }

    /// A codec failed.  Draw the still image without a blur, or go away.
    pub fn show_fallback(&self, fallback: Option<&gtk::gdk::Texture>) {
        self.remove_css_class("loka-lock-video");
        self.imp().blur.set(0.0);

        if let Some(fallback) = fallback {
            self.set_paintable(fallback.upcast_ref());
            self.set_visible(true);
        } else {
            self.set_visible(false);
        }
    }
}

/// The paintable's intrinsic size, or the widget's own when it has none yet
/// (a `GtkMediaFile` before it is prepared).
fn image_size(paintable: &gtk::gdk::Paintable, width: f64, height: f64) -> (f64, f64) {
    let image_width = f64::from(paintable.intrinsic_width());
    let image_height = f64::from(paintable.intrinsic_height());

    if image_width > 0.0 && image_height > 0.0 {
        (image_width, image_height)
    } else {
        (width, height)
    }
}

/// Fit an image into a box, with the same meanings as `GtkContentFit`.
fn fit(
    fit: gtk::ContentFit,
    width: f64,
    height: f64,
    image_width: f64,
    image_height: f64,
) -> (f64, f64, f64, f64) {
    match fit {
        gtk::ContentFit::Fill => (0.0, 0.0, width, height),
        gtk::ContentFit::Contain => {
            let scale = (width / image_width).min(height / image_height);
            let draw_width = image_width * scale;
            let draw_height = image_height * scale;

            (
                (width - draw_width) / 2.0,
                (height - draw_height) / 2.0,
                draw_width,
                draw_height,
            )
        }
        gtk::ContentFit::Cover => {
            let scale = (width / image_width).max(height / image_height);
            let draw_width = image_width * scale;
            let draw_height = image_height * scale;

            (
                (width - draw_width) / 2.0,
                (height - draw_height) / 2.0,
                draw_width,
                draw_height,
            )
        }
        gtk::ContentFit::ScaleDown => {
            let scale = (width / image_width).min(height / image_height).min(1.0);
            let draw_width = image_width * scale;
            let draw_height = image_height * scale;

            (
                (width - draw_width) / 2.0,
                (height - draw_height) / 2.0,
                draw_width,
                draw_height,
            )
        }
        _ => (0.0, 0.0, width, height),
    }
}

#[cfg(test)]
mod tests {
    use super::fit;
    use gtk4 as gtk;

    #[test]
    fn cover_and_contain_keep_the_image_aspect() {
        let (x, y, width, height) = fit(gtk::ContentFit::Cover, 100.0, 50.0, 20.0, 20.0);

        assert_eq!((x, y, width, height), (0.0, -25.0, 100.0, 100.0));

        let (x, y, width, height) = fit(gtk::ContentFit::Contain, 100.0, 50.0, 20.0, 20.0);

        assert_eq!((x, y, width, height), (25.0, 0.0, 50.0, 50.0));
    }

    #[test]
    fn scale_down_never_enlarges() {
        let (x, y, width, height) = fit(gtk::ContentFit::ScaleDown, 100.0, 100.0, 20.0, 10.0);

        assert_eq!((x, y, width, height), (40.0, 45.0, 20.0, 10.0));
    }
}
