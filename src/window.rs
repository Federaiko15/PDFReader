use crate::page_view::PageView;
use crate::pdf::{self, Ch, Doc, Markup, OpenError, Res, Section, Target};
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use mupdf::{DisplayList, Quad, Rect};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

const GAP: i32 = 18;
const MARGIN: i32 = 24;
const MIN_SCALE: f32 = 0.25;
const MAX_SCALE: f32 = 8.0;
/// Spazio lasciato sopra il punto a cui si salta.
const TOP: f64 = 12.0;
const THUMB_WIDTH: f32 = 130.0;
/// shortcut: oltre questo numero di pixel la pagina viene ingrandita e non ridisegnata nitida;
/// per zoom estremi servirà disegnarla a riquadri.
const MAX_PIXELS: f32 = 24e6;
const COLORS: [([f32; 3], &str); 4] = [
    ([1.0, 0.84, 0.2], "Giallo"),
    ([0.42, 0.86, 0.45], "Verde"),
    ([0.4, 0.72, 1.0], "Azzurro"),
    ([1.0, 0.42, 0.45], "Rosso"),
];

#[derive(Clone, Copy, PartialEq)]
enum Tool {
    Select,
    Markup(Markup),
    Note,
    Text,
    Edit,
}

const TOOLS: [(Tool, &str, &str); 7] = [
    (Tool::Select, "select", "Seleziona testo"),
    (Tool::Markup(Markup::Highlight), "highlight", "Evidenzia"),
    (Tool::Markup(Markup::Underline), "underline", "Sottolinea"),
    (Tool::Markup(Markup::Strike), "strike", "Barra"),
    (Tool::Note, "note", "Aggiungi una nota"),
    (Tool::Text, "text", "Aggiungi testo"),
    (Tool::Edit, "edit", "Modifica il testo esistente"),
];

struct Selection {
    page: usize,
    anchor: usize,
    from: usize,
    to: usize,
}

#[derive(Default)]
struct Search {
    hits: Vec<(usize, Vec<Quad>)>,
    current: usize,
}

type Links = Rc<Vec<(Rect, Target)>>;

/// Scorrimento animato in corso.
struct Glide {
    target: f64,
    /// Tempo di smorzamento in microsecondi.
    tau: f64,
    tick: gtk::TickCallbackId,
}

/// Smorzamento per rotella e tastiera, per le dita sul touchpad e per l'inerzia dopo averle alzate.
const GLIDE: f64 = 60_000.0;
const TOUCH: f64 = 15_000.0;
/// Come GTK (attrito 4 al secondo), così l'inerzia è quella delle altre app.
const FLING: f64 = 250_000.0;
/// Pixel per unità del touchpad, come GTK.
const TOUCH_FACTOR: f64 = 2.5;

/// Velocità di un nuovo lancio: come in GTK, lanci ripetuti nella stessa direzione si sommano.
fn fling_speed(v: f64, last: f64) -> f64 {
    let ratio = if last == 0.0 { 0.0 } else { v / last };
    if ratio < 0.33 { v } else { v + last * ((ratio - 0.33) / 0.67).min(6.0) }
}

/// Contiene il percorso dell'ultimo PDF aperto, da riaprire al prossimo avvio.
fn last_file_store() -> PathBuf {
    glib::user_data_dir().join("pdfreader/last-file")
}

pub fn last_file() -> Option<PathBuf> {
    let path = std::fs::read(last_file_store()).ok()?;
    Some(std::ffi::OsString::from_vec(path).into())
}

fn remember_file(path: &Path) {
    let store = last_file_store();
    // Un percorso relativo non varrebbe più partendo da un'altra cartella.
    let saved = std::path::absolute(path).and_then(|path| {
        std::fs::create_dir_all(store.parent().unwrap_or(&store))?;
        std::fs::write(&store, path.as_os_str().as_bytes())
    });
    if let Err(e) = saved {
        eprintln!("Ultimo file non ricordato: {e}");
    }
}

/// Attributo di GIO, tenuto fuori dal PDF, con la pagina e l'altezza a cui si era arrivati.
const POSITION: &str = "metadata::pdfreader-position";

fn saved_position(path: &Path) -> Option<(usize, f32)> {
    let info = gio::File::for_path(path)
        .query_info(POSITION, gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE)
        .ok()?;
    parse_position(&info.attribute_string(POSITION)?)
}

fn parse_position(text: &str) -> Option<(usize, f32)> {
    let (page, y) = text.split_once(' ')?;
    Some((page.parse().ok()?, y.parse().ok().filter(|y: &f32| y.is_finite())?))
}

/// Voce dell'indice che si sta leggendo: la prima che inizia nel terzo superiore della vista,
/// altrimenti l'ultima già passata. Tra voci nello stesso punto vale la più interna.
fn section_in_view(tops: impl Iterator<Item = (u32, f64)>, view: f64, height: f64) -> Option<u32> {
    let mut found: Option<(u32, f64)> = None;
    for (i, top) in tops.filter(|t| t.1 <= view + height / 3.0) {
        if found.is_none_or(|(_, t)| t < view || t == top) {
            found = Some((i, top));
        }
    }
    found.map(|f| f.0)
}

pub struct Window {
    win: adw::ApplicationWindow,
    title: adw::WindowTitle,
    toasts: adw::ToastOverlay,
    stack: gtk::Stack,
    split: adw::OverlaySplitView,
    scroller: gtk::ScrolledWindow,
    column: gtk::Box,
    thumbs: gtk::StringList,
    thumb_sel: gtk::SingleSelection,
    thumb_view: gtk::ListView,
    side: adw::ViewStack,
    outline: gtk::TreeListModel,
    outline_sel: gtk::SingleSelection,
    outline_view: gtk::ListView,
    page_label: gtk::Label,
    zoom_label: gtk::Label,
    search_bar: gtk::SearchBar,
    search_entry: gtk::SearchEntry,
    search_label: gtk::Label,
    doc: RefCell<Option<Doc>>,
    pages: RefCell<Vec<PageView>>,
    lists: RefCell<HashMap<usize, Arc<DisplayList>>>,
    chars: RefCell<HashMap<usize, Rc<Vec<Ch>>>>,
    links: RefCell<HashMap<usize, Links>>,
    sections: RefCell<Vec<Section>>,
    /// Posizioni da cui si è saltati seguendo un link o l'indice.
    trail: RefCell<Vec<(usize, f32)>>,
    glide: RefCell<Option<Glide>>,
    /// Velocità e istante dell'ultimo lancio col touchpad.
    fling: Cell<(f64, i64)>,
    selection: RefCell<Option<Selection>>,
    search: RefCell<Search>,
    search_run: Cell<u64>,
    /// Cambia a ogni modifica: scarta i disegni fatti sulla versione precedente.
    version: Cell<u64>,
    tool: Cell<Tool>,
    color: Cell<usize>,
    scale: Cell<f32>,
    /// Segue la larghezza della finestra finché non si sceglie uno zoom a mano.
    fit: Cell<bool>,
    current: Cell<usize>,
    /// Punto da cui riprendere, in attesa che la finestra abbia una larghezza.
    resume: Cell<Option<(usize, f32)>>,
    position_queued: Cell<bool>,
    render_queued: Cell<bool>,
    force_close: Cell<bool>,
}

fn section_items(sections: &[Section]) -> Vec<glib::BoxedAnyObject> {
    sections.iter().cloned().map(glib::BoxedAnyObject::new).collect()
}

fn section_store(sections: &[Section]) -> gio::ListStore {
    let store = gio::ListStore::new::<glib::BoxedAnyObject>();
    store.extend_from_slice(&section_items(sections));
    store
}

fn with_section<T>(row: &gtk::TreeListRow, f: impl FnOnce(&Section) -> T) -> Option<T> {
    let item = row.item().and_downcast::<glib::BoxedAnyObject>()?;
    let section = item.borrow::<Section>();
    Some(f(&section))
}

/// Un clic apre la voce. `single-click-activate` di GTK sposterebbe la selezione al passaggio
/// del mouse, mentre qui indica il punto in cui si sta leggendo.
fn activate_on_click(widget: &impl IsA<gtk::Widget>, item: &gtk::ListItem) {
    let click = gtk::GestureClick::new();
    let item = item.downgrade();
    click.connect_released(move |g, _, _, _| {
        let list = g.widget().and_then(|w| w.ancestor(gtk::ListView::static_type())).and_downcast::<gtk::ListView>();
        if let (Some(list), Some(item)) = (list, item.upgrade()) {
            list.emit_by_name::<()>("activate", &[&item.position()]);
        }
    });
    widget.add_controller(click);
}

fn icon_button(icon: &str, tip: &str, action: &str) -> gtk::Button {
    let b = gtk::Button::builder().icon_name(icon).tooltip_text(tip).action_name(action).build();
    b.update_property(&[gtk::accessible::Property::Label(tip)]);
    b
}

