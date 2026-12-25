//! On macOS a module that Python loads needs to be told that Python's symbols come later.

fn main() {
    pyo3_build_config::add_extension_module_link_args();
}
