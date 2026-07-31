use std::path::PathBuf;

use super::typed::{
    ArchiveEntry, ArchiveEntryKind, ArchiveRequest, ArchiveResult, Credential, DataMode,
    DeleteKind, LocationConnection, LocationEntry, LocationEntryKind, LocationRequest,
    LocationResult, MAX_PAYLOAD_BYTES, OperationResult, Request, Security,
};
use super::{RawRequest, wire};
use aardvark_plugin_api::{FieldKind, OperationKind, Status, operation};

#[test]
fn archive_browse_request_round_trips_through_the_public_typed_seam() {
    let archive = PathBuf::from("backup.tar.gz");
    let request = Request::Archive(ArchiveRequest::Browse {
        archive: archive.clone(),
    });

    let raw = request.to_raw().unwrap();
    let decoded = Request::from_raw(raw).unwrap();

    assert_eq!(decoded, request);
}

#[cfg(unix)]
#[test]
fn archive_request_preserves_non_utf8_native_paths() {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};

    let archive = PathBuf::from(OsString::from_vec(b"backup-\xff.tar".to_vec()));
    let request = Request::Archive(ArchiveRequest::Browse {
        archive: archive.clone(),
    });

    let decoded = Request::from_raw(request.to_raw().unwrap()).unwrap();

    assert_eq!(decoded, request);
}

#[test]
fn location_and_archive_requests_round_trip_as_typed_values() {
    let connection = LocationConnection {
        host: "files.example.test".into(),
        port: 2121,
        security: Security::ExplicitTls,
        mode: DataMode::Active,
        username: "alice".into(),
        password: "secret".into(),
        additional_trust_root: vec![0x30, 0x82],
    };
    let requests = [
        Request::Location(LocationRequest::Connect {
            connection: connection.clone(),
        }),
        Request::Location(LocationRequest::Browse {
            connection: connection.clone(),
            path: "/incoming".into(),
        }),
        Request::Location(LocationRequest::Download {
            connection: connection.clone(),
            remote: "/incoming/report".into(),
            local: PathBuf::from("report"),
        }),
        Request::Location(LocationRequest::Upload {
            connection: connection.clone(),
            local: PathBuf::from("report"),
            remote: "/outgoing/report".into(),
        }),
        Request::Location(LocationRequest::Rename {
            connection: connection.clone(),
            from: "/old".into(),
            to: "/new".into(),
        }),
        Request::Location(LocationRequest::Delete {
            connection,
            path: "/old".into(),
            kind: DeleteKind::Directory,
        }),
        Request::Archive(ArchiveRequest::Extract {
            archive: "backup.zip".into(),
            destination: "restored".into(),
        }),
        Request::Archive(ArchiveRequest::Create {
            source: "source".into(),
            archive: "backup.7z".into(),
        }),
    ];

    for request in requests {
        assert_eq!(
            Request::from_raw(request.to_raw().unwrap()).unwrap(),
            request
        );
    }
}

#[test]
fn typed_results_round_trip_for_every_result_shape() {
    let connection = LocationConnection {
        host: "localhost".into(),
        port: 21,
        security: Security::Plain,
        mode: DataMode::Passive,
        username: "guest".into(),
        password: "guest".into(),
        additional_trust_root: Vec::new(),
    };
    let cases = [
        (
            Request::Location(LocationRequest::Connect {
                connection: connection.clone(),
            }),
            OperationResult::Location(LocationResult::Connected {
                display_name: "FTP (UNENCRYPTED)".into(),
            }),
        ),
        (
            Request::Location(LocationRequest::Browse {
                connection,
                path: "/".into(),
            }),
            OperationResult::Location(LocationResult::Browse {
                entries: vec!["report.txt".into(), "photos".into()],
            }),
        ),
        (
            Request::Archive(ArchiveRequest::Browse {
                archive: "backup.zip".into(),
            }),
            OperationResult::Archive(ArchiveResult::Browse {
                entries: vec![ArchiveEntry {
                    path: "photos/cat.jpg".into(),
                    kind: ArchiveEntryKind::File,
                    size: 42,
                }],
            }),
        ),
        (
            Request::Archive(ArchiveRequest::Extract {
                archive: "backup.zip".into(),
                destination: "output".into(),
            }),
            OperationResult::Archive(ArchiveResult::Completed),
        ),
    ];

    for (request, result) in cases {
        let raw = result.to_raw().unwrap();
        assert_eq!(OperationResult::from_raw(&request, raw).unwrap(), result);
    }
}

