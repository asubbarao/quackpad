-- Run against the reviewed agent_data build. The reader discovers its sources.
-- DUCKSTACK_USER_MESSAGES is a new private directory for this export.
COPY (
    WITH batch AS (SELECT uuidv7()::VARCHAR AS signature),
    messages AS MATERIALIZED (
        SELECT * FROM read_conversations() WHERE message_role = 'user'
    )
    SELECT
        'user_messages' AS type,
        batch.signature,
        [format('{}|gpt-6-astra', batch.signature)] AS agent_signature,
        'SELECT * FROM read_conversations() WHERE message_role = ''user''' AS query_was_ran,
        messages AS query_result,
        'Complete user records; no source, path, date, or length filter.' AS agent_notes,
        current_timestamp AS ts
    FROM messages CROSS JOIN batch
) TO (getenv('DUCKSTACK_USER_MESSAGES'))
    (FORMAT PARQUET, PARTITION_BY (type, signature), COMPRESSION ZSTD, OVERWRITE_OR_IGNORE);
