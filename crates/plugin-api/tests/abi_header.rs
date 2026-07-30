use std::mem::{align_of, size_of};

use aardvark_plugin_api::{
    ABI_VERSION, ApiHeader, ByteSpan, ENTRY_POINT_SYMBOL, HostApi, OperationCallbacks,
    OperationKind, OperationRequest, PluginApi, Progress, ProgressUnit, Status, capability,
    operation,
};

#[test]
fn api_header_has_stable_c_layout() {
    assert_eq!(size_of::<ApiHeader>(), 8);
    assert_eq!(align_of::<ApiHeader>(), 4);
    assert_eq!(ABI_VERSION, 0);
    assert_eq!(ENTRY_POINT_SYMBOL, b"aardvark_plugin_entry_v0\0");
}

#[test]
fn abi_v0_layout_snapshot() {
    let pointer_size = size_of::<usize>();
    let pointer_align = align_of::<usize>();
    let wide_align = align_of::<u64>();
    assert_eq!(
        (size_of::<ByteSpan>(), align_of::<ByteSpan>()),
        (pointer_size * 2, pointer_align)
    );
    assert_eq!(
        (size_of::<Progress>(), align_of::<Progress>()),
        (24, wide_align)
    );
    assert_eq!(size_of::<Status>(), 4);
    assert_eq!(size_of::<OperationKind>(), 4);
    assert_eq!(size_of::<ProgressUnit>(), 4);
    assert_eq!(
        (
            size_of::<OperationRequest>(),
            align_of::<OperationRequest>()
        ),
        (
            if pointer_size == 8 { 32 } else { 24 },
            4.max(pointer_align)
        )
    );
    assert_eq!(
        (
            size_of::<OperationCallbacks>(),
            align_of::<OperationCallbacks>()
        ),
        (
            if pointer_size == 8 { 32 } else { 20 },
            pointer_align.max(4)
        )
    );
    assert_eq!(
        (size_of::<HostApi>(), align_of::<HostApi>()),
        (16, wide_align)
    );
    assert_eq!(
        (size_of::<PluginApi>(), align_of::<PluginApi>()),
        (
            if pointer_size == 8 { 64 } else { 40 },
            pointer_align.max(wide_align)
        )
    );
    assert_eq!(Status::RESOURCE_LIMIT.0, 7);
}

#[test]
fn sized_prefix_accepts_an_old_table_and_rejects_future_abi() {
    let old = ApiHeader {
        size: size_of::<ApiHeader>() as u32,
        abi_version: ABI_VERSION,
    };
    assert!(old.supports(size_of::<ApiHeader>() as u32));
    assert!(!old.supports(size_of::<PluginApi>() as u32));

    let future = ApiHeader {
        size: size_of::<PluginApi>() as u32,
        abi_version: ABI_VERSION + 1,
    };
    assert!(!future.supports(size_of::<ApiHeader>() as u32));
}

#[test]
fn checked_in_c_header_is_the_generated_contract_artifact() {
    assert_eq!(
        include_str!("../../../sdk/include/aardvark_plugin_v0.h"),
        include_str!(concat!(env!("OUT_DIR"), "/aardvark_plugin_v0.h"))
    );
}

#[test]
fn generated_operation_and_capability_metadata_is_complete() {
    assert_eq!(operation::METADATA.len(), 9);
    assert_eq!(
        operation::METADATA
            .iter()
            .map(|metadata| metadata.kind.0)
            .collect::<Vec<_>>(),
        (1..=9).collect::<Vec<_>>()
    );
    assert!(
        operation::METADATA
            .iter()
            .all(|metadata| metadata.payload_version == 0)
    );
    assert_eq!(capability::METADATA.len(), 8);
    for (name, bit) in capability::METADATA {
        assert_eq!(capability::from_manifest_name(name), Some(*bit));
        assert!(bit.is_power_of_two());
    }
}
