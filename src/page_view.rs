//! Widget che disegna una pagina con selezione e risultati di ricerca sopra.
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, gsk};
use mupdf::{Quad, Rect};
use std::cell::{Cell, RefCell};

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct PageView {
        /// Dimensioni della pagina in punti e pixel per punto.
        pub size: Cell<(f32, f32)>,
        pub scale: Cell<f32>,
        pub texture: RefCell<Option<gdk::Texture>>,
        /// Scala e versione della texture mostrata o in arrivo.
        pub wanted: Cell<Option<(f32, u64)>>,
        pub selection: RefCell<Vec<Quad>>,
        pub hits: RefCell<Vec<Quad>>,
        pub current: RefCell<Vec<Quad>>,
        /// Riquadri del link sotto il mouse.
        pub link: RefCell<Vec<Rect>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PageView {
        const NAME: &'static str = "FoglioPageView";
        type Type = super::PageView;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("pageview");
            klass.set_accessible_role(gtk::AccessibleRole::Img);
        }
    }

    impl ObjectImpl for PageView {
        fn dispose(&self) {
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for PageView {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let (w, h) = self.obj().pixels();
            let v = if orientation == gtk::Orientation::Horizontal { w } else { h };
            (v, v, -1, -1)
        }

        fn size_allocate(&self, _w: i32, _h: i32, _baseline: i32) {
            let mut child = self.obj().first_child();
            while let Some(c) = child {
                if let Some(p) = c.downcast_ref::<gtk::Popover>() {
                    p.present();
                }
                child = c.next_sibling();
            }
        }

        fn snapshot(&self, s: &gtk::Snapshot) {
            let obj = self.obj();
            let full = graphene::Rect::new(0.0, 0.0, obj.width() as f32, obj.height() as f32);
            match &*self.texture.borrow() {
                Some(t) => s.append_texture(t, &full),
                None => s.append_color(&gdk::RGBA::WHITE, &full),
            }
            let k = self.scale.get();
            let paint = |quads: &[Quad], rgba: gdk::RGBA| {
                for q in quads {
                    let (x0, x1) = (q.ul.x.min(q.ll.x), q.ur.x.max(q.lr.x));
                    let (y0, y1) = (q.ul.y.min(q.ur.y), q.ll.y.max(q.lr.y));
                    s.append_color(&rgba, &graphene::Rect::new(x0 * k, y0 * k, (x1 - x0) * k, (y1 - y0) * k));
                }
            };
            paint(&self.hits.borrow(), gdk::RGBA::new(1.0, 0.8, 0.0, 0.35));
            paint(&self.current.borrow(), gdk::RGBA::new(1.0, 0.45, 0.0, 0.35));
            paint(&self.selection.borrow(), gdk::RGBA::new(0.2, 0.5, 1.0, 0.3));
            for r in self.link.borrow().iter() {
                let area = graphene::Rect::new(r.x0 * k, r.y0 * k, (r.x1 - r.x0) * k, (r.y1 - r.y0) * k);
                s.push_rounded_clip(&gsk::RoundedRect::from_rect(area.inset_r(-3.0, -1.0), 4.0));
                s.append_color(&obj.color().with_alpha(0.35), &area.inset_r(-3.0, -1.0));
                s.pop();
            }
        }
    }
}

glib::wrapper! {
    pub struct PageView(ObjectSubclass<imp::PageView>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl PageView {
    pub fn new(number: usize, size: (f32, f32), scale: f32) -> Self {
        let v: Self = glib::Object::new();
        v.imp().size.set(size);
        v.imp().scale.set(scale);
        v.set_halign(gtk::Align::Center);
        v.update_property(&[gtk::accessible::Property::Label(&format!("Pagina {number}"))]);
        v
    }

    pub fn page_size(&self) -> (f32, f32) {
        self.imp().size.get()
    }

    pub fn set_page_size(&self, size: (f32, f32)) {
        self.imp().size.set(size);
        self.queue_resize();
    }

    pub fn scale(&self) -> f32 {
        self.imp().scale.get()
    }

    pub fn set_scale(&self, scale: f32) {
        self.imp().scale.set(scale);
        self.queue_resize();
    }

    pub fn pixels(&self) -> (i32, i32) {
        let ((w, h), k) = (self.page_size(), self.scale());
        ((w * k).round() as i32, (h * k).round() as i32)
    }

    /// Vero se serve disegnare questa versione; da qui in poi la considera richiesta.
    pub fn request(&self, key: (f32, u64)) -> bool {
        self.imp().wanted.replace(Some(key)) != Some(key)
    }

    pub fn set_texture(&self, key: (f32, u64), texture: &gdk::Texture) {
        if self.imp().wanted.get() == Some(key) {
            self.imp().texture.replace(Some(texture.clone()));
            self.queue_draw();
        }
    }

    pub fn drop_texture(&self) {
        self.imp().wanted.set(None);
        self.imp().texture.replace(None);
    }

    pub fn set_selection(&self, quads: Vec<Quad>) {
        self.imp().selection.replace(quads);
        self.queue_draw();
    }

    pub fn set_link(&self, rects: Vec<Rect>) {
        if *self.imp().link.borrow() != rects {
            self.imp().link.replace(rects);
            self.queue_draw();
        }
    }

    pub fn set_hits(&self, hits: Vec<Quad>, current: Vec<Quad>) {
        self.imp().hits.replace(hits);
        self.imp().current.replace(current);
        self.queue_draw();
    }
}
