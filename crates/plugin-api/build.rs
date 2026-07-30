use std::{env, fs, path::PathBuf};

#[derive(Debug)]
struct Capability<'a> {
    rust: &'a str,
    bit: u32,
    manifest: &'a str,
}

#[derive(Debug)]
struct Operation<'a> {
    rust: &'a str,
    value: u32,
    version: u32,
    interface: &'a str,
    fields: &'a str,
}

#[derive(Debug)]
struct Layout<'a> {
    rust: &'a str,
    c: &'a str,
    fields: Vec<LayoutField<'a>>,
}

#[derive(Debug)]
struct LayoutField<'a> {
    name: &'a str,
    kind: &'a str,
}

fn main() {
    println!("cargo:rerun-if-changed=abi-v0.schema");
    let schema = fs::read_to_string("abi-v0.schema").expect("read ABI v0 schema");
    let mut abi = None;
    let mut entry = None;
    let mut statuses = Vec::new();
    let mut progress = Vec::new();
    let mut capabilities = Vec::new();
    let mut operations = Vec::new();
    let mut layouts = Vec::new();

    for (index, raw_line) in schema.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let columns = line.split_whitespace().collect::<Vec<_>>();
        let invalid = || -> ! { panic!("invalid abi-v0.schema line {}: {line}", index + 1) };
        match columns.as_slice() {
            ["abi", version, symbol] => {
                abi = Some(version.parse::<u32>().unwrap_or_else(|_| invalid()));
                entry = Some(*symbol);
            }
            ["status", name, value] => {
                statuses.push((*name, value.parse::<i32>().unwrap_or_else(|_| invalid())))
            }
            ["progress", name, value] => {
                progress.push((*name, value.parse::<u32>().unwrap_or_else(|_| invalid())))
            }
            ["capability", rust, bit, manifest] => capabilities.push(Capability {
                rust,
                bit: bit.parse::<u32>().unwrap_or_else(|_| invalid()),
                manifest,
            }),
            ["operation", rust, value, version, interface, fields] => {
                operations.push(Operation {
                    rust,
                    value: value.parse::<u32>().unwrap_or_else(|_| invalid()),
                    version: version.parse::<u32>().unwrap_or_else(|_| invalid()),
                    interface,
                    fields,
                });
            }
            ["layout", rust, c, fields] => layouts.push(Layout {
                rust,
                c,
                fields: fields
                    .split(',')
                    .map(|field| {
                        let (name, kind) = field.split_once(':').unwrap_or_else(|| invalid());
                        LayoutField { name, kind }
                    })
                    .collect(),
            }),
            _ => invalid(),
        }
    }

    let abi = abi.expect("schema has ABI version");
    let entry = entry.expect("schema has entry symbol");
    assert_eq!(abi, 0, "this generator freezes ABI v0 only");
    assert_unique(
        statuses.iter().map(|(_, value)| i64::from(*value)),
        "status",
    );
    assert_unique(
        progress.iter().map(|(_, value)| i64::from(*value)),
        "progress",
    );
    assert_unique(
        capabilities.iter().map(|item| i64::from(item.bit)),
        "capability",
    );
    assert_unique(
        operations.iter().map(|item| i64::from(item.value)),
        "operation",
    );

    let rust = generate_rust(
        abi,
        entry,
        &statuses,
        &progress,
        &capabilities,
        &operations,
        &layouts,
    );
    let header = generate_header(
        abi,
        entry,
        &statuses,
        &progress,
        &capabilities,
        &operations,
        &layouts,
    );
    let output = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    fs::write(output.join("abi_v0_generated.rs"), rust).expect("write generated Rust ABI");
    fs::write(output.join("aardvark_plugin_v0.h"), header).expect("write generated C ABI");
}

fn assert_unique(values: impl Iterator<Item = i64>, category: &str) {
    let mut seen = std::collections::BTreeSet::new();
    for value in values {
        assert!(seen.insert(value), "duplicate {category} value {value}");
    }
}

