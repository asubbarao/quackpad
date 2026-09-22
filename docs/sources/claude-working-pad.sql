-- -- u2500u2500 BLOCK 1 u2014 duck_tails: ~/personal as relations (staged by Claude, session_015cxaprmCiUk2GzBFvahBSn) u2500u2500
-- -- Runs on the `dev` Quack server (passthrough), so the extension was installed there.
-- --# leave instructions for me on lines starting with --# ; I read the page back with scripts/quackpad page
-- INSTALL duck_tails FROM community; LOAD duck_tails;

-- -- every commit
-- FROM git_log('/Users/aloksubbarao/personal');

-- -- u2500u2500 BLOCK 2 u2014 the tree at HEAD, text files only u2500u2500
-- SELECT file_path, file_ext, size_bytes, blob_hash
-- FROM git_tree('/Users/aloksubbarao/personal')
-- WHERE kind = 'file' AND is_text
-- ORDER BY size_bytes DESC;

-- -- u2500u2500 BLOCK 3 u2014 read every file's text in one relation (git_read_each takes a column; git_read does not) u2500u2500
-- SELECT t.file_path, length(r.text) AS chars, left(r.text, 120) AS head
-- FROM git_tree('/Users/aloksubbarao/personal') t,
--      LATERAL git_read_each(t.git_uri) r
-- WHERE t.kind = 'file' AND t.is_text
-- ORDER BY 1;

-- -- u2500u2500 BLOCK 4 u2014 which magazine take mentions what u2500u2500
-- SELECT t.file_path,
--        count(*) FILTER (WHERE contains(l, 'quack'))     AS quack,
--        count(*) FILTER (WHERE contains(l, 'signature')) AS signature,
--        count(*) FILTER (WHERE contains(l, 'DataGrip'))  AS datagrip
-- FROM git_tree('/Users/aloksubbarao/personal') t,
--      LATERAL git_read_each(t.git_uri) r,
--      LATERAL unnest(string_split(r.text, chr(10))) AS u(l)
-- WHERE t.file_ext = '.md'
-- GROUP BY 1 ORDER BY 1;

-- -- u2500u2500 BLOCK 5 u2014 your earlier lines, untouched u2500u2500
-- install pdf from community;
-- load pdf;


-- --# do read from ~/Documents/*.pdf 




install agent_data from community; load agent_data; --# add "overweighted" autocomplete for `in`-> INSTALL <firstext> (make very easy to install from then it should autoload ;)
with data as (
FROM (describe (from read_conversations()))
)
select * from data  --SHIFT + CMD + DOWN need to snapdown, just like SHIFTCMD UP highlights all to top. --# but with DOWN it actually highlights i poasted in ur chat
--it should probably spinup quackpi, and then create a route. some kinda rule to create a route. If every agent on this machine does :memory: LOAD install quackapi; install quack; 
--then they should all bande able to e.g same port for 9449. Everyone, however, gets e.g. uniqueid CREATE ROUTE 
--# another picture showing u that ducklake not used, however, shows up in the autocomplete. 
--# we will want weighted autocomplete. 

--#we should definitely use the ollama maybe to host the in-quackapad, if i cmdK what repos to  do x json it can say json_schema/jsonata
--# but i need to be able to generally hit any remote controol, claude, code, etc. see, everyone can have their own quackapi is the beautify. 
--# if all of us are localhost; then we can all hit 9449 and as long as we have CREATE ROUTE <username/agent_type||hostfs select pwd()>

install hostfs from community; load hostfs;

select * from cd(pwd())

select * from lsr(pwd(),) --# autocorrect disappare
from ls  --# how can we see all of this, and autocomplete it in a way. 
--if im on that ls, and e.g. hit tab, or ctrl+L or something to expand, i mean really I want a equivalent SELECT <columns(*)> from ls() if I tab that I get the below raedy in query. 
--# see the new pics so really what I need is a navigator for that
--also would be suuuuuuper cool if you can cmdV and paste imgs here, or if you had copyed the result it woudl surrong in a commentblok. 

--#would be nice if we can 
/* lsr(path, depth, skip_permission_denied)	List files in a directory recursively. Defaults to no depth limit and the current directory.	path (optional): Directory path (String), default is pwd
depth (optional): default is -1, which is no limit (Integer)
skip_permission_denied (optional): default is true */
--#have that level of detail. Also if i want to load, install pdf, maybe if i `p` it shows up rite, if I then tab twice, it autocomplete the load to that repo. 
select * From read_pdf('~/Documents/**/Duck*.pdf') --if we can have path autofinding that would be insanely good like in ipython, it completes ur paths. 