#[test]
fn typed_translation_preserves_the_frozen_location_v0_bytes() {
    let request = Request::Location(LocationRequest::Connect {
        connection: LocationConnection {
            host: "x".into(),
            port: 21,
            security: Security::Plain,
            mode: DataMode::Passive,
            username: "u".into(),
            password: "p".into(),
            additional_trust_root: Vec::new(),
        },
    });
    let expected = vec![
        7, 0, 0, 0, // field count
        1, 0, 0, 0, b'x', // host
        2, 0, 0, 0, b'2', b'1', // decimal port
        3, 0, 0, 0, b'f', b't', b'p', // scheme
        7, 0, 0, 0, b'p', b'a', b's', b's', b'i', b'v', b'e', // data mode
        1, 0, 0, 0, b'u', // username
        1, 0, 0, 0, b'p', // password
        0, 0, 0, 0, // optional trust root
    ];

    let raw = request.to_raw().unwrap();

    assert_eq!(raw.kind.0, 4);
    assert_eq!(raw.payload_version, 0);
    assert_eq!(raw.payload, expected);
    assert_eq!(Request::from_raw(raw).unwrap(), request);
}

#[test]
fn location_v1_browse_round_trips_typed_entry_triples_without_changing_v0() {
    let request = Request::Location(LocationRequest::BrowseEntries {
        connection: LocationConnection {
            host: "x".into(),
            port: 21,
            security: Security::Plain,
            mode: DataMode::Passive,
            username: "u".into(),
            password: "p".into(),
            additional_trust_root: Vec::new(),
        },
        path: "nested".into(),
    });
    let result = OperationResult::Location(LocationResult::BrowseEntries {
        entries: vec![
            LocationEntry {
                name: "report with spaces.txt".into(),
                kind: LocationEntryKind::File,
                size: 42,
            },
            LocationEntry {
                name: "folder".into(),
                kind: LocationEntryKind::Directory,
                size: 0,
            },
        ],
    });

    let raw = request.to_raw().unwrap();
    assert_eq!(raw.kind, OperationKind::LOCATION_BROWSE);
    assert_eq!(raw.payload_version, 1);
    assert_eq!(Request::from_raw(raw).unwrap(), request);
    let payload = result.to_raw().unwrap();
    assert_eq!(
        OperationResult::from_raw(&request, payload).unwrap(),
        result
    );
}

#[test]
fn location_v1_rejects_malformed_entry_triples_as_a_structured_failure() {
    let request = Request::Location(LocationRequest::BrowseEntries {
        connection: LocationConnection {
            host: "x".into(),
            port: 21,
            security: Security::Plain,
            mode: DataMode::Passive,
            username: "u".into(),
            password: "p".into(),
            additional_trust_root: Vec::new(),
        },
        path: String::new(),
    });
    let malformed = wire::encode(&[b"name", &[0]]).unwrap();

    let error = OperationResult::from_raw(&request, malformed).unwrap_err();

    assert_eq!(error.status(), Status::INVALID_ARGUMENT);
    assert_eq!(
        error.to_string(),
        "location browse result fields must form entry triples"
    );
}

