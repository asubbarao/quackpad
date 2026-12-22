-- Taking nested JSON apart one level at a time.
--
-- The data here is one row holding a list of categories; each category holds a
-- list of sections, and each section a list of questions. Put the cursor in
-- one statement, select it and press Cmd+Enter to look at that level. Nested
-- cells in the result grid open with Enter or a double-click.

CREATE OR REPLACE TEMP TABLE survey AS
SELECT * FROM (SELECT '{
  "categories": [
    {"id": "home", "name": "Home", "sections": [
      {"id": "kitchen", "label": "Kitchen", "entries": [
        {"id": "stove", "question": "Gas or electric?", "type": "choice", "options": ["gas", "electric"]},
        {"id": "seats", "question": "How many seats at the table?", "type": "number", "options": []}]},
      {"id": "garden", "label": "Garden", "entries": [
        {"id": "pond", "question": "Is there a pond for the ducks?", "type": "boolean", "options": []}]}]},
    {"id": "work", "name": "Work", "sections": [
      {"id": "desk", "label": "Desk", "entries": [
        {"id": "monitors", "question": "How many monitors?", "type": "number", "options": []}]}]}
  ]
}'::JSON AS doc) AS raw,
LATERAL (SELECT unnest(from_json(doc, '{
  "categories": [{"id": "VARCHAR", "name": "VARCHAR", "sections": [{
    "id": "VARCHAR", "label": "VARCHAR", "entries": [{
      "id": "VARCHAR", "question": "VARCHAR", "type": "VARCHAR", "options": ["VARCHAR"]}]}]}]
}'))) AS typed;

-- The whole document: one row, one nested cell. Open the cell to read it.
SELECT categories FROM survey;

-- Categories: one row per category.
SELECT c.category.id AS category_id,
       c.category.name AS category_name,
       length(c.category.sections) AS section_count
FROM survey AS p
CROSS JOIN UNNEST(p.categories) AS c(category)
ORDER BY category_id;

-- Sections: keep the parent category so the names stay meaningful.
SELECT c.category.id AS category_id,
       s.section.id AS section_id,
       s.section.label AS section_label,
       length(s.section.entries) AS entry_count
FROM survey AS p
CROSS JOIN UNNEST(p.categories) AS c(category)
CROSS JOIN UNNEST(c.category.sections) AS s(section)
ORDER BY category_id, section_id;

-- Questions across every section.
SELECT c.category.id AS category_id,
       s.section.id AS section_id,
       e.entry.id AS entry_id,
       e.entry.question,
       e.entry.type,
       e.entry.options
FROM survey AS p
CROSS JOIN UNNEST(p.categories) AS c(category)
CROSS JOIN UNNEST(c.category.sections) AS s(section)
CROSS JOIN UNNEST(s.section.entries) AS e(entry)
ORDER BY category_id, section_id, entry_id;