fn generate_rust(
    abi: u32,
    entry: &str,
    statuses: &[(&str, i32)],
    progress: &[(&str, u32)],
    capabilities: &[Capability<'_>],
    operations: &[Operation<'_>],
    layouts: &[Layout<'_>],
) -> String {
    let mut out = format!(
        "// @generated from abi-v0.schema; do not edit.\n\
         pub const ABI_VERSION: u32 = {abi};\n\
         pub const ENTRY_POINT_SYMBOL: &[u8] = b\"{entry}\\0\";\n"
    );
    out.push_str("pub mod status_value {\n");
    for (name, value) in statuses {
        out.push_str(&format!("    pub const {name}: i32 = {value};\n"));
    }
    out.push_str("}\npub mod progress_value {\n");
    for (name, value) in progress {
        out.push_str(&format!("    pub const {name}: u32 = {value};\n"));
    }
    out.push_str("}\npub mod capability {\n");
    for capability in capabilities {
        out.push_str(&format!(
            "    pub const {}: u64 = 1 << {};\n",
            capability.rust, capability.bit
        ));
    }
    out.push_str("    pub const METADATA: &[(&str, u64)] = &[\n");
    for capability in capabilities {
        out.push_str(&format!(
            "        ({:?}, {}),\n",
            capability.manifest, capability.rust
        ));
    }
    out.push_str(
        "    ];\n\
         pub fn from_manifest_name(name: &str) -> Option<u64> {\n\
             METADATA.iter().find_map(|(candidate, bit)| (*candidate == name).then_some(*bit))\n\
         }\n\
         }\n",
    );
    out.push_str(
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n\
         pub enum FieldKind {\n\
             Utf8,\n\
             CommandText,\n\
             U16,\n\
             Security,\n\
             DataMode,\n\
             Credential,\n\
             Bytes,\n\
             RemotePath,\n\
             NativePath,\n\
             DeleteKind,\n\
         }\n\
         #[derive(Clone, Copy, Debug, Eq, PartialEq)]\n\
         pub struct FieldSchema {\n\
             pub name: &'static str,\n\
             pub kind: FieldKind,\n\
         }\n\
         #[derive(Clone, Copy, Debug, Eq, PartialEq)]\n\
         pub struct OperationMetadata {\n\
             pub kind: OperationKind,\n\
             pub payload_version: u32,\n\
             pub interface: &'static str,\n\
             pub fields: &'static [FieldSchema],\n\
         }\n\
         pub mod operation {\n\
             use super::{FieldKind, FieldSchema, OperationKind, OperationMetadata};\n",
    );
    for operation in operations {
        out.push_str(&format!(
            "    pub const {}: OperationKind = OperationKind({});\n",
            operation.rust, operation.value
        ));
    }
    out.push_str("    pub const METADATA: &[OperationMetadata] = &[\n");
    for operation in operations {
        let fields = operation
            .fields
            .split(',')
            .map(|field| {
                let (name, kind) = field
                    .split_once(':')
                    .expect("operation fields were parsed from the schema");
                format!(
                    "FieldSchema {{ name: {name:?}, kind: FieldKind::{} }}",
                    field_kind_variant(kind)
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!(
            "        OperationMetadata {{ kind: {}, payload_version: {}, interface: {:?}, fields: &[{}] }},\n",
            operation.rust, operation.version, operation.interface, fields
        ));
    }
    out.push_str(
        "    ];\n\
         pub fn metadata(kind: OperationKind) -> Option<&'static OperationMetadata> {\n\
             METADATA.iter().find(|metadata| metadata.kind == kind)\n\
         }\n\
         }\n",
    );
    out.push_str(
        "\n#[cfg(test)]\n\
         pub(crate) fn assert_generated_layouts() {\n\
             const fn align_up(value: usize, alignment: usize) -> usize {\n\
                 (value + alignment - 1) & !(alignment - 1)\n\
             }\n",
    );
    for layout in layouts {
        out.push_str(
            "    {\n        let mut offset = 0usize;\n        let mut max_alignment = 1usize;\n",
        );
        for field in &layout.fields {
            let rust_type = rust_layout_type(field.kind);
            out.push_str(&format!(
                "        let alignment = core::mem::align_of::<{rust_type}>();\n\
                         max_alignment = max_alignment.max(alignment);\n\
                         offset = align_up(offset, alignment);\n\
                         assert_eq!(core::mem::offset_of!({}, {}), offset, \"{}.{}\");\n\
                         offset += core::mem::size_of::<{rust_type}>();\n",
                layout.rust, field.name, layout.rust, field.name
            ));
        }
        out.push_str(&format!(
            "        assert_eq!(core::mem::align_of::<{}>(), max_alignment, \"{} alignment\");\n\
                     assert_eq!(core::mem::size_of::<{}>(), align_up(offset, max_alignment), \"{} size\");\n\
                 }}\n",
            layout.rust, layout.rust, layout.rust, layout.rust
        ));
    }
    out.push_str("}\n");
    out
}

fn field_kind_variant(kind: &str) -> &str {
    match kind {
        "utf8" => "Utf8",
        "command_text" => "CommandText",
        "u16" => "U16",
        "security" => "Security",
        "data_mode" => "DataMode",
        "credential" => "Credential",
        "bytes" => "Bytes",
        "remote_path" => "RemotePath",
        "native_path" => "NativePath",
        "delete_kind" => "DeleteKind",
        _ => panic!("unknown operation field kind {kind}"),
    }
}

fn generate_header(
    abi: u32,
    entry: &str,
    statuses: &[(&str, i32)],
    progress: &[(&str, u32)],
    capabilities: &[Capability<'_>],
    operations: &[Operation<'_>],
    layouts: &[Layout<'_>],
) -> String {
    let mut out = format!(
        "/* @generated from crates/plugin-api/abi-v0.schema; do not edit. */\n\
         #ifndef AARDVARK_PLUGIN_V0_H\n#define AARDVARK_PLUGIN_V0_H\n\
         #include <stddef.h>\n#include <stdint.h>\n\n\
         #define AARDVARK_ABI_VERSION {abi}u\n\
         #define AARDVARK_PLUGIN_ENTRY \"{entry}\"\n\n\
         typedef uint64_t aardvark_operation_handle;\n\n\
         typedef int32_t aardvark_status;\n"
    );
    for (name, value) in statuses {
        out.push_str(&format!(
            "#define AARDVARK_{name} ((aardvark_status){value})\n"
        ));
    }
    out.push_str("\ntypedef uint32_t aardvark_operation_kind;\n");
    for operation in operations {
        out.push_str(&format!(
            "#define AARDVARK_{} ((aardvark_operation_kind){})\n",
            operation.rust, operation.value
        ));
    }
    out.push_str("\ntypedef uint32_t aardvark_progress_unit;\n");
    for (name, value) in progress {
        out.push_str(&format!(
            "#define AARDVARK_PROGRESS_{name} ((aardvark_progress_unit){value})\n"
        ));
    }
    out.push('\n');
    for capability in capabilities {
        out.push_str(&format!(
            "#define AARDVARK_CAP_{} (UINT64_C(1) << {})\n",
            capability.rust, capability.bit
        ));
    }
    out.push('\n');
    for name in ["ApiHeader", "ByteSpan", "Progress", "OperationRequest"] {
        generate_c_layout(&mut out, find_layout(layouts, name));
    }
    out.push_str(
        "typedef void (*aardvark_progress_callback)(\n  void *, aardvark_operation_handle, aardvark_progress);\n\
         typedef void (*aardvark_completion_callback)(\n  void *, aardvark_operation_handle, aardvark_status,\n  aardvark_byte_span, aardvark_byte_span);\n\n",
    );
    for name in ["OperationCallbacks", "HostApi"] {
        generate_c_layout(&mut out, find_layout(layouts, name));
    }
    out.push_str(
        "typedef void (*aardvark_shutdown_fn)(void *);\n\
         typedef aardvark_status (*aardvark_start_operation_fn)(\n  void *, const aardvark_operation_request *,\n  const aardvark_operation_callbacks *, aardvark_operation_handle *);\n\
         typedef aardvark_status (*aardvark_cancel_operation_fn)(\n  void *, aardvark_operation_handle);\n\n",
    );
    generate_c_layout(&mut out, find_layout(layouts, "PluginApi"));
    out.push_str(
        "#if defined(__cplusplus)\n\
         static_assert(sizeof(aardvark_status) == 4, \"aardvark_status must be 32-bit\");\n\
         static_assert(sizeof(aardvark_operation_kind) == 4, \"aardvark_operation_kind must be 32-bit\");\n\
         static_assert(sizeof(aardvark_progress_unit) == 4, \"aardvark_progress_unit must be 32-bit\");\n\
         #elif defined(__STDC_VERSION__) && __STDC_VERSION__ >= 201112L\n\
         _Static_assert(sizeof(aardvark_status) == 4, \"aardvark_status must be 32-bit\");\n\
         _Static_assert(sizeof(aardvark_operation_kind) == 4, \"aardvark_operation_kind must be 32-bit\");\n\
         _Static_assert(sizeof(aardvark_progress_unit) == 4, \"aardvark_progress_unit must be 32-bit\");\n\
         #endif\n\n\
         typedef const aardvark_plugin_api *(*aardvark_plugin_entry)(\n  const aardvark_host_api *);\n\
         #endif\n",
    );
    out
}

fn find_layout<'a>(layouts: &'a [Layout<'a>], name: &str) -> &'a Layout<'a> {
    layouts
        .iter()
        .find(|layout| layout.rust == name)
        .unwrap_or_else(|| panic!("missing {name} layout"))
}

fn generate_c_layout(out: &mut String, layout: &Layout<'_>) {
    out.push_str("typedef struct {\n");
    for field in &layout.fields {
        out.push_str("  ");
        let c_type = c_layout_type(field.kind);
        out.push_str(c_type);
        if !c_type.ends_with('*') {
            out.push(' ');
        }
        out.push_str(field.name.trim_start_matches('_'));
        out.push_str(";\n");
    }
    out.push_str("} ");
    out.push_str(layout.c);
    out.push_str(";\n\n");
}

fn rust_layout_type(kind: &str) -> &str {
    match kind {
        "u32" => "u32",
        "u64" => "u64",
        "usize" => "usize",
        "const_u8_ptr" => "*const u8",
        "void_ptr" => "*mut core::ffi::c_void",
        "ApiHeader" => "ApiHeader",
        "ByteSpan" => "ByteSpan",
        "operation_kind" => "OperationKind",
        "progress_unit" => "ProgressUnit",
        "progress_callback" => "Option<ProgressCallback>",
        "completion_callback" => "Option<CompletionCallback>",
        "shutdown_fn" => "Option<ShutdownFn>",
        "start_operation_fn" => "Option<StartOperationFn>",
        "cancel_operation_fn" => "Option<CancelOperationFn>",
        _ => panic!("unknown Rust layout type {kind}"),
    }
}

fn c_layout_type(kind: &str) -> &str {
    match kind {
        "u32" => "uint32_t",
        "u64" => "uint64_t",
        "usize" => "size_t",
        "const_u8_ptr" => "const uint8_t *",
        "void_ptr" => "void *",
        "ApiHeader" => "aardvark_api_header",
        "ByteSpan" => "aardvark_byte_span",
        "operation_kind" => "aardvark_operation_kind",
        "progress_unit" => "aardvark_progress_unit",
        "progress_callback" => "aardvark_progress_callback",
        "completion_callback" => "aardvark_completion_callback",
        "shutdown_fn" => "aardvark_shutdown_fn",
        "start_operation_fn" => "aardvark_start_operation_fn",
        "cancel_operation_fn" => "aardvark_cancel_operation_fn",
        _ => panic!("unknown C layout type {kind}"),
    }
}