fn texture((w, h, stride, data): (i32, i32, usize, Vec<u8>)) -> gdk::Texture {
    gdk::MemoryTexture::new(w, h, gdk::MemoryFormat::R8g8b8, &glib::Bytes::from_owned(data), stride).upcast()
}

impl Window {
    pub fn new(app: &adw::Application) -> Rc<Self> {
        let title = adw::WindowTitle::new("PDF Reader", "");
        let column = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(GAP)
            .margin_top(MARGIN)
            .margin_bottom(MARGIN + 60)
            .margin_start(MARGIN)
            .margin_end(MARGIN)
            .halign(gtk::Align::Center)
            .build();
        let scroller = gtk::ScrolledWindow::builder().child(&column).vexpand(true).css_classes(["canvas"]).build();

        // Miniature
        let thumbs = gtk::StringList::new(&[]);
        let thumb_sel = gtk::SingleSelection::builder().model(&thumbs).autoselect(false).can_unselect(true).build();
        let factory = gtk::SignalListItemFactory::new();
        let thumb_view = gtk::ListView::builder()
            .model(&thumb_sel)
            .factory(&factory)
            .css_classes(["navigation-sidebar"])
            .build();
        let side_scroll = gtk::ScrolledWindow::builder()
            .child(&thumb_view)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .build();
        let page_bar = gtk::Box::builder().halign(gtk::Align::Center).spacing(4).css_classes(["toolbar"]).build();
        for (icon, tip, action) in [
            ("go-up-symbolic", "Sposta la pagina su", "win.page-up"),
            ("go-down-symbolic", "Sposta la pagina giù", "win.page-down"),
            ("object-rotate-right-symbolic", "Ruota la pagina", "win.page-rotate"),
            ("user-trash-symbolic", "Elimina la pagina", "win.page-delete"),
        ] {
            page_bar.append(&icon_button(icon, tip, action));
        }
        let pages_side = adw::ToolbarView::builder().content(&side_scroll).build();
        pages_side.add_bottom_bar(&page_bar);

        // Indice
        let outline = gtk::TreeListModel::new(gio::ListStore::new::<glib::BoxedAnyObject>(), false, false, |item| {
            let item = item.downcast_ref::<glib::BoxedAnyObject>()?;
            let section = item.borrow::<Section>();
            (!section.children.is_empty()).then(|| section_store(&section.children).upcast())
        });
        let outline_sel =
            gtk::SingleSelection::builder().model(&outline).autoselect(false).can_unselect(true).build();
        let outline_factory = gtk::SignalListItemFactory::new();
        let outline_view = gtk::ListView::builder()
            .model(&outline_sel)
            .factory(&outline_factory)
            .css_classes(["navigation-sidebar"])
            .build();
        let outline_scroll = gtk::ScrolledWindow::builder()
            .child(&outline_view)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .build();
        let no_outline = gtk::Label::builder()
            .label("Questo documento non ha un indice")
            .wrap(true)
            .justify(gtk::Justification::Center)
            .css_classes(["dim-label"])
            .margin_start(18)
            .margin_end(18)
            .build();
        let outline_side = gtk::Stack::new();
        outline_side.add_named(&no_outline, Some("empty"));
        outline_side.add_named(&outline_scroll, Some("list"));
        outline.connect_items_changed(glib::clone!(
            #[weak]
            outline_side,
            move |m, _, _, _| {
                outline_side.set_visible_child_name(if m.n_items() > 0 { "list" } else { "empty" });
            }
        ));

        let side = adw::ViewStack::new();
        side.add_titled(&outline_side, Some("outline"), "Indice");
        side.add_titled(&pages_side, Some("pages"), "Pagine");
        let sidebar = adw::ToolbarView::builder().content(&side).build();
        let switcher = adw::InlineViewSwitcher::builder().stack(&side).build();
        sidebar.add_top_bar(&adw::HeaderBar::builder().title_widget(&switcher).build());

        // Barra strumenti sospesa
        let dock = gtk::Box::builder()
            .spacing(2)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::End)
            .margin_bottom(18)
            .css_classes(["dock"])
            .build();

        let search_entry = gtk::SearchEntry::builder().placeholder_text("Cerca nel documento").width_chars(30).build();
        let search_label = gtk::Label::builder().css_classes(["dim-label", "numeric"]).build();
        let search_box = gtk::Box::builder().spacing(6).build();
        search_box.append(&search_entry);
        search_box.append(&icon_button("go-up-symbolic", "Risultato precedente", "win.find-prev"));
        search_box.append(&icon_button("go-down-symbolic", "Risultato successivo", "win.find-next"));
        search_box.append(&search_label);
        let search_bar = gtk::SearchBar::builder().child(&search_box).build();
        search_bar.connect_entry(&search_entry);

        let page_label = gtk::Label::builder().css_classes(["numeric", "dim-label"]).margin_end(6).build();
        let zoom_label = gtk::Label::builder().css_classes(["numeric"]).width_chars(5).build();

        let header = adw::HeaderBar::builder().title_widget(&title).build();
        header.pack_start(&icon_button("sidebar-show-symbolic", "Indice e pagine", "win.sidebar"));
        header.pack_start(&icon_button("document-open-symbolic", "Apri", "win.open"));
        header.pack_start(&icon_button("edit-undo-symbolic", "Annulla", "win.undo"));
        header.pack_start(&icon_button("edit-redo-symbolic", "Ripeti", "win.redo"));
        let menu = gio::Menu::new();
        menu.append(Some("Salva con nome…"), Some("win.save-as"));
        menu.append(Some("Torna al punto precedente"), Some("win.back"));
        menu.append(Some("Adatta alla larghezza"), Some("win.zoom-fit"));
        menu.append(Some("Informazioni su PDF Reader"), Some("win.about"));
        header.pack_end(
            &gtk::MenuButton::builder().icon_name("open-menu-symbolic").tooltip_text("Menu").menu_model(&menu).build(),
        );
        header.pack_end(&icon_button("document-save-symbolic", "Salva", "win.save"));
        header.pack_end(&icon_button("edit-find-symbolic", "Cerca", "win.find"));
        header.pack_end(&icon_button("zoom-in-symbolic", "Ingrandisci", "win.zoom-in"));
        header.pack_end(&zoom_label);
        header.pack_end(&icon_button("zoom-out-symbolic", "Riduci", "win.zoom-out"));
        header.pack_end(&page_label);

        let open = gtk::Button::builder()
            .label("Apri un PDF")
            .action_name("win.open")
            .halign(gtk::Align::Center)
            .css_classes(["pill", "suggested-action"])
            .build();
        let empty = adw::StatusPage::builder()
            .icon_name("io.github.federaiko15.PDFReader")
            .title("Nessun documento")
            .description("Apri un PDF oppure trascinalo qui")
            .child(&open)
            .build();

