-- pad_maintain.sql — DuckLake housekeeping for the pad catalog. Run on a
-- schedule on the system duck (cronjob extension), or by hand.
--
-- Snapshots are kept, all of them. One per logical op is the point: it is the
-- pad's audit log (author, message, changes) and its time machine, and a
-- snapshot is catalog rows, not a file. Nothing here expires anything.
--
-- What does need tending: the pad writes many tiny rows (a run per Cmd+Enter,
-- a version per save). DuckLake inlines those into the catalog instead of
-- writing a parquet file per snapshot; this flushes them to parquet and merges
-- small files so reads stay fast. Both are safe at any frequency — hourly is
-- fine, daily is enough.

LOAD ducklake;
ATTACH IF NOT EXISTS 'ducklake:~/.duck/pad.ducklake' AS pad;

BEGIN;
CALL ducklake_set_commit_message('pad', 'system', 'pad_maintain: flush inlined data');
CALL ducklake_flush_inlined_data('pad');
COMMIT;

CALL ducklake_merge_adjacent_files('pad');

-- what it left behind
SELECT count(*) AS snapshots, min(snapshot_time) AS oldest, max(snapshot_time) AS newest
FROM ducklake_snapshots('pad');
SELECT table_name, file_count, file_size_bytes, delete_file_count
FROM ducklake_table_info('pad');
