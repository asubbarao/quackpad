-- profile.json is one row with categories STRUCT[]. Unnest one level at a time.
-- Select one statement and Cmd+Enter to inspect that level.

-- One recursive UNNEST expands the category list and category structs into columns.
-- DuckDB leaves each category's sections list nested; open its cell to inspect it.
SELECT unnest(categories, recursive := true)
FROM read_json('/Users/aloksubbarao/inframe/platform/backend/app/services/account_profile/profile.json');

-- Categories: one row per category.
SELECT c.category.id AS category_id,
       c.category.name AS category_name,
       c.category.description,
       length(c.category.sections) AS section_count
FROM read_json('/Users/aloksubbarao/inframe/platform/backend/app/services/account_profile/profile.json') AS p
CROSS JOIN UNNEST(p.categories) AS c(category)
ORDER BY category_id;

-- Sections: retain the parent category so names stay meaningful.
SELECT c.category.id AS category_id,
       s.section.id AS section_id,
       s.section.label AS section_label,
       s.section.description,
       length(s.section.entries) AS entry_count
FROM read_json('/Users/aloksubbarao/inframe/platform/backend/app/services/account_profile/profile.json') AS p
CROSS JOIN UNNEST(p.categories) AS c(category)
CROSS JOIN UNNEST(c.category.sections) AS s(section)
ORDER BY category_id, section_id;

-- Entries/questions across every section.
SELECT c.category.id AS category_id,
       s.section.id AS section_id,
       e.entry.id AS entry_id,
       e.entry.kind,
       e.entry.label,
       e.entry.question,
       e.entry.type,
       e.entry.description,
       e.entry.options,
       coalesce(length(e.entry.fields), 0) AS field_count
FROM read_json('/Users/aloksubbarao/inframe/platform/backend/app/services/account_profile/profile.json') AS p
CROSS JOIN UNNEST(p.categories) AS c(category)
CROSS JOIN UNNEST(c.category.sections) AS s(section)
CROSS JOIN UNNEST(s.section.entries) AS e(entry)
ORDER BY category_id, section_id, entry_id;

-- Fields inside compound entries.
SELECT c.category.id AS category_id,
       s.section.id AS section_id,
       e.entry.id AS entry_id,
       f.field.id AS field_id,
       f.field.label,
       f.field.question,
       f.field.type,
       f.field.description,
       f.field.paths,
       f.field.constraint,
       f.field.depends_on
FROM read_json('/Users/aloksubbarao/inframe/platform/backend/app/services/account_profile/profile.json') AS p
CROSS JOIN UNNEST(p.categories) AS c(category)
CROSS JOIN UNNEST(c.category.sections) AS s(section)
CROSS JOIN UNNEST(s.section.entries) AS e(entry)
CROSS JOIN UNNEST(e.entry.fields) AS f(field)
ORDER BY category_id, section_id, entry_id, field_id;