select * From read_pdf_words('~/Documents/**/Duck*.pdf') --lulz yeah i dont know how to read the pdf really, i need help on that btw. 


select 1; --# I would want to either have agent 'curate' for me, or if I thought this query was really impressive. I want to be able to highlight it, 
--# ctrl+S or something -> popups a modal to leave notes; cuts the query out; saves it in ducklake somewhere. maybe atag, idk, but usually 
--# it means really good queryi want to save for later. 

--#This shoould also easily have the chromebridge, conduit, etc. from this I should be able to easily FROM chrome_windows join chrome_tabs using... 
--# if it ever takes off, propbably people will want to save adn share them. ITs liek infinity X jupyter notebook. 
--# like jupyter notebook ppl like bc refer to prev cells

with data1 as (select 'this is data1' as colchars), data2 as (select *, 'this is data2' as label  from lateral query_table('data1'))
select * From data2 --# dont understand wtf this is or how it work

--# we def need no selection = run the curr row stmt



/*
Scalar Functions
All path functions like is_dir(path) return NULL if the path does not exist!

Function	Description	Parameters
pwd()	Get the current working directory.	None
path_separator()	Get the path separator for the current OS.	None
is_file(path)	Check if the given path is a file.	path: File path (String)
is_dir(path)	Check if the given path is a directory.	path: Directory path (String)
file_name(path)	Get the file name from the path.	path: File path (String)
file_extension(path)	Get the file extension from the path.	path: File path (String)
file_size(path)	Get the size of the file (in bytes).	path: File path (String)
file_last_modified(path)	Get the last modified time of the file.	path: File path (String)
absolute_path(path)	Get the absolute path of the file or directory.	path: File path (String)
path_exists(path)	Check if the given path exists.	path: File or directory path (String)
path_type(path)	Determine the type of the path (file or directory).	path: File or directory path (String)
path_split(path)	Split the path into by the path separator.	path: File or directory path (String)
hsize(bytes)	Format file size into a human-readable form (e.g., KB, MB).	bytes: Number of bytes (Integer)/*


--#get the whole thing there super up the autocmoplete. 
--Like we need a bit more contorl over it - e.g. it always pops up. maybe ctrlT pops up the tbls/views, ctrlL opops up ext, something else etc pragams, settings, 
--#this is a canvas right. At this point, for this one I could consider myself done. I might want a ctrl+S or 'save before discard?'
--# an ollama will then like idk , maybe file tix (later on we can add) for the agents, or maybe it just reviews all qu3ries, copys somewhere; or simplpy save this to a copy (thisfile) to ./quackpad.parquet

--# memory or real or paruqet here or there should not diff; all things should ducklake anyway. i suppose its nice to left off/continue, that should be doable. 
--# but ya if we can have a thing like `hostfs.` thats too pythony, but i would expect seing hostfs.ls, ... all scalarfuncs etc
--# we do want way to 
--# now maybe i am too lazy



 --# need 2 funcs for this program. "it's an Agents' world we just live in it" 
-- if i highlighted a section, and (just for example capslock+`\`)  it should either thru th eprogram, or whatever remote-control, etc , hit up an agent for help. 
-- or cursor-like is highlight, ctrlK "claude can u make this same for all the tables in the infoschema/can u fix this/can u do x" 
--  its almost like using remotecontorl, or simply using the quackapi, to be able to talk to whatever claude, codex, anyone. u should be able to spinup from here too a new chat kinda thing /cli whatever
-- but from agent_data() we have the 'truth' to create a unique route for every session. even subagent can have. lmk if makes sense. 
-- summarize (from read_conversations()); 

-- select * from read_conversations() limit 10

-- u2500u2500 BLOCK 6 u2014 every table on dev with its row count, biggest first (staged by claude:session_015cxaprmCiUk2GzBFvahBSn) u2500u2500
-- ran on target dev: 8 tables, 10 ms; biggest is _setup_settings_history (3,508 rows)
SELECT database_name, schema_name, table_name, estimated_size AS rows
FROM duckdb_tables()
WHERE NOT internal
ORDER BY estimated_size DESC
LIMIT 50;
--# u2705 claude:015cxaprm u00b7 the pad is live: this line came in through POST /pad/save