#[test]
fn translation_failures_have_stable_statuses_and_diagnostics() {
    let unsupported_version = Request::from_raw(RawRequest {
        kind: OperationKind::ARCHIVE_BROWSE,
        payload_version: 1,
        payload: Vec::new(),
    })
    .unwrap_err();
    assert_eq!(unsupported_version.status(), Status::UNSUPPORTED);
    assert_eq!(
        unsupported_version.to_string(),
        "unsupported native-plugin payload version"
    );

    let malformed = Request::from_raw(RawRequest {
        kind: OperationKind::ARCHIVE_BROWSE,
        payload_version: 0,
        payload: vec![1, 0, 0],
    })
    .unwrap_err();
    assert_eq!(malformed.status(), Status::INVALID_ARGUMENT);
    assert_eq!(malformed.to_string(), "truncated request");

    let unsupported_operation = Request::from_raw(RawRequest {
        kind: OperationKind(65_536),
        payload_version: 0,
        payload: vec![0, 0, 0, 0],
    })
    .unwrap_err();
    assert_eq!(unsupported_operation.status(), Status::UNSUPPORTED);
    assert_eq!(
        unsupported_operation.to_string(),
        "unsupported native-plugin operation"
    );

    let oversized = Request::from_raw(RawRequest {
        kind: OperationKind::ARCHIVE_BROWSE,
        payload_version: 0,
        payload: vec![0; MAX_PAYLOAD_BYTES + 1],
    })
    .unwrap_err();
    assert_eq!(oversized.status(), Status::RESOURCE_LIMIT);
    assert_eq!(
        oversized.to_string(),
        "native-plugin payload exceeds 16 MiB limit"
    );

    let browse = Request::Archive(ArchiveRequest::Browse {
        archive: "backup.zip".into(),
    });
    let malformed_result = OperationResult::from_raw(&browse, vec![1, 0, 0]).unwrap_err();
    assert_eq!(malformed_result.status(), Status::INVALID_ARGUMENT);
    assert_eq!(malformed_result.to_string(), "truncated request");

    let oversized_result =
        OperationResult::from_raw(&browse, vec![0; MAX_PAYLOAD_BYTES + 1]).unwrap_err();
    assert_eq!(oversized_result.status(), Status::RESOURCE_LIMIT);
    assert_eq!(
        oversized_result.to_string(),
        "native-plugin payload exceeds 16 MiB limit"
    );
}

#[test]
fn unsupported_operation_takes_precedence_over_payload_validation() {
    for payload in [vec![1, 0, 0], vec![0; MAX_PAYLOAD_BYTES + 1]] {
        let error = Request::from_raw(RawRequest {
            kind: OperationKind(65_536),
            payload_version: 0,
            payload,
        })
        .unwrap_err();

        assert_eq!(error.status(), Status::UNSUPPORTED);
        assert_eq!(error.to_string(), "unsupported native-plugin operation");
    }
}

#[test]
fn malformed_payload_is_rejected_for_every_frozen_v0_operation() {
    for metadata in operation::METADATA {
        let error = Request::from_raw(RawRequest {
            kind: metadata.kind,
            payload_version: metadata.payload_version,
            payload: vec![0, 0, 0, 0],
        })
        .unwrap_err();

        assert_eq!(error.status(), Status::INVALID_ARGUMENT, "{metadata:?}");
        assert!(
            error.to_string().contains("payload requires"),
            "{metadata:?}: {error}"
        );
    }
}

#[test]
fn schema_field_kinds_drive_validation_for_every_frozen_v0_operation() {
    for metadata in operation::METADATA {
        for (invalid_index, invalid_schema) in metadata.fields.iter().enumerate() {
            let Some(invalid) = invalid_field(invalid_schema.kind) else {
                continue;
            };
            let mut fields = metadata
                .fields
                .iter()
                .map(|schema| valid_field(schema.kind))
                .collect::<Vec<_>>();
            fields[invalid_index] = invalid;
            let refs = fields.iter().map(Vec::as_slice).collect::<Vec<_>>();
            let error = Request::from_raw(RawRequest {
                kind: metadata.kind,
                payload_version: metadata.payload_version,
                payload: wire::encode(&refs).unwrap(),
            })
            .unwrap_err();

            assert_eq!(
                error.status(),
                Status::INVALID_ARGUMENT,
                "{metadata:?} field {invalid_index}: {error}"
            );
        }
    }
}

fn valid_field(kind: FieldKind) -> Vec<u8> {
    match kind {
        FieldKind::Utf8 | FieldKind::CommandText => b"x".to_vec(),
        FieldKind::U16 => b"21".to_vec(),
        FieldKind::Security => b"ftp".to_vec(),
        FieldKind::DataMode => b"passive".to_vec(),
        FieldKind::Credential => b"u".to_vec(),
        FieldKind::Bytes => Vec::new(),
        FieldKind::RemotePath => b"/".to_vec(),
        FieldKind::NativePath => valid_native_field(),
        FieldKind::DeleteKind => b"file".to_vec(),
    }
}