        let overlay = gtk::Overlay::builder().child(&scroller).build();
        overlay.add_overlay(&dock);
        let stack = gtk::Stack::builder().transition_type(gtk::StackTransitionType::Crossfade).build();
        stack.add_named(&empty, Some("empty"));
        stack.add_named(&overlay, Some("doc"));
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&stack));
        let content = adw::ToolbarView::builder().content(&toasts).build();
        content.add_top_bar(&header);
        content.add_top_bar(&search_bar);
        let split = adw::OverlaySplitView::builder()
            .sidebar(&sidebar)
            .content(&content)
            .show_sidebar(false)
            .min_sidebar_width(230.0)
            .max_sidebar_width(330.0)
            .build();
        let win = adw::ApplicationWindow::builder()
            .application(app)
            .title("PDF Reader")
            .default_width(1100)
            .default_height(860)
            .width_request(360)
            .height_request(300)
            .content(&split)
            .build();
        let narrow = adw::Breakpoint::new(adw::BreakpointCondition::parse("max-width: 760sp").expect("condizione valida"));
        narrow.add_setter(&split, "collapsed", Some(&true.to_value()));
        narrow.add_setter(&page_label, "visible", Some(&false.to_value()));
        narrow.add_setter(&zoom_label, "visible", Some(&false.to_value()));
        win.add_breakpoint(narrow);

        let this = Rc::new(Self {
            win,
            title,
            toasts,
            stack,
            split,
            scroller,
            column,
            thumbs,
            thumb_sel,
            thumb_view,
            side,
            outline,
            outline_sel,
            outline_view,
            page_label,
            zoom_label,
            search_bar,
            search_entry,
            search_label,
            doc: RefCell::default(),
            pages: RefCell::default(),
            lists: RefCell::default(),
            chars: RefCell::default(),
            links: RefCell::default(),
            sections: RefCell::default(),
            trail: RefCell::default(),
            glide: RefCell::default(),
            fling: Cell::default(),
            selection: RefCell::default(),
            search: RefCell::default(),
            search_run: Cell::new(0),
            version: Cell::new(0),
            tool: Cell::new(Tool::Select),
            color: Cell::new(0),
            scale: Cell::new(1.4),
            fit: Cell::new(true),
            current: Cell::new(0),
            resume: Cell::new(None),
            position_queued: Cell::new(false),
            render_queued: Cell::new(false),
            force_close: Cell::new(false),
        });
        this.setup_dock(&dock);
        this.setup_actions();
        this.setup_thumbs(&factory);
        this.setup_outline(&outline_factory);
        this.setup_keys();
        this.setup_events();
        this.refresh();
        this
    }

    pub fn present(&self) {
        self.win.present();
    }

    // ---- costruzione ------------------------------------------------------

    fn setup_dock(self: &Rc<Self>, dock: &gtk::Box) {
        let mut group: Option<gtk::ToggleButton> = None;
        for (tool, icon, tip) in TOOLS {
            let b = gtk::ToggleButton::builder()
                .icon_name(format!("pdfreader-{icon}-symbolic"))
                .tooltip_text(tip)
                .css_classes(["flat"])
                .active(tool == Tool::Select)
                .build();
            b.update_property(&[gtk::accessible::Property::Label(tip)]);
            b.set_group(group.as_ref());
            let this = Rc::downgrade(self);
            b.connect_toggled(move |b| {
                if let Some(this) = this.upgrade().filter(|_| b.is_active()) {
                    this.set_tool(tool);
                }
            });
            dock.append(&b);
            group.get_or_insert(b);
        }
        dock.append(&gtk::Separator::builder().margin_top(8).margin_bottom(8).margin_start(6).margin_end(6).build());
        let mut group: Option<gtk::ToggleButton> = None;
        for (n, (_, name)) in COLORS.iter().enumerate() {
            let class = format!("swatch-{n}");
            let b = gtk::ToggleButton::builder()
                .tooltip_text(*name)
                .valign(gtk::Align::Center)
                .css_classes(["swatch", &class])
                .active(n == 0)
                .build();
            b.update_property(&[gtk::accessible::Property::Label(name)]);
            b.set_group(group.as_ref());
            let this = Rc::downgrade(self);
            b.connect_toggled(move |b| {
                if let Some(this) = this.upgrade().filter(|_| b.is_active()) {
                    this.color.set(n);
                }
            });
            dock.append(&b);
            group.get_or_insert(b);
        }
    }

    fn action(self: &Rc<Self>, name: &str, f: impl Fn(&Rc<Self>) + 'static) {
        let action = gio::SimpleAction::new(name, None);
        let this = Rc::downgrade(self);
        action.connect_activate(move |_, _| {
            if let Some(this) = this.upgrade() {
                f(&this);
            }
        });
        self.win.add_action(&action);
    }

    fn setup_actions(self: &Rc<Self>) {
        self.action("open", |t| {
            let t = t.clone();
            glib::spawn_future_local(async move {
                if let Ok(file) = t.pdf_dialog("Apri un PDF").open_future(Some(&t.win)).await
                    && let Some(path) = file.path()
                {
                    t.open(path);
                }
            });
        });
        self.action("save", |t| {
            let t = t.clone();
            glib::spawn_future_local(async move { t.save(false).await });
        });
        self.action("save-as", |t| {
            let t = t.clone();
            glib::spawn_future_local(async move { t.save(true).await });
        });
        self.action("undo", |t| t.travel(true));
        self.action("redo", |t| t.travel(false));
        self.action("copy", |t| {
            if let Some((_, chars)) = t.selected() {
                t.win.clipboard().set_text(&pdf::text_of(&chars));
                t.toast("Testo copiato");
            }
        });
        self.action("find", |t| {
            t.search_bar.set_search_mode(true);
            t.search_entry.grab_focus();
        });
        self.action("find-next", |t| t.step_search(1));
        self.action("find-prev", |t| t.step_search(-1));
        self.action("zoom-in", |t| t.zoom(t.scale.get() * 1.2));
        self.action("zoom-out", |t| t.zoom(t.scale.get() / 1.2));
        self.action("zoom-fit", |t| t.fit_width());
        self.action("sidebar", |t| t.split.set_show_sidebar(!t.split.shows_sidebar()));
        self.action("back", |t| {
            let last = t.trail.borrow_mut().pop();
            if let Some((page, y)) = last {
                t.scroll_to(page, y, 0.0);
            }
            t.refresh();
        });
        self.action("page-rotate", |t| {
            let i = t.current.get();
            t.change(|d| d.rotate_page(i));
        });
        self.action("page-delete", |t| {
            let i = t.current.get();
            if t.change(|d| d.delete_page(i)) {
                let toast = adw::Toast::builder().title(format!("Pagina {} eliminata", i + 1)).button_label("Annulla");
                t.toasts.add_toast(toast.action_name("win.undo").build());
            }
        });
        self.action("page-up", |t| t.move_page(-1));
        self.action("page-down", |t| t.move_page(1));
        self.action("about", |t| {
            adw::AboutDialog::builder()
                .application_name("PDF Reader")
                .application_icon("io.github.federaiko15.PDFReader")
                .version(env!("CARGO_PKG_VERSION"))
                .comments("Leggi, annota e modifica documenti PDF. Usa il motore MuPDF.")
                .license_type(gtk::License::Agpl30)
                .build()
                .present(Some(&t.win));
        });
    }

    fn setup_thumbs(self: &Rc<Self>, factory: &gtk::SignalListItemFactory) {
        factory.connect_setup(|_, item| {
            let pic = gtk::Picture::builder().css_classes(["thumb"]).halign(gtk::Align::Center).build();
            let b = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).build();
            b.set_margin_top(8);
            b.set_margin_bottom(4);
            b.append(&pic);
            b.append(&gtk::Label::builder().css_classes(["caption", "numeric"]).build());
            let item = item.downcast_ref::<gtk::ListItem>().expect("ListItem");
            item.set_child(Some(&b));
            activate_on_click(&b, item);
        });
        let this = Rc::downgrade(self);
        factory.connect_bind(move |_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().expect("ListItem");
            let (Some(this), Some(b)) = (this.upgrade(), item.child()) else { return };
            let i = item.position() as usize;
            let Some(pic) = b.first_child().and_downcast::<gtk::Picture>() else { return };
            if let Some(label) = b.last_child().and_downcast::<gtk::Label>() {
                label.set_text(&(i + 1).to_string());
            }
            pic.set_paintable(gdk::Paintable::NONE);
            let Some((w, h)) = this.pages.borrow().get(i).map(|p| p.page_size()) else { return };
            let k = THUMB_WIDTH / w.max(h * 0.75);
            pic.set_size_request((w * k) as i32, (h * k) as i32);
            let Some(list) = this.display_list(i) else { return };
            let (scale, version, item) = (k * this.dpr(), this.version.get(), item.clone());
            glib::spawn_future_local(async move {
                let img = gio::spawn_blocking(move || pdf::render(&list, scale)).await;
                if let Ok(Ok(img)) = img
                    && item.position() as usize == i
                    && this.version.get() == version
                {
                    pic.set_paintable(Some(&texture(img)));
                }
            });
        });
        let this = Rc::downgrade(self);
        self.thumb_view.connect_activate(move |_, i| {
            if let Some(this) = this.upgrade() {
                this.scroll_to(i as usize, 0.0, TOP);
                this.release_focus();
            }
        });
    }

    fn setup_outline(self: &Rc<Self>, factory: &gtk::SignalListItemFactory) {
        factory.connect_setup(|_, item| {
            let label = gtk::Label::builder()
                .xalign(0.0)
                .hexpand(true)
                .wrap(true)
                .natural_wrap_mode(gtk::NaturalWrapMode::None)
                .lines(2)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build();
            let expander = gtk::TreeExpander::builder().child(&label).build();
            let item = item.downcast_ref::<gtk::ListItem>().expect("ListItem");
            item.set_child(Some(&expander));
            activate_on_click(&label, item);
        });
        factory.connect_bind(|_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().expect("ListItem");
            let row = item.item().and_downcast::<gtk::TreeListRow>();
            let expander = item.child().and_downcast::<gtk::TreeExpander>();
            let (Some(row), Some(expander)) = (row, expander) else { return };
            expander.set_list_row(Some(&row));
            let Some(label) = expander.child().and_downcast::<gtk::Label>() else { return };
            with_section(&row, |s| {
                label.set_text(&s.title);
                expander.set_tooltip_text(Some(&s.title));
            });
        });
        let this = Rc::downgrade(self);
        self.outline_view.connect_activate(move |_, i| {
            let Some(this) = this.upgrade() else { return };
            let Some(row) = this.outline.row(i) else { return };
            match with_section(&row, |s| s.target.clone()).flatten() {
                Some(target) => {
                    this.follow(&target);
                    this.outline_sel.set_selected(i);
                }
                None => row.set_expanded(!row.is_expanded()),
            }
            this.release_focus();
        });
    }

    /// Le frecce tornano a muovere il documento invece dell'elenco laterale.
    fn release_focus(&self) {
        gtk::prelude::GtkWindowExt::set_focus(&self.win, gtk::Widget::NONE);
    }

    fn setup_keys(self: &Rc<Self>) {
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let this = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, state| {
            let Some(this) = this.upgrade() else { return glib::Propagation::Proceed };
            let mods = gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK | gdk::ModifierType::SHIFT_MASK;
            // Chi scrive o si muove in un elenco, un menu o un riquadro usa le frecce per sé.
            let busy = gtk::prelude::GtkWindowExt::focus(&this.win).is_some_and(|f| {
                f.is::<gtk::Text>()
                    || f.is::<gtk::TextView>()
                    || f.ancestor(gtk::Popover::static_type()).is_some()
                    || f.ancestor(gtk::ListView::static_type()).is_some()
            });
            if state.intersects(mods) || busy || this.doc.borrow().is_none() || this.win.visible_dialog().is_some() {
                return glib::Propagation::Proceed;
            }
            let (h, v) = (this.scroller.hadjustment(), this.scroller.vadjustment());
            let wide = h.upper() > h.page_size() + 1.0;
            let view = v.page_size() * 0.9;
            match key {
                // Con la pagina più larga della finestra servono a spostarsi di lato.
                gdk::Key::Left if wide => h.set_value(h.value() - 80.0),
                gdk::Key::Right if wide => h.set_value(h.value() + 80.0),
                gdk::Key::Left => this.turn_page(-1),
                gdk::Key::Right => this.turn_page(1),
                gdk::Key::Up => this.glide_by(-90.0),
                gdk::Key::Down => this.glide_by(90.0),
                gdk::Key::Page_Up => this.glide_by(-view),
                gdk::Key::Page_Down => this.glide_by(view),
                gdk::Key::Home => this.glide_to(0.0),
                gdk::Key::End => this.glide_to(v.upper()),
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        self.win.add_controller(keys);
    }

    fn setup_events(self: &Rc<Self>) {
        let adj = self.scroller.vadjustment();
        let this = Rc::downgrade(self);
        let update = move |_: &gtk::Adjustment| {
            if let Some(this) = this.upgrade() {
                this.update_current();
                this.queue_render();
            }
        };
        adj.connect_value_changed(update.clone());
        adj.connect_changed(update);

        let this = Rc::downgrade(self);
        self.scroller.hadjustment().connect_page_size_notify(move |_| {
            // Fuori dalla fase di disposizione, dove non si possono cambiare le dimensioni.
            let this = this.clone();
            glib::idle_add_local_once(move || {
                if let Some(this) = this.upgrade().filter(|t| t.fit.get()) {
                    this.fit_width();
                }
            });
        });

        // GTK anima il touchpad con l'orologio dei fotogrammi, qui irregolare, e la rotella per niente.
        let wheel = gtk::EventControllerScroll::new(
            gtk::EventControllerScrollFlags::BOTH_AXES | gtk::EventControllerScrollFlags::KINETIC,
        );
        let touching = Rc::new(Cell::new(false));
        wheel.set_propagation_phase(gtk::PropagationPhase::Capture);
        let this = Rc::downgrade(self);
        let touch = touching.clone();
        wheel.connect_scroll(move |c, dx, dy| {
            let Some(this) = this.upgrade() else { return glib::Propagation::Proceed };
            let state = c.current_event_state();
            touch.set(false);
            if !state.contains(gdk::ModifierType::CONTROL_MASK) {
                if state.contains(gdk::ModifierType::SHIFT_MASK) {
                    return glib::Propagation::Proceed;
                }
                if c.unit() == gdk::ScrollUnit::Surface {
                    touch.set(true);
                    this.touch_scroll(dx, dy);
                    return glib::Propagation::Stop;
                }
                if dy == 0.0 {
                    return glib::Propagation::Proceed;
                }
                this.glide_by(dy * this.scroller.vadjustment().page_size().powf(2.0 / 3.0));
                return glib::Propagation::Stop;
            }
            let dy = if c.unit() == gdk::ScrollUnit::Surface { dy / 40.0 } else { dy };
            this.zoom(this.scale.get() * 1.12f32.powf(-dy as f32));
            glib::Propagation::Stop
        });
        let this = Rc::downgrade(self);
        wheel.connect_decelerate(move |_, _, v| {
            if let Some(this) = this.upgrade().filter(|_| touching.take()) {
                this.fling(v);
            }
        });
        self.scroller.add_controller(wheel);

        // Appoggiare le dita ferma l'inerzia.
        let hold = gtk::EventControllerLegacy::new();
        hold.set_propagation_phase(gtk::PropagationPhase::Capture);
        let this = Rc::downgrade(self);
        hold.connect_event(move |_, e| {
            if e.event_type() == gdk::EventType::TouchpadHold
                && let Some(this) = this.upgrade()
            {
                this.stop_glide();
            }
            glib::Propagation::Proceed
        });
        self.scroller.add_controller(hold);

        let pinch = gtk::GestureZoom::new();
        let start = Rc::new(Cell::new(1.0f32));
        let this = Rc::downgrade(self);
        let s = start.clone();
        pinch.connect_begin(move |_, _| {
            if let Some(this) = this.upgrade() {
                s.set(this.scale.get());
            }
        });
        let this = Rc::downgrade(self);
        pinch.connect_scale_changed(move |_, k| {
            if let Some(this) = this.upgrade() {
                this.zoom(start.get() * k as f32);
            }
        });
        self.scroller.add_controller(pinch);

        let drop = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
        let this = Rc::downgrade(self);
        drop.connect_drop(move |_, value, _, _| {
            let path = value.get::<gdk::FileList>().ok().and_then(|l| l.files().first()?.path());
            match (this.upgrade(), path) {
                (Some(this), Some(path)) => {
                    this.open(path);
                    true
                }
                _ => false,
            }
        });
        self.win.add_controller(drop);

        let this = Rc::downgrade(self);
        self.search_entry.connect_search_changed(move |_| {
            if let Some(this) = this.upgrade() {
                this.run_search();
            }
        });
        let this = Rc::downgrade(self);
        self.search_entry.connect_activate(move |_| {
            if let Some(this) = this.upgrade() {
                this.step_search(1);
            }
        });
        let this = Rc::downgrade(self);
        self.search_bar.connect_search_mode_enabled_notify(move |bar| {
            if let Some(this) = this.upgrade().filter(|_| !bar.is_search_mode()) {
                this.search_entry.set_text("");
                this.run_search();
            }
        });

        // La finestra tiene in vita lo stato: gli altri riferimenti sono deboli.
        let this = self.clone();
        self.win.connect_close_request(move |_| {
            let dirty = this.doc.borrow().as_ref().is_some_and(|d| d.is_dirty());
            if this.force_close.get() || !dirty {
                this.save_position();
                // Libera la memoria anche se restano aperte altre finestre.
                this.doc.take();
                this.lists.take();
                this.chars.take();
                this.stop_glide();
                return glib::Propagation::Proceed;
            }
            let this = this.clone();
            glib::spawn_future_local(async move {
                if this.confirm_discard().await {
                    this.force_close.set(true);
                    this.win.close();
                }
            });
            glib::Propagation::Stop
        });
    }

    // ---- file ---------------------------------------------------------------

    fn toast(&self, text: &str) {
        self.toasts.add_toast(adw::Toast::builder().title(text).use_markup(false).timeout(4).build());
    }

    fn pdf_dialog(&self, title: &str) -> gtk::FileDialog {
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("Documenti PDF"));
        filter.add_mime_type("application/pdf");
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        gtk::FileDialog::builder().title(title).filters(&filters).build()
    }

    pub fn open(self: &Rc<Self>, path: PathBuf) {
        let this = self.clone();
        glib::spawn_future_local(async move {
            if this.confirm_discard().await {
                this.load(path).await;
            }
        });
    }

    async fn load(self: &Rc<Self>, path: PathBuf) {
        let mut password = None;
        let doc = loop {
            match Doc::open(&path, password.clone()) {
                Ok(d) if d.page_count() > 0 => break d,
                Ok(_) => return self.toast("Il documento non contiene pagine"),
                Err(OpenError::Other(e)) => return self.toast(&format!("Impossibile aprire il file: {e}")),
                Err(OpenError::Password) => match self.ask_password(password.is_some()).await {
                    Some(p) => password = Some(p),
                    None => return,
                },
            }
        };
        self.save_position();
        self.doc.replace(Some(doc));
        remember_file(&path);
        self.resume.set(saved_position(&path));
        self.stack.set_visible_child_name("doc");
        self.search_bar.set_search_mode(false);
        self.current.set(0);
        self.reload();
        self.stop_glide();
        self.trail.take();
        self.scroller.vadjustment().set_value(0.0);
        self.fit_width();
        self.side.set_visible_child_name(if self.sections.borrow().is_empty() { "pages" } else { "outline" });
        self.refresh();
    }

    async fn ask_password(&self, retry: bool) -> Option<String> {
        let entry = gtk::PasswordEntry::builder().show_peek_icon(true).activates_default(true).build();
        let body = if retry { "Password errata, riprova." } else { "Questo documento è protetto." };
        let dialog = adw::AlertDialog::builder().heading("Password richiesta").body(body).extra_child(&entry).build();
        dialog.add_responses(&[("cancel", "Annulla"), ("open", "Apri")]);
        dialog.set_response_appearance("open", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("open"));
        dialog.set_close_response("cancel");
        let answer = dialog.choose_future(Some(&self.win)).await;
        (answer == "open").then(|| entry.text().to_string())
    }

    /// Vero se si può abbandonare il documento corrente.
    async fn confirm_discard(self: &Rc<Self>) -> bool {
        if !self.doc.borrow().as_ref().is_some_and(|d| d.is_dirty()) {
            return true;
        }
        let dialog = adw::AlertDialog::new(
            Some("Salvare le modifiche?"),
            Some("Le modifiche non salvate andranno perse."),
        );
        dialog.add_responses(&[("cancel", "Annulla"), ("discard", "Non salvare"), ("save", "Salva")]);
        dialog.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
        dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("save"));
        dialog.set_close_response("cancel");
        match dialog.choose_future(Some(&self.win)).await.as_str() {
            "discard" => true,
            "save" => {
                self.save(false).await;
                !self.doc.borrow().as_ref().is_some_and(|d| d.is_dirty())
            }
            _ => false,
        }
    }

    async fn save(self: &Rc<Self>, ask: bool) {
        let Some((mut path, signed)) = self.doc.borrow().as_ref().map(|d| (d.path.clone(), d.is_signed())) else {
            return;
        };
        if ask || signed {
            if signed {
                self.toast("Il PDF è firmato: salvo una copia, la firma vale solo sull'originale");
            }
            let dialog = self.pdf_dialog("Salva con nome");
            dialog.set_initial_file(Some(&gio::File::for_path(&path)));
            let Ok(file) = dialog.save_future(Some(&self.win)).await else { return };
            let Some(p) = file.path() else { return self.toast("Posizione non valida") };
            if signed && p == path {
                return self.toast("Scegli un nome diverso per non invalidare la firma");
            }
            path = p;
        }
        let result = self.doc.borrow_mut().as_mut().map(|d| d.save(&path));
        match result {
            Some(Ok(())) => {
                remember_file(&path);
                self.toast("Documento salvato");
            }
            Some(Err(e)) => self.toast(&format!("Salvataggio non riuscito: {e}")),
            None => {}
        }
        self.refresh();
    }

    // ---- modifiche ----------------------------------------------------------

    fn change<T>(self: &Rc<Self>, f: impl FnOnce(&mut Doc) -> Res<T>) -> bool {
        let result = match self.doc.borrow_mut().as_mut() {
            Some(d) => f(d),
            None => return false,
        };
        // Anche in caso di errore il documento è stato riaperto.
        self.reload();
        if let Err(e) = &result {
            self.toast(e);
        }
        result.is_ok()
    }

    fn travel(self: &Rc<Self>, back: bool) {
        self.change(|d| if back { d.undo() } else { d.redo() });
    }

    fn move_page(self: &Rc<Self>, step: isize) {
        let from = self.current.get();
        let Some(to) = from.checked_add_signed(step).filter(|&t| t < self.pages.borrow().len()) else { return };
        if self.change(|d| d.move_page(from, to)) {
            self.scroll_to(to, 0.0, TOP);
        }
    }

    /// Riallinea l'interfaccia al documento, senza perdere la posizione.
    fn reload(self: &Rc<Self>) {
        self.version.set(self.version.get() + 1);
        self.lists.borrow_mut().clear();
        self.chars.borrow_mut().clear();
        self.links.borrow_mut().clear();
        self.clear_selection();
        let sizes: Vec<_> = match &*self.doc.borrow() {
            Some(d) => (0..d.page_count()).map(|i| d.page_size(i).unwrap_or((595.0, 842.0))).collect(),
            None => return,
        };
        let mut pages = self.pages.borrow_mut();
        while pages.len() > sizes.len() {
            if let Some(p) = pages.pop() {
                self.column.remove(&p);
            }
        }
        for (i, &size) in sizes.iter().enumerate() {
            match pages.get(i) {
                Some(p) if p.page_size() != size => p.set_page_size(size),
                Some(_) => {}
                None => {
                    let p = PageView::new(i + 1, size, self.scale.get());
                    self.setup_page(&p, i);
                    self.column.append(&p);
                    pages.push(p);
                }
            }
        }
        let n = pages.len();
        drop(pages);
        self.current.set(self.current.get().min(n.saturating_sub(1)));
        let rows = vec![""; n];
        self.thumbs.splice(0, self.thumbs.n_items(), &rows);
        self.load_outline();
        self.run_search();
        self.refresh();
        self.queue_render();
    }

    fn load_outline(&self) {
        let sections = self.doc.borrow().as_ref().map(|d| d.sections()).unwrap_or_default();
        // Ricaricarlo richiuderebbe le voci aperte: si fa solo se è cambiato.
        if *self.sections.borrow() != sections
            && let Some(root) = self.outline.model().downcast_ref::<gio::ListStore>()
        {
            root.splice(0, root.n_items(), &section_items(&sections));
            self.sections.replace(sections);
        }
    }

    /// Evidenzia nell'indice la voce che si sta leggendo, tra quelle visibili.
    fn update_outline(&self) {
        let (adj, spans) = (self.scroller.vadjustment(), self.spans());
        let tops = (0..self.outline.n_items()).filter_map(|i| {
            let row = self.outline.row(i)?;
            let Target::Page(p, y) = with_section(&row, |s| s.target.clone())?? else { return None };
            Some((i, spans.get(p)?.0 + (y * self.scale.get()) as f64))
        });
        let found = section_in_view(tops, adj.value(), adj.page_size());
        let i = found.unwrap_or(gtk::INVALID_LIST_POSITION);
        if i != self.outline_sel.selected() {
            self.outline_sel.set_selected(i);
            if found.is_some() && self.split.shows_sidebar() {
                self.outline_view.scroll_to(i, gtk::ListScrollFlags::NONE, None);
            }
        }
    }

    fn refresh(&self) {
        let doc = self.doc.borrow();
        let doc = doc.as_ref();
        let enable = |name: &str, on: bool| {
            if let Some(a) = self.win.lookup_action(name).and_downcast::<gio::SimpleAction>() {
                a.set_enabled(on);
            }
        };
        for name in [
            "save-as", "find", "find-next", "find-prev", "zoom-in", "zoom-out", "zoom-fit", "page-rotate",
            "page-delete", "page-up", "page-down", "copy",
        ] {
            enable(name, doc.is_some());
        }
        enable("back", !self.trail.borrow().is_empty());
        enable("save", doc.is_some_and(|d| d.is_dirty()));
        enable("undo", doc.is_some_and(|d| d.can_undo()));
        enable("redo", doc.is_some_and(|d| d.can_redo()));
        if let Some(d) = doc {
            let name = d.path.file_name().unwrap_or_default().to_string_lossy();
            let title = format!("{}{name}", if d.is_dirty() { "• " } else { "" });
            self.title.set_title(&title);
            self.title.set_subtitle(if d.is_dirty() { "Modifiche non salvate" } else { "" });
            self.win.set_title(Some(&title));
            self.page_label.set_text(&format!("{} / {}", self.current.get() + 1, d.page_count()));
            self.zoom_label.set_text(&format!("{:.0}%", self.scale.get() * 75.0));
        }
        self.thumb_sel.set_selected(if doc.is_some() { self.current.get() as u32 } else { gtk::INVALID_LIST_POSITION });
    }

    // ---- disegno e scorrimento ----------------------------------------------

    fn dpr(&self) -> f32 {
        self.win.surface().map_or(1.0, |s| s.scale()) as f32
    }

    fn display_list(&self, i: usize) -> Option<Arc<DisplayList>> {
        if let Some(l) = self.lists.borrow().get(&i) {
            return Some(l.clone());
        }
        let list = Arc::new(self.doc.borrow().as_ref()?.display_list(i).ok()?);
        self.lists.borrow_mut().insert(i, list.clone());
        Some(list)
    }

    fn chars(&self, i: usize) -> Rc<Vec<Ch>> {
        if let Some(c) = self.chars.borrow().get(&i) {
            return c.clone();
        }
        let chars = Rc::new(self.doc.borrow().as_ref().and_then(|d| d.chars(i).ok()).unwrap_or_default());
        self.chars.borrow_mut().insert(i, chars.clone());
        chars
    }

    fn links(&self, i: usize) -> Links {
        if let Some(l) = self.links.borrow().get(&i) {
            return l.clone();
        }
        let links = Rc::new(self.doc.borrow().as_ref().map(|d| d.links(i)).unwrap_or_default());
        self.links.borrow_mut().insert(i, links.clone());
        links
    }

    fn link_at(&self, i: usize, x: f32, y: f32) -> Option<Target> {
        self.link_rects(i, x, y).map(|l| l.1)
    }

    /// Link in quel punto con tutti i suoi riquadri: se va a capo ne ha uno per riga.
    fn link_rects(&self, i: usize, x: f32, y: f32) -> Option<(Vec<Rect>, Target)> {
        let links = self.links(i);
        let hit = links.iter().position(|l| l.0.contains(x, y))?;
        let run = links.chunk_by(|a, b| a.1 == b.1).scan(0, |end, c| {
            *end += c.len();
            Some((*end, c))
        });
        let (_, run) = run.into_iter().find(|(end, _)| hit < *end)?;
        Some((run.iter().map(|l| l.0).collect(), run[0].1.clone()))
    }

    /// Inizio e fine verticale di ogni pagina, in pixel.
    fn spans(&self) -> Vec<(f64, f64)> {
        let mut y = MARGIN as f64;
        let pages = self.pages.borrow();
        let span = |p: &PageView| {
            let top = y;
            y += p.pixels().1 as f64;
            let s = (top, y);
            y += GAP as f64;
            s
        };
        pages.iter().map(span).collect()
    }

    fn update_current(self: &Rc<Self>) {
        let adj = self.scroller.vadjustment();
        let middle = adj.value() + adj.page_size() / 2.0;
        let spans = self.spans();
        let i = spans.iter().position(|s| middle < s.1 + GAP as f64).unwrap_or(spans.len().saturating_sub(1));
        if i != self.current.replace(i) {
            self.refresh();
            self.queue_position();
            if self.split.shows_sidebar() {
                self.thumb_view.scroll_to(i as u32, gtk::ListScrollFlags::NONE, None);
            }
        }
        self.update_outline();
    }

    /// Pagina che si trova a `offset` pixel dalla cima della vista e altezza al suo interno, in punti.
    fn position(&self, offset: f64) -> (usize, f32) {
        let y = self.scroller.vadjustment().value() + offset;
        let spans = self.spans();
        let i = spans.iter().position(|s| y < s.1).unwrap_or(spans.len().saturating_sub(1));
        (i, spans.get(i).map_or(0.0, |s| (y - s.0) as f32 / self.scale.get()))
    }

    fn save_position(&self) {
        // Finché non si è ripreso, la vista è ancora all'inizio e cancellerebbe il segno.
        let Some(path) = self.doc.borrow().as_ref().map(|d| d.path.clone()).filter(|_| self.resume.get().is_none())
        else {
            return;
        };
        let (page, y) = self.position(0.0);
        let saved = gio::File::for_path(path).set_attribute_string(
            POSITION,
            &format!("{page} {y}"),
            gio::FileQueryInfoFlags::NONE,
            gio::Cancellable::NONE,
        );
        if let Err(e) = saved {
            eprintln!("Posizione non ricordata: {e}");
        }
    }

    /// Salva anche durante la lettura: spegnendo il computer la finestra non viene chiusa.
    fn queue_position(self: &Rc<Self>) {
        if self.position_queued.replace(true) {
            return;
        }
        let this = Rc::downgrade(self);
        glib::timeout_add_local_once(Duration::from_secs(1), move || {
            if let Some(this) = this.upgrade() {
                this.position_queued.set(false);
                this.save_position();
            }
        });
    }

    /// Porta il punto dato a `margin` pixel dal bordo superiore.
    fn scroll_to(&self, page: usize, y: f32, margin: f64) {
        self.stop_glide();
        if let Some(s) = self.spans().get(page) {
            self.scroller.vadjustment().set_value(s.0 + (y * self.scale.get()) as f64 - margin);
        }
    }

    fn follow(self: &Rc<Self>, target: &Target) {
        match target {
            Target::Page(page, y) => {
                self.trail.borrow_mut().push(self.position(0.0));
                self.scroll_to(*page, *y, TOP);
                self.refresh();
            }
            Target::Uri(uri) => {
                // Un PDF può contenere indirizzi che aprono file o programmi: solo web e posta.
                let scheme = uri.split(':').next().unwrap_or_default().to_lowercase();
                if !matches!(scheme.as_str(), "http" | "https" | "mailto") {
                    return self.toast(&format!("Link non aperto: {uri}"));
                }
                let this = self.clone();
                gtk::UriLauncher::new(uri).launch(Some(&self.win), gio::Cancellable::NONE, move |r| {
                    if let Err(e) = r {
                        this.toast(&format!("Impossibile aprire il link: {e}"));
                    }
                });
            }
        }
    }

    fn stop_glide(&self) {
        if let Some(g) = self.glide.take() {
            g.tick.remove();
        }
    }

    /// Dove si fermerà lo scorrimento in corso; durante l'inerzia conta il punto che si vede.
    fn destination(&self) -> f64 {
        let glide = self.glide.borrow();
        glide.as_ref().filter(|g| g.tau != FLING).map_or(self.scroller.vadjustment().value(), |g| g.target)
    }

    fn touch_scroll(self: &Rc<Self>, dx: f64, dy: f64) {
        // shortcut: in orizzontale segue le dita senza inerzia, basta per spostarsi in una pagina ingrandita.
        let h = self.scroller.hadjustment();
        h.set_value(h.value() + dx * TOUCH_FACTOR);
        if dy != 0.0 {
            self.glide(self.clamped(self.destination() + dy * TOUCH_FACTOR), TOUCH);
        }
    }

    /// Inerzia dopo aver alzato le dita, con la velocità in unità al secondo.
    fn fling(self: &Rc<Self>, v: f64) {
        if v == 0.0 || !adw::is_animations_enabled(&self.scroller) {
            return;
        }
        let now = glib::monotonic_time();
        let (last, time) = self.fling.get();
        let v = fling_speed(v * TOUCH_FACTOR, last * (-((now - time) as f64) / FLING).exp());
        self.fling.set((v, now));
        // Non si limita ai bordi, altrimenti vicino alla fine rallenterebbe di colpo.
        self.glide(self.scroller.vadjustment().value() + v * FLING / 1e6, FLING);
    }

    fn clamped(&self, y: f64) -> f64 {
        let adj = self.scroller.vadjustment();
        y.clamp(0.0, (adj.upper() - adj.page_size()).max(0.0))
    }

    fn glide_by(self: &Rc<Self>, delta: f64) {
        self.glide_to(self.destination() + delta);
    }

    fn turn_page(self: &Rc<Self>, step: isize) {
        let y = self.destination() + TOP + 1.0;
        let spans = self.spans();
        let here = spans.iter().rposition(|s| s.0 <= y).unwrap_or(0);
        if let Some(s) = here.checked_add_signed(step).and_then(|i| spans.get(i)) {
            self.glide_to(s.0 - TOP);
        }
    }

    fn glide_to(self: &Rc<Self>, target: f64) {
        self.glide(self.clamped(target), GLIDE);
    }

    fn glide(self: &Rc<Self>, target: f64, tau: f64) {
        let adj = self.scroller.vadjustment();
        if !adw::is_animations_enabled(&self.scroller) {
            return adj.set_value(target);
        }
        if let Some(g) = self.glide.borrow_mut().as_mut() {
            (g.target, g.tau) = (target, tau);
            return;
        }
        let (at, time) = (Cell::new(adj.value()), Cell::new(glib::monotonic_time()));
        let this = Rc::downgrade(self);
        let tick = self.scroller.add_tick_callback(move |_, _| {
            let Some(this) = this.upgrade() else { return glib::ControlFlow::Break };
            // Non l'orologio dei fotogrammi: a 165 Hz su niri dà intervalli irregolari e si va a strappi.
            let now = glib::monotonic_time();
            let dt = (now - time.replace(now)) as f64;
            let Some((target, tau)) = this.glide.borrow().as_ref().map(|g| (g.target, g.tau)) else {
                return glib::ControlFlow::Break;
            };
            // Se nel frattempo si è mosso altro (barra, touchpad) l'animazione si ferma.
            let moved = (adj.value() - at.get()).abs() > 1.0;
            let next = at.get() + (target - at.get()) * (1.0 - (-dt / tau).exp());
            let done = (target - next).abs() < 0.5 || this.clamped(next) != next;
            if !moved {
                adj.set_value(if done { target } else { next });
                at.set(adj.value());
            }
            if moved || done {
                this.glide.take();
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
        self.glide.replace(Some(Glide { target, tau, tick }));
    }

    fn fit_width(self: &Rc<Self>) {
        if self.scroller.width() == 0 {
            return; // Non ancora disposta: ci pensa il segnale sulla larghezza.
        }
        let widest = self.pages.borrow().iter().map(|p| p.page_size().0).fold(1.0, f32::max);
        let room = (self.scroller.width() - 2 * MARGIN - 12) as f32;
        self.zoom((room / widest).min(1.7));
        self.fit.set(true);
        if let Some((page, y)) = self.resume.take() {
            self.scroll_to(page, y, 0.0);
        }
    }

    fn zoom(self: &Rc<Self>, scale: f32) {
        self.fit.set(false);
        self.stop_glide();
        let scale = scale.clamp(MIN_SCALE, MAX_SCALE);
        let (h, v) = (self.scroller.hadjustment(), self.scroller.vadjustment());
        // Tiene fermo il centro della vista. Si ragiona per pagina perché gli spazi tra
        // le pagine non cambiano con lo zoom, e in un libro lungo l'errore si accumula.
        let focus = if v.value() <= MARGIN as f64 { 0.0 } else { v.page_size() / 2.0 };
        let (page, y) = self.position(focus);
        let ratio = (scale / self.scale.replace(scale)) as f64;
        let htarget = (h.value() + h.page_size() / 2.0) * ratio - h.page_size() / 2.0;
        for p in self.pages.borrow().iter() {
            p.set_scale(scale);
        }
        let spans = self.spans();
        let target = spans.get(page).map_or(0.0, |s| s.0 + (y * scale) as f64 - focus);
        let bottom = spans.last().map_or(0.0, |s| s.1) + (MARGIN + 60) as f64;
        v.set_upper(bottom.max(v.page_size()));
        v.set_value(target);
        h.set_upper((h.upper() * ratio).max(h.page_size()));
        h.set_value(htarget);
        self.refresh();
        self.queue_render();
    }

    fn queue_render(self: &Rc<Self>) {
        if self.render_queued.replace(true) {
            return;
        }
        let this = self.clone();
        glib::timeout_add_local_once(Duration::from_millis(25), move || {
            this.render_queued.set(false);
            this.render_visible();
        });
    }

    fn render_visible(self: &Rc<Self>) {
        let adj = self.scroller.vadjustment();
        let (top, view) = (adj.value(), adj.page_size().max(600.0));
        let version = self.version.get();
        for (i, (y0, y1)) in self.spans().into_iter().enumerate() {
            let page = self.pages.borrow()[i].clone();
            if y1 < top - 3.0 * view || y0 > top + 4.0 * view {
                page.drop_texture();
                self.lists.borrow_mut().remove(&i);
                continue;
            }
            if y1 < top - view || y0 > top + 3.0 * view {
                continue;
            }
            let (w, h) = page.page_size();
            let scale = (page.scale() * self.dpr()).min((MAX_PIXELS / (w * h).max(1.0)).sqrt());
            let key = (scale, version);
            if !page.request(key) {
                continue;
            }
            let Some(list) = self.display_list(i) else { continue };
            glib::spawn_future_local(async move {
                if let Ok(Ok(img)) = gio::spawn_blocking(move || pdf::render(&list, scale)).await {
                    page.set_texture(key, &texture(img));
                }
            });
        }
    }

    // ---- ricerca --------------------------------------------------------------

    fn run_search(self: &Rc<Self>) {
        let run = self.search_run.get() + 1;
        self.search_run.set(run);
        self.search.replace(Search::default());
        self.show_hits();
        let text = self.search_entry.text().to_string();
        if text.trim().is_empty() {
            return self.search_label.set_text("");
        }
        let this = self.clone();
        glib::spawn_future_local(async move {
            let start = this.current.get();
            let count = this.pages.borrow().len();
            for i in 0..count {
                let hits = this.doc.borrow().as_ref().and_then(|d| d.search(i, &text).ok()).unwrap_or_default();
                {
                    let mut s = this.search.borrow_mut();
                    // Si parte dal primo risultato da qui in avanti.
                    if i < start {
                        s.current += hits.len();
                    }
                    s.hits.extend(hits.into_iter().map(|q| (i, q)));
                }
                // Lascia respirare l'interfaccia nei documenti lunghi.
                glib::timeout_future(Duration::ZERO).await;
                if this.search_run.get() != run {
                    return;
                }
            }
            let empty = {
                let mut s = this.search.borrow_mut();
                if s.current >= s.hits.len() {
                    s.current = 0;
                }
                s.hits.is_empty()
            };
            if empty {
                this.search_label.set_text("Nessun risultato");
            } else {
                this.step_search(0);
            }
        });
    }

    fn step_search(&self, step: isize) {
        let target = {
            let mut s = self.search.borrow_mut();
            let n = s.hits.len() as isize;
            if n == 0 {
                return;
            }
            s.current = (s.current as isize + step).rem_euclid(n) as usize;
            self.search_label.set_text(&format!("{} di {n}", s.current + 1));
            let (page, quads) = &s.hits[s.current];
            (*page, quads.first().map_or(0.0, |q| q.ul.y))
        };
        self.show_hits();
        self.scroll_to(target.0, target.1, self.scroller.vadjustment().page_size() / 3.0);
    }

    fn show_hits(&self) {
        let s = self.search.borrow();
        for (i, p) in self.pages.borrow().iter().enumerate() {
            let all = s.hits.iter().filter(|h| h.0 == i).flat_map(|h| h.1.clone()).collect();
            let current = s.hits.get(s.current).filter(|h| h.0 == i).map(|h| h.1.clone()).unwrap_or_default();
            p.set_hits(all, current);
        }
    }

    // ---- puntatore --------------------------------------------------------------

    fn cursor(&self) -> &'static str {
        if matches!(self.tool.get(), Tool::Note | Tool::Text) { "crosshair" } else { "text" }
    }

    fn set_tool(self: &Rc<Self>, tool: Tool) {
        self.tool.set(tool);
        for p in self.pages.borrow().iter() {
            p.set_cursor_from_name(Some(self.cursor()));
        }
        if let Tool::Markup(kind) = tool {
            self.mark_selection(kind);
        }
    }

    fn clear_selection(&self) {
        if let Some(s) = self.selection.take()
            && let Some(p) = self.pages.borrow().get(s.page)
        {
            p.set_selection(vec![]);
        }
    }

    fn selected(&self) -> Option<(usize, Vec<Ch>)> {
        let sel = self.selection.borrow();
        let s = sel.as_ref()?;
        Some((s.page, self.chars(s.page).get(s.from..=s.to)?.to_vec()))
    }

    fn mark_selection(self: &Rc<Self>, kind: Markup) {
        if let Some((page, chars)) = self.selected() {
            let color = COLORS[self.color.get()].0;
            self.change(|d| d.markup(page, kind, pdf::line_quads(&chars), color));
        }
    }

    fn setup_page(self: &Rc<Self>, page: &PageView, i: usize) {
        page.set_cursor_from_name(Some(self.cursor()));
        let drag = gtk::GestureDrag::new();
        let at = |p: &PageView, x: f64, y: f64| (x as f32 / p.scale(), y as f32 / p.scale());

        // shortcut: la selezione resta dentro una pagina; per estenderla su più pagine
        // il gesto andrebbe spostato sulla colonna.
        let (this, view) = (Rc::downgrade(self), page.downgrade());
        drag.connect_drag_begin(move |_, x, y| {
            let (Some(this), Some(view)) = (this.upgrade(), view.upgrade()) else { return };
            this.clear_selection();
            if matches!(this.tool.get(), Tool::Select | Tool::Markup(_)) {
                let (x, y) = at(&view, x, y);
                if let Some(k) = pdf::nearest(&this.chars(i), x, y) {
                    this.selection.replace(Some(Selection { page: i, anchor: k, from: k, to: k }));
                }
            }
        });
        let (this, view) = (Rc::downgrade(self), page.downgrade());
        drag.connect_drag_update(move |g, dx, dy| {
            let (Some(this), Some(view)) = (this.upgrade(), view.upgrade()) else { return };
            let Some((x0, y0)) = g.start_point() else { return };
            if dx.hypot(dy) < 4.0 {
                return;
            }
            let chars = this.chars(i);
            let (x, y) = at(&view, x0 + dx, y0 + dy);
            if let (Some(s), Some(k)) = (this.selection.borrow_mut().as_mut(), pdf::nearest(&chars, x, y)) {
                (s.from, s.to) = (s.anchor.min(k), s.anchor.max(k));
                view.set_selection(pdf::line_quads(&chars[s.from..=s.to]));
            }
        });
        let (this, view) = (Rc::downgrade(self), page.downgrade());
        drag.connect_drag_end(move |g, dx, dy| {
            let (Some(this), Some(view)) = (this.upgrade(), view.upgrade()) else { return };
            let Some((x0, y0)) = g.start_point() else { return };
            if dx.hypot(dy) >= 4.0 {
                if let Tool::Markup(kind) = this.tool.get() {
                    this.mark_selection(kind);
                }
                return;
            }
            this.clear_selection();
            let (x, y) = at(&view, x0, y0);
            this.click(&view, i, x, y);
        });
        page.add_controller(drag);

        let motion = gtk::EventControllerMotion::new();
        let (this, view) = (Rc::downgrade(self), page.downgrade());
        motion.connect_motion(move |_, x, y| {
            let (Some(this), Some(view)) = (this.upgrade(), view.upgrade()) else { return };
            let (x, y) = at(&view, x, y);
            let (rects, link) = this.link_rects(i, x, y).filter(|_| this.tool.get() == Tool::Select).unzip();
            view.set_link(rects.unwrap_or_default());
            view.set_cursor_from_name(Some(if link.is_some() { "pointer" } else { this.cursor() }));
            let tip = match link {
                Some(Target::Uri(uri)) => Some(uri),
                Some(Target::Page(p, _)) => Some(format!("Vai a pagina {}", p + 1)),
                None => None,
            };
            if view.tooltip_text().as_deref() != tip.as_deref() {
                view.set_tooltip_text(tip.as_deref());
            }
        });
        let view = page.downgrade();
        motion.connect_leave(move |_| {
            if let Some(view) = view.upgrade() {
                view.set_link(Vec::new());
            }
        });
        page.add_controller(motion);
    }

    fn click(self: &Rc<Self>, view: &PageView, i: usize, x: f32, y: f32) {
        match self.tool.get() {
            Tool::Select | Tool::Markup(_) => {
                let annots = self.doc.borrow().as_ref().and_then(|d| d.annots(i).ok()).unwrap_or_default();
                if let Some(a) = annots.into_iter().rev().find(|a| a.rect.contains(x, y)) {
                    self.annot_popover(view, i, a);
                } else if self.tool.get() == Tool::Select
                    && let Some(target) = self.link_at(i, x, y)
                {
                    self.follow(&target);
                }
            }
            Tool::Note => {
                let color = COLORS[self.color.get()].0;
                self.text_popover(view, x, y, "Nota", "", false, move |t, text, _| {
                    t.change(|d| d.add_note(i, x, y, text, color))
                });
            }
            Tool::Text => self.text_popover(view, x, y, "Testo da aggiungere", "", true, move |t, text, size| {
                t.change(|d| d.add_free_text(i, x, y, text, size))
            }),
            Tool::Edit => self.edit_popover(view, i, x, y),
        }
    }

    // ---- riquadri di modifica -----------------------------------------------------

    fn popover(&self, view: &PageView, x: f32, y: f32, child: &impl IsA<gtk::Widget>) -> gtk::Popover {
        let k = view.scale();
        let pop = gtk::Popover::builder().child(child).build();
        pop.set_parent(view);
        pop.set_pointing_to(Some(&gdk::Rectangle::new((x * k) as i32, (y * k) as i32, 1, 1)));
        pop.connect_closed(|p| {
            // Rimuoverlo mentre emette il segnale non è permesso.
            let p = p.clone();
            glib::idle_add_local_once(move || {
                if p.parent().is_some() {
                    p.unparent();
                }
            });
        });
        pop
    }

    #[allow(clippy::too_many_arguments)]
    fn text_popover(
        self: &Rc<Self>,
        view: &PageView,
        x: f32,
        y: f32,
        heading: &str,
        text: &str,
        with_size: bool,
        apply: impl Fn(&Rc<Self>, &str, f32) -> bool + 'static,
    ) {
        let area = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::WordChar)
            .top_margin(8)
            .bottom_margin(8)
            .left_margin(8)
            .right_margin(8)
            .build();
        area.buffer().set_text(text);
        area.update_property(&[gtk::accessible::Property::Label(heading)]);
        let frame = gtk::ScrolledWindow::builder()
            .child(&area)
            .min_content_width(280)
            .min_content_height(90)
            .overflow(gtk::Overflow::Hidden)
            .css_classes(["card"])
            .build();
        let size = gtk::SpinButton::with_range(6.0, 72.0, 1.0);
        size.set_value(12.0);
        size.set_tooltip_text(Some("Dimensione del testo"));
        let ok = gtk::Button::builder()
            .label("Applica")
            .hexpand(true)
            .halign(gtk::Align::End)
            .css_classes(["suggested-action"])
            .build();
        let row = gtk::Box::builder().spacing(8).build();
        if with_size {
            row.append(&size);
        }
        row.append(&ok);
        let b = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(8).build();
        b.append(&gtk::Label::builder().label(heading).css_classes(["heading"]).halign(gtk::Align::Start).build());
        b.append(&frame);
        b.append(&row);
        let pop = self.popover(view, x, y, &b);
        let (this, p) = (Rc::downgrade(self), pop.downgrade());
        ok.connect_clicked(move |_| {
            let (Some(this), Some(p)) = (this.upgrade(), p.upgrade()) else { return };
            let buf = area.buffer();
            let text = buf.text(&buf.start_iter(), &buf.end_iter(), false);
            if text.trim().is_empty() || apply(&this, text.trim_end(), size.value() as f32) {
                p.popdown();
            }
        });
        pop.popup();
    }

    fn annot_popover(self: &Rc<Self>, view: &PageView, i: usize, a: pdf::Annot) {
        let b = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).build();
        let pop = self.popover(view, (a.rect.x0 + a.rect.x1) / 2.0, a.rect.y1, &b);
        if a.is_note {
            let text = if a.contents.is_empty() { "Nota vuota" } else { &a.contents };
            b.append(&gtk::Label::builder().label(text).wrap(true).max_width_chars(40).xalign(0.0).selectable(true).build());
            let edit = gtk::Button::builder().label("Modifica").css_classes(["flat"]).build();
            let (this, p, view) = (Rc::downgrade(self), pop.downgrade(), view.downgrade());
            let (x, y, index, contents) = (a.rect.x0, a.rect.y1, a.index, a.contents.clone());
            edit.connect_clicked(move |_| {
                let (Some(this), Some(p), Some(view)) = (this.upgrade(), p.upgrade(), view.upgrade()) else { return };
                p.popdown();
                this.text_popover(&view, x, y, "Nota", &contents, false, move |t, text, _| {
                    t.change(|d| d.set_annot_text(i, index, text))
                });
            });
            b.append(&edit);
        }
        let delete = gtk::Button::builder().label("Elimina annotazione").css_classes(["flat", "error"]).build();
        let (this, p) = (Rc::downgrade(self), pop.downgrade());
        delete.connect_clicked(move |_| {
            let (Some(this), Some(p)) = (this.upgrade(), p.upgrade()) else { return };
            p.popdown();
            this.change(|d| d.delete_annot(i, a.index));
        });
        b.append(&delete);
        pop.popup();
    }

    fn edit_popover(self: &Rc<Self>, view: &PageView, i: usize, x: f32, y: f32) {
        let chars = self.chars(i);
        let Some(k) = pdf::nearest(&chars, x, y) else {
            return self.toast("In questa pagina non c'è testo modificabile");
        };
        let line = chars[k].line;
        let row: Vec<Ch> = chars.iter().filter(|c| c.line == line).cloned().collect();
        let quads = pdf::line_quads(&row);
        let Some(q) = quads.first().cloned() else { return };
        if y < q.ul.y - 6.0 || y > q.ll.y + 6.0 || x < q.ul.x - 12.0 || x > q.ur.x + 12.0 {
            return;
        }
        view.set_selection(quads);
        let entry = gtk::Entry::builder().text(pdf::text_of(&row).trim_end()).width_chars(56).hexpand(true).build();
        entry.update_property(&[gtk::accessible::Property::Label("Testo della riga")]);
        let ok = gtk::Button::builder().label("Applica").css_classes(["suggested-action"]).build();
        let b = gtk::Box::builder().spacing(8).build();
        b.append(&entry);
        b.append(&ok);
        let pop = self.popover(view, x, q.ll.y, &b);
        let v = view.downgrade();
        pop.connect_closed(move |_| {
            if let Some(v) = v.upgrade() {
                v.set_selection(vec![]);
            }
        });
        let (this, p, e) = (Rc::downgrade(self), pop.downgrade(), entry.clone());
        ok.connect_clicked(move |_| {
            let (Some(this), Some(p)) = (this.upgrade(), p.upgrade()) else { return };
            if this.change(|d| d.edit_line(i, line, &e.text())) {
                p.popdown();
            }
        });
        entry.connect_activate(move |_| ok.emit_clicked());
        pop.popup();
        entry.grab_focus();
        entry.set_position(-1);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn flings_add_up_only_in_the_same_direction() {
        assert_eq!(super::fling_speed(100.0, 0.0), 100.0);
        assert_eq!(super::fling_speed(-100.0, 80.0), -100.0);
        assert_eq!(super::fling_speed(10.0, 100.0), 10.0);
        assert!((super::fling_speed(-100.0, -100.0) + 200.0).abs() < 0.01);
    }

    #[test]
    fn position_survives_only_if_valid() {
        assert_eq!(super::parse_position("12 -34.5"), Some((12, -34.5)));
        for bad in ["", "12", "-1 0", "12 NaN", "a b"] {
            assert_eq!(super::parse_position(bad), None);
        }
    }

    #[test]
    fn section_follows_the_page() {
        let at = |view| super::section_in_view([(0, 10.0), (1, 1100.0), (2, 1100.0), (3, 1250.0)].into_iter(), view, 900.0);
        assert_eq!(at(0.0), Some(0));
        assert_eq!(at(700.0), Some(0)); // il titolo dopo è ancora in basso
        assert_eq!(at(988.0), Some(2)); // inizio pagina, con il titolo poco sotto
        assert_eq!(at(1238.0), Some(3)); // subito dopo un clic sulla voce
        assert_eq!(at(5000.0), Some(3));
        assert_eq!(super::section_in_view([(0, 800.0)].into_iter(), 0.0, 900.0), None);
    }
}
