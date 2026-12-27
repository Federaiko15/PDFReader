fn main() {
    glib_build_tools::compile_resources(&["data"], "data/pdfreader.gresource.xml", "pdfreader.gresource");
}