fn invalid_field(kind: FieldKind) -> Option<Vec<u8>> {
    match kind {
        FieldKind::Utf8 => Some(vec![0xff]),
        FieldKind::CommandText | FieldKind::Credential | FieldKind::RemotePath => {
            Some(b"\n".to_vec())
        }
        FieldKind::U16 | FieldKind::Security | FieldKind::DataMode | FieldKind::DeleteKind => {
            Some(b"invalid".to_vec())
        }
        FieldKind::Bytes => None,
        FieldKind::NativePath => Some(vec![0, 0]),
    }
}

#[cfg(unix)]
fn valid_native_field() -> Vec<u8> {
    vec![b'n', 0xff]
}

#[cfg(windows)]
fn valid_native_field() -> Vec<u8> {
    vec![b'n', 0, 0, 0xd8]
}

#[test]
fn oversized_typed_request_is_rejected_before_encoding() {
    let request = Request::Location(LocationRequest::Browse {
        connection: LocationConnection {
            host: "localhost".into(),
            port: 21,
            security: Security::Plain,
            mode: DataMode::Passive,
            username: "guest".into(),
            password: "guest".into(),
            additional_trust_root: Vec::new(),
        },
        path: "x".repeat(MAX_PAYLOAD_BYTES),
    });

    let error = request.to_raw().unwrap_err();

    assert_eq!(error.status(), Status::RESOURCE_LIMIT);
    assert_eq!(
        error.to_string(),
        "native-plugin payload exceeds 16 MiB limit"
    );
}

#[test]
fn oversized_typed_result_is_rejected_before_encoding() {
    let result = OperationResult::Location(LocationResult::Connected {
        display_name: "x".repeat(MAX_PAYLOAD_BYTES),
    });

    let error = result.to_raw().unwrap_err();

    assert_eq!(error.status(), Status::RESOURCE_LIMIT);
    assert_eq!(
        error.to_string(),
        "native-plugin payload exceeds 16 MiB limit"
    );
}

#[test]
fn connection_debug_output_redacts_credentials() {
    let connection = LocationConnection {
        host: "localhost".into(),
        port: 21,
        security: Security::Plain,
        mode: DataMode::Passive,
        username: "guest".into(),
        password: "do-not-log-this".into(),
        additional_trust_root: Vec::new(),
    };

    let debug = format!("{connection:?}");

    assert!(!debug.contains("guest"));
    assert!(!debug.contains("do-not-log-this"));
    assert_eq!(debug.matches("<redacted>").count(), 2);
}

#[test]
fn credential_values_are_zeroized_on_drop_and_can_be_cleared() {
    fn assert_zeroize_on_drop<T: zeroize::ZeroizeOnDrop>() {}
    assert_zeroize_on_drop::<Credential>();

    let mut credential = Credential::from("sensitive");
    zeroize::Zeroize::zeroize(&mut credential);
    assert_eq!(credential.as_str(), "");
}

#[test]
fn malformed_location_payload_does_not_report_credentials() {
    let raw = Request::Location(LocationRequest::Browse {
        connection: LocationConnection {
            host: "localhost".into(),
            port: 21,
            security: Security::Plain,
            mode: DataMode::Passive,
            username: "sensitive-user".into(),
            password: "sensitive-password".into(),
            additional_trust_root: Vec::new(),
        },
        path: "/contains\nnewline".into(),
    })
    .to_raw()
    .unwrap_err();

    let diagnostic = raw.to_string();
    assert!(!diagnostic.contains("sensitive-user"));
    assert!(!diagnostic.contains("sensitive-password"));
}

