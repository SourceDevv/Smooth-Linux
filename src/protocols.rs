//! Client code of the protocols newer than what the crates carry, from the XML in `protocols/`.
#![allow(dead_code, non_camel_case_types, non_snake_case, non_upper_case_globals, unused_imports, unused_unsafe, unused_variables, missing_docs, clippy::all)]

pub mod plasma_virtual_desktop {
    use wayland_client;
    use wayland_client::protocol::*;

    pub mod __interfaces {
        wayland_scanner::generate_interfaces!("protocols/org-kde-plasma-virtual-desktop.xml");
    }
    use self::__interfaces::*;

    wayland_scanner::generate_client_code!("protocols/org-kde-plasma-virtual-desktop.xml");
}
