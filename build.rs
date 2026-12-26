fn main() {
    glib_build_tools::compile_resources(&["data"], "data/foglio.gresource.xml", "foglio.gresource");
}
