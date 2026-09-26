//! Adds the platform linker flags an extension module needs (`-undefined dynamic_lookup` on
//! macOS) so the `cdylib` links under plain `cargo build`, not only under maturin.
fn main() {
    pyo3_build_config::add_extension_module_link_args();
}
