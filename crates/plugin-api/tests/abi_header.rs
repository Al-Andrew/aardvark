use std::mem::{align_of, size_of};

use aardvark_plugin_api::{ABI_VERSION, ApiHeader, ENTRY_POINT_SYMBOL};

#[test]
fn api_header_has_stable_c_layout() {
    assert_eq!(size_of::<ApiHeader>(), 8);
    assert_eq!(align_of::<ApiHeader>(), 4);
    assert_eq!(ABI_VERSION, 0);
    assert_eq!(ENTRY_POINT_SYMBOL, b"aardvark_plugin_entry_v0\0");
}
