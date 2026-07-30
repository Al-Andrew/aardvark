/* @generated from crates/plugin-api/abi-v0.schema; do not edit. */
#ifndef AARDVARK_PLUGIN_V0_H
#define AARDVARK_PLUGIN_V0_H
#include <stddef.h>
#include <stdint.h>

#define AARDVARK_ABI_VERSION 0u
#define AARDVARK_PLUGIN_ENTRY "aardvark_plugin_entry_v0"

typedef uint64_t aardvark_operation_handle;

typedef int32_t aardvark_status;
#define AARDVARK_OK ((aardvark_status)0)
#define AARDVARK_INVALID_ARGUMENT ((aardvark_status)1)
#define AARDVARK_INCOMPATIBLE_ABI ((aardvark_status)2)
#define AARDVARK_UNSUPPORTED ((aardvark_status)3)
#define AARDVARK_CANCELLED ((aardvark_status)4)
#define AARDVARK_IO ((aardvark_status)5)
#define AARDVARK_CORRUPT_DATA ((aardvark_status)6)
#define AARDVARK_RESOURCE_LIMIT ((aardvark_status)7)
#define AARDVARK_PLUGIN_PANICKED ((aardvark_status)8)
#define AARDVARK_INTERNAL ((aardvark_status)9)

typedef uint32_t aardvark_operation_kind;
#define AARDVARK_ARCHIVE_BROWSE ((aardvark_operation_kind)1)
#define AARDVARK_ARCHIVE_EXTRACT ((aardvark_operation_kind)2)
#define AARDVARK_ARCHIVE_CREATE ((aardvark_operation_kind)3)
#define AARDVARK_LOCATION_CONNECT ((aardvark_operation_kind)4)
#define AARDVARK_LOCATION_BROWSE ((aardvark_operation_kind)5)
#define AARDVARK_LOCATION_DOWNLOAD ((aardvark_operation_kind)6)
#define AARDVARK_LOCATION_UPLOAD ((aardvark_operation_kind)7)
#define AARDVARK_LOCATION_RENAME ((aardvark_operation_kind)8)
#define AARDVARK_LOCATION_DELETE ((aardvark_operation_kind)9)

typedef uint32_t aardvark_progress_unit;
#define AARDVARK_PROGRESS_UNKNOWN ((aardvark_progress_unit)0)
#define AARDVARK_PROGRESS_BYTES ((aardvark_progress_unit)1)
#define AARDVARK_PROGRESS_ENTRIES ((aardvark_progress_unit)2)

#define AARDVARK_CAP_LOCATION_BROWSE (UINT64_C(1) << 0)
#define AARDVARK_CAP_ARCHIVE_BROWSE (UINT64_C(1) << 1)
#define AARDVARK_CAP_ARCHIVE_EXTRACT (UINT64_C(1) << 2)
#define AARDVARK_CAP_ARCHIVE_CREATE (UINT64_C(1) << 3)
#define AARDVARK_CAP_LOCATION_DOWNLOAD (UINT64_C(1) << 4)
#define AARDVARK_CAP_LOCATION_UPLOAD (UINT64_C(1) << 5)
#define AARDVARK_CAP_LOCATION_RENAME (UINT64_C(1) << 6)
#define AARDVARK_CAP_LOCATION_DELETE (UINT64_C(1) << 7)

typedef struct {
  uint32_t size;
  uint32_t abi_version;
} aardvark_api_header;

typedef struct {
  const uint8_t *ptr;
  size_t len;
} aardvark_byte_span;

typedef struct {
  uint64_t completed;
  uint64_t total;
  aardvark_progress_unit unit;
  uint32_t reserved;
} aardvark_progress;

typedef struct {
  aardvark_api_header header;
  aardvark_operation_kind kind;
  uint32_t payload_version;
  aardvark_byte_span payload;
} aardvark_operation_request;

typedef void (*aardvark_progress_callback)(
  void *, aardvark_operation_handle, aardvark_progress);
typedef void (*aardvark_completion_callback)(
  void *, aardvark_operation_handle, aardvark_status,
  aardvark_byte_span, aardvark_byte_span);

typedef struct {
  aardvark_api_header header;
  void *context;
  aardvark_progress_callback progress;
  aardvark_completion_callback complete;
} aardvark_operation_callbacks;

typedef struct {
  aardvark_api_header header;
  uint64_t reserved;
} aardvark_host_api;

typedef void (*aardvark_shutdown_fn)(void *);
typedef aardvark_status (*aardvark_start_operation_fn)(
  void *, const aardvark_operation_request *,
  const aardvark_operation_callbacks *, aardvark_operation_handle *);
typedef aardvark_status (*aardvark_cancel_operation_fn)(
  void *, aardvark_operation_handle);

typedef struct {
  aardvark_api_header header;
  aardvark_byte_span plugin_id;
  uint64_t capabilities;
  void *plugin_context;
  aardvark_shutdown_fn shutdown;
  aardvark_start_operation_fn start_operation;
  aardvark_cancel_operation_fn cancel_operation;
} aardvark_plugin_api;

#if defined(__cplusplus)
static_assert(sizeof(aardvark_status) == 4, "aardvark_status must be 32-bit");
static_assert(sizeof(aardvark_operation_kind) == 4, "aardvark_operation_kind must be 32-bit");
static_assert(sizeof(aardvark_progress_unit) == 4, "aardvark_progress_unit must be 32-bit");
#elif defined(__STDC_VERSION__) && __STDC_VERSION__ >= 201112L
_Static_assert(sizeof(aardvark_status) == 4, "aardvark_status must be 32-bit");
_Static_assert(sizeof(aardvark_operation_kind) == 4, "aardvark_operation_kind must be 32-bit");
_Static_assert(sizeof(aardvark_progress_unit) == 4, "aardvark_progress_unit must be 32-bit");
#endif

typedef const aardvark_plugin_api *(*aardvark_plugin_entry)(
  const aardvark_host_api *);
#endif
