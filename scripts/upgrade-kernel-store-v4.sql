-- Run against an offline copy with sqlite3 -bail. The runtime builds its
-- open-run index on the next open. The journal and its blobs stay byte exact.
PRAGMA synchronous = FULL;
PRAGMA fullfsync = ON;
BEGIN IMMEDIATE;

CREATE TEMP TABLE v4_store_guard (
    application_id INTEGER NOT NULL CHECK (application_id = 0x52554e4b),
    user_version INTEGER NOT NULL CHECK (user_version = 4),
    receipt_columns INTEGER NOT NULL CHECK (receipt_columns = 3),
    sequenced_columns INTEGER NOT NULL CHECK (sequenced_columns = 3)
);
INSERT INTO v4_store_guard
SELECT application_id, user_version,
       (SELECT count(*) FROM pragma_table_info('kernel_receipts')
        WHERE name IN ('receipt_id', 'tree', 'digest')),
       (SELECT count(*) FROM pragma_table_info('kernel_events')
        WHERE name IN ('sequence', 'tree'))
       + (SELECT count(*) FROM pragma_table_info('kernel_keys') WHERE name = 'sequence')
FROM pragma_application_id(), pragma_user_version();
DROP TABLE v4_store_guard;

PRAGMA user_version = 5;
COMMIT;