#[test]
fn every_typed_request_preserves_its_frozen_v0_fixture() {
    let connection = LocationConnection {
        host: "x".into(),
        port: 21,
        security: Security::Plain,
        mode: DataMode::Passive,
        username: "u".into(),
        password: "p".into(),
        additional_trust_root: Vec::new(),
    };
    let connection_fields = vec![
        b"x".to_vec(),
        b"21".to_vec(),
        b"ftp".to_vec(),
        b"passive".to_vec(),
        b"u".to_vec(),
        b"p".to_vec(),
        Vec::new(),
    ];
    let (native_local, local_bytes) = frozen_native_path(b'l', 0xff, 0xd800);
    let (native_archive, archive_bytes) = frozen_native_path(b'a', 0xff, 0xd801);
    let (native_destination, destination_bytes) = frozen_native_path(b'd', 0xfe, 0xd802);
    let (native_source, source_bytes) = frozen_native_path(b's', 0xfd, 0xd803);
    let fixtures = vec![
        (
            Request::Location(LocationRequest::Connect {
                connection: connection.clone(),
            }),
            4,
            frozen_payload(&connection_fields),
        ),
        (
            Request::Location(LocationRequest::Browse {
                connection: connection.clone(),
                path: "/b".into(),
            }),
            5,
            frozen_payload(&with_fields(&connection_fields, &[b"/b".to_vec()])),
        ),
        (
            Request::Location(LocationRequest::Download {
                connection: connection.clone(),
                remote: "/r".into(),
                local: native_local.clone(),
            }),
            6,
            frozen_payload(&with_fields(
                &connection_fields,
                &[b"/r".to_vec(), local_bytes.clone()],
            )),
        ),
        (
            Request::Location(LocationRequest::Upload {
                connection: connection.clone(),
                local: native_local,
                remote: "/r".into(),
            }),
            7,
            frozen_payload(&with_fields(
                &connection_fields,
                &[local_bytes, b"/r".to_vec()],
            )),
        ),
        (
            Request::Location(LocationRequest::Rename {
                connection: connection.clone(),
                from: "/a".into(),
                to: "/b".into(),
            }),
            8,
            frozen_payload(&with_fields(
                &connection_fields,
                &[b"/a".to_vec(), b"/b".to_vec()],
            )),
        ),
        (
            Request::Location(LocationRequest::Delete {
                connection,
                path: "/a".into(),
                kind: DeleteKind::Directory,
            }),
            9,
            frozen_payload(&with_fields(
                &connection_fields,
                &[b"/a".to_vec(), b"directory".to_vec()],
            )),
        ),
        (
            Request::Archive(ArchiveRequest::Browse {
                archive: native_archive.clone(),
            }),
            1,
            frozen_payload(std::slice::from_ref(&archive_bytes)),
        ),
        (
            Request::Archive(ArchiveRequest::Extract {
                archive: native_archive.clone(),
                destination: native_destination,
            }),
            2,
            frozen_payload(&[archive_bytes.clone(), destination_bytes]),
        ),
        (
            Request::Archive(ArchiveRequest::Create {
                source: native_source,
                archive: native_archive,
            }),
            3,
            frozen_payload(&[source_bytes, archive_bytes]),
        ),
    ];

    let mut fixture_kinds = fixtures
        .iter()
        .map(|(_, kind, _)| *kind)
        .collect::<Vec<_>>();
    fixture_kinds.sort_unstable();
    assert_eq!(
        fixture_kinds,
        operation::METADATA
            .iter()
            .map(|metadata| metadata.kind.0)
            .collect::<Vec<_>>()
    );
    for (request, kind, payload) in fixtures {
        let raw = request.to_raw().unwrap();
        assert_eq!(raw.kind.0, kind);
        assert_eq!(raw.payload_version, 0);
        assert_eq!(raw.payload, payload);
        assert_eq!(
            Request::from_raw(RawRequest {
                kind: OperationKind(kind),
                payload_version: 0,
                payload,
            })
            .unwrap(),
            request
        );
    }
}

fn with_fields(prefix: &[Vec<u8>], suffix: &[Vec<u8>]) -> Vec<Vec<u8>> {
    prefix.iter().chain(suffix).cloned().collect()
}

fn frozen_payload(fields: &[Vec<u8>]) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&(fields.len() as u32).to_le_bytes());
    for field in fields {
        payload.extend_from_slice(&(field.len() as u32).to_le_bytes());
        payload.extend_from_slice(field);
    }
    payload
}

#[cfg(unix)]
fn frozen_native_path(
    ascii: u8,
    unix_non_unicode: u8,
    _windows_non_unicode: u16,
) -> (PathBuf, Vec<u8>) {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};

    let bytes = vec![ascii, unix_non_unicode];
    (PathBuf::from(OsString::from_vec(bytes.clone())), bytes)
}

