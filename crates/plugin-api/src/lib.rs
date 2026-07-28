#![no_std]

//! Stable declarations shared by Aardvark and native plugins.
//!
//! This crate contains only C-compatible data. Safe Rust wrappers and plugin
//! loading belong in separate crates when those boundaries are needed.

/// The pre-1.0 plugin ABI version.
pub const ABI_VERSION: u32 = 0;

/// The versioned symbol exported by an ABI v0 native plugin.
pub const ENTRY_POINT_SYMBOL: &[u8] = b"aardvark_plugin_entry_v0\0";

/// Prefix for every append-only ABI function table.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(C)]
pub struct ApiHeader {
    /// Total table size in bytes, including this header.
    pub size: u32,
    /// ABI version implemented by the table.
    pub abi_version: u32,
}
