CREATE TABLE snapshot (
    capture_duration_nanos UBIGINT NOT NULL,
    clock UTINYINT NOT NULL,
    ticks_per_second UBIGINT,
    total_events UBIGINT NOT NULL,
    lost_events UBIGINT NOT NULL
);

CREATE TABLE recording_policies (
    class UTINYINT NOT NULL,
    enabled BOOLEAN NOT NULL,
    capture_backtraces BOOLEAN NOT NULL,
    event_sampling UBIGINT NOT NULL
);

CREATE TABLE threads (
    thread_id UBIGINT NOT NULL,
    name VARCHAR NOT NULL,
    total_events UBIGINT NOT NULL,
    lost_events UBIGINT NOT NULL
);

-- Event indices are source positions. The non-unique indexes are added after
-- bulk ingestion in the same transaction.
CREATE TABLE general (
    event_index UBIGINT NOT NULL,
    thread_id UBIGINT NOT NULL,
    sequence UBIGINT NOT NULL,
    timestamp_ticks UBIGINT NOT NULL,
    class UTINYINT NOT NULL,
    kind UTINYINT NOT NULL,
    payload_kind UTINYINT NOT NULL,
    stack_id UBIGINT,
    object_id UBIGINT NOT NULL,
    measurement UBIGINT
);

CREATE TABLE cache (
    event_index UBIGINT NOT NULL,
    thread_id UBIGINT NOT NULL,
    sequence UBIGINT NOT NULL,
    timestamp_ticks UBIGINT NOT NULL,
    class UTINYINT NOT NULL,
    kind UTINYINT NOT NULL,
    payload_kind UTINYINT NOT NULL,
    stack_id UBIGINT,
    object_id UBIGINT NOT NULL,
    measurement UBIGINT
);

CREATE TABLE allocations (
    event_index UBIGINT NOT NULL,
    thread_id UBIGINT NOT NULL,
    sequence UBIGINT NOT NULL,
    timestamp_ticks UBIGINT NOT NULL,
    class UTINYINT NOT NULL,
    kind UTINYINT NOT NULL,
    payload_kind UTINYINT NOT NULL,
    stack_id UBIGINT,
    allocation_id UBIGINT NOT NULL,
    allocation_event_thread_id UBIGINT,
    heap_id UBIGINT NOT NULL,
    heap_kind UTINYINT NOT NULL,
    freed_after_heap_release BOOLEAN,
    address UBIGINT,
    size_bytes UBIGINT,
    alignment_bytes UBIGINT NOT NULL,
    old_address UBIGINT,
    new_address UBIGINT,
    old_size_bytes UBIGINT,
    new_size_bytes UBIGINT
);

CREATE TABLE runtime (
    event_index UBIGINT NOT NULL,
    thread_id UBIGINT NOT NULL,
    sequence UBIGINT NOT NULL,
    timestamp_ticks UBIGINT NOT NULL,
    class UTINYINT NOT NULL,
    kind UTINYINT NOT NULL,
    payload_kind UTINYINT NOT NULL,
    stack_id UBIGINT,
    runtime_id UBIGINT NOT NULL,
    worker_id UBIGINT,
    subject_id UBIGINT NOT NULL,
    related_id UBIGINT NOT NULL,
    runtime_value_0 UBIGINT NOT NULL,
    runtime_value_1 UBIGINT NOT NULL
);

CREATE TABLE io (
    event_index UBIGINT NOT NULL,
    thread_id UBIGINT NOT NULL,
    sequence UBIGINT NOT NULL,
    timestamp_ticks UBIGINT NOT NULL,
    class UTINYINT NOT NULL,
    kind UTINYINT NOT NULL,
    payload_kind UTINYINT NOT NULL,
    stack_id UBIGINT,
    io_operation_id UBIGINT NOT NULL,
    io_resource_id UBIGINT NOT NULL,
    io_buffer_id UBIGINT,
    io_requested_bytes UBIGINT NOT NULL,
    io_completed_bytes UBIGINT NOT NULL,
    io_buffer_len UBIGINT NOT NULL,
    io_buffer_span_count UINTEGER NOT NULL,
    io_resource_kind UTINYINT NOT NULL,
    io_outcome UTINYINT NOT NULL
);

CREATE TABLE frames (
    stack_id UBIGINT NOT NULL,
    frame_index UBIGINT NOT NULL,
    address UBIGINT NOT NULL
);

CREATE TABLE symbols (
    address UBIGINT NOT NULL,
    name VARCHAR,
    filename VARCHAR,
    line UINTEGER,
    "column" UINTEGER
);

CREATE TABLE sources (
    source_id UBIGINT NOT NULL,
    name VARCHAR NOT NULL,
    schema_version USMALLINT NOT NULL,
    data BLOB NOT NULL
);

CREATE TABLE enum_values (
    family VARCHAR NOT NULL,
    code UTINYINT NOT NULL,
    name VARCHAR NOT NULL,
    caption VARCHAR NOT NULL
);
