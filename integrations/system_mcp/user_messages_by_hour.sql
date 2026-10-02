-- Full user messages, in chronological order, grouped into UTC hours.
-- read_conversations() discovers its supported sources without a path override.
WITH messages AS (
    SELECT *, try_cast(timestamp AS TIMESTAMPTZ) AS message_at
    FROM read_conversations()
    WHERE message_role = 'user'
      AND length(message_content) BETWEEN 50 AND 1000
)
SELECT
    date_trunc('hour', message_at) AS hour,
    array_agg(struct_pack(
        source := source,
        session_id := session_id,
        "timestamp" := timestamp,
        file_name := file_name,
        line_number := line_number,
        message := message_content
    ) ORDER BY message_at, source, session_id, file_name, line_number) AS messages
FROM messages
GROUP BY hour
ORDER BY hour;
