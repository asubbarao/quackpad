-- pad_maintain.sql — DuckLake housekeeping for the pad catalog. Run on a
-- schedule on the system duck (cronjob extension, nightly), or by hand.
--
-- The pad writes many tiny rows (a run per Cmd+Enter, a version per save).
-- DuckLake inlines those into the catalog instead of writing a parquet file
-- per snapshot; this flushes them to parquet, merges small files, and expires
-- snapshots older than the time-travel window. Expiring a snapshot removes the
-- ability to read the catalog AT that point — it removes no pad rows: every
-- version, run and message is still a row in its table.
--
-- Window: 30 days. Change the interval in the two calls below together.

LOAD ducklake;
ATTACH IF NOT EXISTS 'ducklake:~/.duck/pad.ducklake' AS pad;

BEGIN;
CALL ducklake_set_commit_message('pad', 'system', 'pad_maintain: flush inlined data');
CALL ducklake_flush_inlined_data('pad');
COMMIT;

CALL ducklake_merge_adjacent_files('pad');
CALL ducklake_expire_snapshots('pad', older_than => now() - INTERVAL 30 DAY);
CALL ducklake_cleanup_old_files('pad', older_than => now() - INTERVAL 30 DAY);

-- what it left behind
SELECT count(*) AS snapshots, min(snapshot_time) AS oldest, max(snapshot_time) AS newest
FROM ducklake_snapshots('pad');
SELECT table_name, file_count, file_size_bytes, delete_file_count
FROM ducklake_table_info('pad');
