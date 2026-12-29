mod page_view;
mod pdf;
mod window;

use adw::prelude::*;
use gtk::{gdk, gio, glib};

fn main() -> glib::ExitCode {
    gio::resources_register_include!("pdfreader.gresource").expect("risorse non valide");
    let app = adw::Application::builder()
        .application_id("io.github.federaiko15.PDFReader")
        .resource_base_path("/io/github/federaiko15/PDFReader")
        .flags(gio::ApplicationFlags::HANDLES_OPEN)
        .build();
    app.connect_startup(|app| {
        gtk::IconTheme::for_display(&gdk::Display::default().expect("nessuno schermo"))
            .add_resource_path("/io/github/federaiko15/PDFReader/icons");
        for (action, keys) in [
            ("win.open", &["<Ctrl>o"][..]),
            ("win.save", &["<Ctrl>s"]),
            ("win.save-as", &["<Ctrl><Shift>s"]),
            ("win.undo", &["<Ctrl>z"]),
            ("win.redo", &["<Ctrl><Shift>z", "<Ctrl>y"]),
            ("win.find", &["<Ctrl>f"]),
            ("win.copy", &["<Ctrl>c"]),
            ("win.zoom-in", &["<Ctrl>plus", "<Ctrl>equal", "<Ctrl>KP_Add"]),
            ("win.zoom-out", &["<Ctrl>minus", "<Ctrl>KP_Subtract"]),
            ("win.zoom-fit", &["<Ctrl>0"]),
            ("win.sidebar", &["F9"]),
            ("win.back", &["<Alt>Left"]),
            ("window.close", &["<Ctrl>w"]),
        ] {
            app.set_accels_for_action(action, keys);
        }
    });
    app.connect_activate(|app| {
        // Se l'app è già aperta si vuole una finestra vuota, non un'altra copia dello stesso file.
        let last = app.windows().is_empty().then(window::last_file).flatten();
        let win = window::Window::new(app);
        win.present();
        if let Some(path) = last {
            win.open(path);
        }
    });
    app.connect_open(|app, files, _| {
        for file in files {
            let win = window::Window::new(app);
            win.present();
            if let Some(path) = file.path() {
                win.open(path);
            }
        }
    });
    app.run()
}