#[cfg(windows)]
fn frozen_native_path(
    ascii: u8,
    _unix_non_unicode: u8,
    windows_non_unicode: u16,
) -> (PathBuf, Vec<u8>) {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};

    let wide = [u16::from(ascii), windows_non_unicode];
    (
        PathBuf::from(OsString::from_wide(&wide)),
        wide.into_iter().flat_map(u16::to_le_bytes).collect(),
    )
}

#[cfg(unix)]
#[test]
fn every_typed_result_shape_preserves_its_frozen_v0_fixture() {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};

    let connection = LocationConnection {
        host: "x".into(),
        port: 21,
        security: Security::Plain,
        mode: DataMode::Passive,
        username: "u".into(),
        password: "p".into(),
        additional_trust_root: Vec::new(),
    };
    let fixtures = vec![
        (
            Request::Location(LocationRequest::Connect {
                connection: connection.clone(),
            }),
            OperationResult::Location(LocationResult::Connected {
                display_name: "ok".into(),
            }),
            vec![1, 0, 0, 0, 2, 0, 0, 0, b'o', b'k'],
        ),
        (
            Request::Location(LocationRequest::Browse {
                connection: connection.clone(),
                path: "/".into(),
            }),
            OperationResult::Location(LocationResult::Browse {
                entries: vec!["a".into(), "bc".into()],
            }),
            vec![2, 0, 0, 0, 1, 0, 0, 0, b'a', 2, 0, 0, 0, b'b', b'c'],
        ),
        (
            Request::Location(LocationRequest::Delete {
                connection,
                path: "/a".into(),
                kind: DeleteKind::File,
            }),
            OperationResult::Location(LocationResult::Completed),
            vec![0, 0, 0, 0],
        ),
        (
            Request::Archive(ArchiveRequest::Browse {
                archive: "a".into(),
            }),
            OperationResult::Archive(ArchiveResult::Browse {
                entries: vec![ArchiveEntry {
                    path: PathBuf::from(OsString::from_vec(vec![b'p', 0xff])),
                    kind: ArchiveEntryKind::File,
                    size: 42,
                }],
            }),
            vec![
                3, 0, 0, 0, // three fields
                2, 0, 0, 0, b'p', 0xff, // native path
                1, 0, 0, 0, 0, // file kind
                8, 0, 0, 0, 42, 0, 0, 0, 0, 0, 0, 0, // size
            ],
        ),
        (
            Request::Archive(ArchiveRequest::Create {
                source: "s".into(),
                archive: "a".into(),
            }),
            OperationResult::Archive(ArchiveResult::Completed),
            Vec::new(),
        ),
    ];

    for (request, result, payload) in fixtures {
        assert_eq!(result.to_raw().unwrap(), payload);
        assert_eq!(
            OperationResult::from_raw(&request, payload).unwrap(),
            result
        );
    }
}

#[cfg(windows)]
#[test]
fn request_preserves_native_windows_wide_paths() {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};

    let archive = PathBuf::from(OsString::from_wide(&[
        b'C' as u16,
        b':' as u16,
        b'\\' as u16,
        0xd800,
    ]));
    let request = Request::Archive(ArchiveRequest::Browse { archive });

    assert_eq!(
        Request::from_raw(request.to_raw().unwrap()).unwrap(),
        request
    );
}

#[cfg(windows)]
#[test]
fn frozen_v0_fixture_preserves_non_unicode_windows_path_units() {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};

    let archive = PathBuf::from(OsString::from_wide(&[b'a' as u16, 0xd800]));
    let request = Request::Archive(ArchiveRequest::Browse {
        archive: archive.clone(),
    });
    let payload = vec![1, 0, 0, 0, 4, 0, 0, 0, b'a', 0, 0, 0xd8];

    assert_eq!(request.to_raw().unwrap().payload, payload);
    assert_eq!(
        Request::from_raw(RawRequest {
            kind: OperationKind::ARCHIVE_BROWSE,
            payload_version: 0,
            payload,
        })
        .unwrap(),
        request
    );
}
