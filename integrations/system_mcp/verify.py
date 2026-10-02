"""Exercise the real native service in an isolated review directory.

No launchd, client configuration, installed extension, or existing lake is changed.
Run with uv run --with mcp==2.2.0 verify.py --extension /absolute/native/artifact.
"""
from __future__ import annotations

import argparse
import asyncio
import hashlib
import json
import traceback
import os
from pathlib import Path
import secrets
import shlex
import shutil
import socket
import subprocess
import time
from urllib.error import HTTPError
from urllib.request import Request, urlopen

HERE = Path(__file__).resolve().parent


def sha256(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def request(url, payload=None, headers=None):
    data = None if payload is None else json.dumps(payload).encode()
    req = Request(url, data=data, headers={"Content-Type": "application/json",
                  "Accept": "application/json, text/event-stream", **(headers or {})})
    try:
        with urlopen(req, timeout=60) as response:
            return response.status, response.read().decode()
    except HTTPError as error:
        return error.code, error.read().decode()


class Service:
    def __init__(self, root, extension, base_port, agent_data_extension=None):
        self.root = root.resolve()
        self.root.mkdir(parents=True, exist_ok=True)
        self.cli = shutil.which("duckdb")
        assert self.cli, "DuckDB CLI is required"
        self.ports = [base_port + i for i in range(3)]
        self.url = f"http://127.0.0.1:{self.ports[2]}/mcp"
        self.env = dict(os.environ, QUACK_TOKEN=secrets.token_hex(32),
                        DUCKSTACK_QUACK_PORT=str(self.ports[0]),
                        DUCKSTACK_API_PORT=str(self.ports[1]),
                        DUCKSTACK_MCP_PORT=str(self.ports[2]),
                        DUCKSTACK_MEMORY_LIMIT="2GiB",
                        DUCKSTACK_SCAN_ROOT=str(self.root / 'fixtures'),
                        DUCKSTACK_CONTRACT_DIRECTORY=str(HERE),
                        DUCKSTACK_EXTENSION_DIRECTORY=str(self.root / "extensions"))
        fixture_files = {
            'top.txt': 'alpha\nβeta\n',
            "quote's.txt": 'apostrophe path\n',
            'data.csv': 'name,n\none,1\ntwo,2\n',
            'data.json': '[{"name":"one","n":1}]\n',
            'broken.json': '{not valid JSON}\n',
            'docs/readme.md': '# Fixture\n\nMarkdown body.\n',
            'docs/settings.yaml': 'name: fixture\nenabled: true\n',
            'node_modules/forbidden.txt': 'must never be dispatched\n',
            'docs/.git/forbidden.txt': 'must never be dispatched\n',
        }
        for name, content in fixture_files.items():
            path = self.root / 'fixtures' / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content)
        names = ['ducklake', 'quack', 'quackapi', 'duckdb_mcp', 'agent_data',
                 'shellfs', 'http_client', 'fts', 'vss', 'hostfs', 'read_lines',
                 'markdown', 'yaml', 'webbed', 'duck_tails']
        inventory = json.loads(subprocess.check_output([
            self.cli, '-no-init', ':memory:', '-json', '-c',
            "SELECT extension_name,install_path,extension_version FROM duckdb_extensions() "
            "WHERE extension_name IN (" + ','.join("'" + n + "'" for n in names) + ")"], text=True))
        dest = self.root / 'extensions/v1.5.5/osx_arm64'
        dest.mkdir(parents=True, exist_ok=True)
        for row in inventory:
            source = Path(row['install_path'])
            if row['extension_name'] == 'duckdb_mcp':
                source = Path(extension)
            if row['extension_name'] == 'agent_data' and agent_data_extension:
                source = Path(agent_data_extension)
            assert source.is_file(), str(source)
            target = dest / (row['extension_name'] + '.duckdb_extension')
            shutil.copy2(source, target)
            row['installed_reference_version'] = row.pop('extension_version')
            row.update(artifact=str(target), sha256=sha256(target))
        assert {row['extension_name'] for row in inventory} == set(names)
        (self.root / 'artifacts.json').write_text(json.dumps(inventory, indent=2))
        (self.root / 'candidate.json').write_text(json.dumps({
            'setup_sql_sha256': sha256(HERE / 'setup.sql'),
            'verification_script_sha256': sha256(HERE / 'verify.py'),
            'duckdb_executable': self.cli, 'duckdb_sha256': sha256(self.cli),
            'mcp_sdk': '2.2.0', 'ports': self.ports,
            'database': 'ducklake:' + str(self.root / 'catalog.ducklake'),
        }, indent=2))
        self.process = None
        self.log = None
        self.sequence = 0

    def start(self):
        for port in self.ports:
            with socket.socket() as probe:
                probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
                probe.bind(('127.0.0.1', port))
        self.log = (self.root / 'service.log').open('a')
        self.process = subprocess.Popen([
            self.cli, '-no-init', '-unsigned', 'ducklake:' + str(self.root / 'catalog.ducklake'),
            '-bail', '-f', str(HERE / 'setup.sql')], cwd=self.root, env=self.env,
            stdin=subprocess.DEVNULL, stdout=self.log, stderr=self.log)
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            if self.process.poll() is not None:
                raise RuntimeError((self.root / 'service.log').read_text())
            try:
                status, _ = request(self.url.replace('/mcp', '/health'))
                if status == 200:
                    return
            except OSError:
                pass
            time.sleep(.1)
        raise RuntimeError('service did not become ready; see service.log')

    def stop(self, force=False):
        if self.process and self.process.poll() is None:
            self.process.kill() if force else self.process.terminate()
            try:
                self.process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait(timeout=5)
                raise AssertionError('SIGTERM did not stop the review service within five seconds; cleanup used SIGKILL')
        if self.log:
            self.log.close()

    def call(self, name, sql):
        self.sequence += 1
        status, text = request(self.url, {"jsonrpc": "2.0", "id": self.sequence,
            "method": "tools/call", "params": {"name": name, "arguments": {
                'statement' if name == 'execute' else 'sql': sql}}})
        body = json.loads(text)
        assert status == 200 and 'error' not in body, text
        result = body['result']
        self.last_tool_result = result
        assert not result.get('isError'), result
        content = next(item['text'] for item in result['content'] if item['type'] == 'text')
        return json.loads(content)


def rows(value):
    if isinstance(value, list):
        return value
    return value['rows']


async def sdk_roundtrip(url):
    from mcp import ClientSession
    from mcp.client.streamable_http import streamable_http_client
    async with streamable_http_client(url) as streams:
        read, write = streams[:2]
        async with ClientSession(read, write) as session:
            initialized = await session.initialize()
            tools = await session.list_tools()
            assert {t.name for t in tools.tools} == {'query', 'execute'}
            result = await session.call_tool('query', {'sql': 'SELECT 42 AS sdk_answer'})
            assert not result.is_error, result
            parsed = json.loads(result.content[0].text)
            assert rows(parsed) == [{'sdk_answer': 42}], parsed
            resources = await session.list_resources()
            uris = {str(resource.uri) for resource in resources.resources}
            expected = {
                'duckstack://self-dispatch/declarative_ls.sql': HERE / 'declarative_ls.sql',
                'duckstack://self-dispatch/declarative_discover.sql': HERE / 'declarative_discover.sql',
                'duckstack://self-dispatch/declarative_pipeline.sql': HERE / 'declarative_pipeline.sql',
                'duckstack://self-dispatch/SKILL.md': HERE / 'skills/self-dispatch/SKILL.md',
            }
            assert set(expected) <= uris, uris
            for uri, path in expected.items():
                resource = await session.read_resource(uri)
                assert resource.contents[0].text == path.read_text(), uri
            prompts = await session.list_prompts()
            assert 'self-dispatch' in {prompt.name for prompt in prompts.prompts}, prompts
            prompt = await session.get_prompt('self-dispatch', {})
            assert prompt.messages[0].content.text == (HERE / 'skills/self-dispatch/SKILL.md').read_text(), prompt
            fetched = await session.read_resource('duckstack://self-dispatch/declarative_ls.sql')
            executed = await session.call_tool('query', {'sql': fetched.contents[0].text})
            assert not executed.is_error, executed
            receipts = rows(json.loads(executed.content[0].text))[0]['arr']
            assert {row['stage'] for row in receipts} == {'root', 'child'}, receipts
            assert all(row['status'] == 200 for row in receipts), receipts
            return {'protocol': initialized.protocol_version, 'answer': rows(parsed),
                    'resources': sorted(uris), 'prompt': 'self-dispatch', 'executed_resource_receipts': receipts}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--extension', type=Path, required=True)
    parser.add_argument('--agent-data-extension', type=Path)
    parser.add_argument('--output', type=Path, default=HERE / '.review/current')
    parser.add_argument('--base-port', type=int, default=19494)
    args = parser.parse_args()
    assert not (args.output / 'catalog.ducklake').exists(), 'use a new output directory for each verification'
    service = Service(args.output, args.extension, args.base_port, args.agent_data_extension)
    evidence = []

    def check(name, run):
        try:
            result = run()
            evidence.append({'check': name, 'ok': True, 'evidence': result})
            print('PASS', name, flush=True)
        except Exception as error:
            evidence.append({'check': name, 'ok': False, 'error': str(error),
                             'traceback': ''.join(traceback.format_exception(error))})
            print('FAIL', name, str(error)[:400], flush=True)

    def equal_rows(sql, expected, tool='query'):
        actual = rows(service.call(tool, sql))
        assert actual == expected, {'expected': expected, 'actual': actual}
        return actual

    def cap_metadata(sql, expected_limit):
        decoded = service.call('query', sql)
        actual = decoded.get('applied_limit') if isinstance(decoded, dict) else None
        assert actual == expected_limit, decoded
        return {'applied_limit': actual, 'raw_tool_result': service.last_tool_result}

    try:
        service.start()
        def loaded_build():
            actual = rows(service.call('query', "SELECT extension_name,extension_version,install_path,loaded FROM duckdb_extensions() WHERE extension_name='duckdb_mcp'"))
            assert actual[0]['loaded'] is True, actual
            path = Path(actual[0]['install_path'])
            assert path.resolve() == (service.root / 'extensions/v1.5.5/osx_arm64/duckdb_mcp.duckdb_extension').resolve(), actual
            assert sha256(path) == sha256(args.extension), actual
            return actual
        check('running native artifact equals reviewed build', loaded_build)
        check('actual MCP SDK initialize/list/call', lambda: asyncio.run(sdk_roundtrip(service.url)))
        check('plain read', lambda: equal_rows('SELECT 42 AS answer', [{'answer': 42}]))
        check('outer default limit', lambda: equal_rows('SELECT range AS n FROM range(105)', [{'n': n} for n in range(100)]))
        check('explicit limit preserved', lambda: equal_rows('SELECT range AS n FROM range(105) LIMIT 103;', [{'n': n} for n in range(103)]))
        check('LIMIT 0 preserved', lambda: equal_rows('SELECT 1 AS n LIMIT 0;', []))
        check('implicit cap is disclosed', lambda: cap_metadata('SELECT range AS n FROM range(105)', 100))
        check('explicit limit is not reported as implicit', lambda: cap_metadata('SELECT range AS n FROM range(105) LIMIT 103', None))
        check('LIMIT 0 is not reported as implicit', lambda: cap_metadata('SELECT 1 AS n LIMIT 0', None))
        check('nested limit is not outer limit', lambda: equal_rows('WITH x AS (SELECT 1 LIMIT 1) SELECT range AS n FROM range(105), x', [{'n': n} for n in range(100)]))
        check('comments are not limit clauses', lambda: equal_rows("SELECT range AS n FROM range(105) -- LIMIT 1\n;", [{'n': n} for n in range(100)]))
        for tool in ('query', 'execute'):
            check(tool + ' OFFSET without LIMIT still capped', lambda tool=tool: equal_rows('SELECT range AS n FROM range(105) OFFSET 2', [{'n': n} for n in range(2, 102)], tool))
            check(tool + ' fixed arrays remain JSON', lambda tool=tool: equal_rows("SELECT array_value(1,2,3) AS a, {'nested': array_value('x',NULL)} AS b", [{'a':[1,2,3], 'b': {'nested':['x',None]}}], tool))
        check('execute SELECT has same default limit', lambda: equal_rows('SELECT range AS n FROM range(105)', [{'n': n} for n in range(100)], 'execute'))
        check('nested values remain JSON', lambda: equal_rows("SELECT [{'text':'a\nb', 'n':NULL}, {'text':'quoted \" text','n':7}] AS messages", [{'messages': [{'text':'a\nb','n':None},{'text':'quoted " text','n':7}]}]))
        check('DDL on the lake', lambda: service.call('execute', 'CREATE TABLE acceptance (id INTEGER, value VARCHAR)'))
        check('insert', lambda: service.call('execute', "INSERT INTO acceptance VALUES (1, 'before'), (2, 'delete')"))
        check('update', lambda: service.call('execute', "UPDATE acceptance SET value='after' WHERE id=1"))
        check('execute returns SELECT rows', lambda: equal_rows("SELECT 'full result' AS value", [{'value':'full result'}], 'execute'))
        check('delete', lambda: service.call('execute', 'DELETE FROM acceptance WHERE id=2'))
        check('write visible on next MCP connection', lambda: equal_rows('FROM acceptance ORDER BY id', [{'id':1,'value':'after'}]))
        check('shellfs pipeline', lambda: equal_rows("FROM read_csv('printf ''value\\nterminal-ok\\n'' |', auto_detect := false, header := true, columns := {'value':'VARCHAR'}, delim := ',', quote := '\"')", [{'value':'terminal-ok'}]))

        def shell_once():
            receipt = service.root / 'shellfs-invocations.txt'
            command = "printf 'ran\\n' >> " + shlex.quote(str(receipt)) + "; printf 'value\\nterminal-ok\\n' |"
            sql = "FROM read_csv('" + command.replace("'", "''") + "', auto_detect := false, header := true, columns := {'value':'VARCHAR'}, delim := ',', quote := '\"')"
            equal_rows(sql, [{'value':'terminal-ok'}])
            assert receipt.read_text() == 'ran\n', receipt.read_text()
            return {'invocation_receipt': receipt.read_text()}
        check('shellfs is not prepared/executed twice', shell_once)

        def rejects_without_writing():
            try:
                service.call('execute', "INSERT INTO acceptance VALUES (99, 'must not run'); SELECT 1")
            except AssertionError as error:
                assert 'exactly one' in str(error).lower(), str(error)
            else:
                raise AssertionError('multi-statement execute was accepted')
            return equal_rows('FROM acceptance WHERE id=99', [])
        check('multi-statement rejection precedes writes', rejects_without_writing)

        def quack():
            query = "LOAD quack; FROM quack_query('quack:127.0.0.1:" + str(service.ports[0]) + "', 'FROM acceptance ORDER BY id', token := getenv('QUACK_TOKEN'));"
            actual = json.loads(subprocess.check_output([service.cli, '-no-init', ':memory:', '-json', '-bail', '-c', query], env=service.env, text=True))
            assert actual == [{'id':1,'value':'after'}], actual
            return actual
        check('Quack reads same committed lake data', quack)

        def dispatch(size):
            sql = """WITH inputs AS (
            SELECT range AS input_id, format('SELECT {} AS answer', range) AS q FROM range(SIZE)),
            fired AS (SELECT array_agg(struct_pack(input_id := input_id, q := q, response := http_post_form(
            format('http://127.0.0.1:{}/sql', getenv('DUCKSTACK_API_PORT')),
            MAP{}, MAP{'sql':q})) ORDER BY input_id) AS arr FROM inputs)
            SELECT item.input_id AS input_id, item.q AS q,
            item.response.status::INTEGER AS status, item.response.body AS body
            FROM fired CROSS JOIN UNNEST(arr) WITH ORDINALITY AS response(item, position)
            ORDER BY position LIMIT SIZE""".replace('SIZE', str(size))
            actual = rows(service.call('query', sql))
            assert [row['input_id'] for row in actual] == list(range(size)), actual
            assert all(row['status'] == 200 for row in actual), actual
            for row, answer in zip(actual, range(size)):
                body = json.loads(row['body'])
                assert body == [{'answer':answer}], actual
            return {'sql': sql, 'receipts': actual}
        for size in (1, 2, 257):
            check(f'array barrier and CROSS JOIN UNNEST: {size} statements', lambda size=size: dispatch(size))

        def mixed_dispatch():
            nested = """WITH inputs AS (SELECT 'SELECT 73 AS nested_answer' AS q),
            fired AS MATERIALIZED (SELECT array_agg(http_post_form(
              format('http://127.0.0.1:{}/sql', getenv('DUCKSTACK_API_PORT')),
              MAP{}, MAP{'sql': q})) AS arr FROM inputs)
            SELECT item.status::INTEGER AS status, item->>'body' AS body
            FROM fired CROSS JOIN UNNEST(arr) AS receipt(item)"""
            statements = [
                'SELECT 42 AS answer',
                "CREATE TABLE dispatch_writes (n INTEGER); INSERT INTO dispatch_writes VALUES (1), (2); UPDATE dispatch_writes SET n=3 WHERE n=2; DELETE FROM dispatch_writes WHERE n=1; SELECT n FROM dispatch_writes",
                nested,
                'SELECT * FROM deliberately_missing_dispatch_table',
            ]
            values = ','.join(f"({i}, '" + sql.replace("'", "''") + "')" for i, sql in enumerate(statements))
            sql = """WITH inputs(input_id,q) AS (VALUES """ + values + """),
            fired AS MATERIALIZED (SELECT array_agg(struct_pack(
              input_id := input_id, sql := q, response := http_post_form(
              format('http://127.0.0.1:{}/sql', getenv('DUCKSTACK_API_PORT')),
              MAP{}, MAP{'sql':q})) ORDER BY input_id) AS arr FROM inputs),
            receipts AS (SELECT item FROM fired CROSS JOIN UNNEST(arr) AS receipt(item))
            SELECT array_agg(item ORDER BY item.input_id) AS arr FROM receipts"""
            receipts = rows(service.call('query', sql))[0]['arr']
            assert [row['input_id'] for row in receipts] == [0,1,2,3], receipts
            responses = [row['response'] for row in receipts]
            assert [int(row['status']) for row in responses[:3]] == [200,200,200], receipts
            assert json.loads(responses[0]['body']) == [{'answer':42}], receipts
            assert json.loads(responses[1]['body']) == [{'n':3}], receipts
            inner = json.loads(responses[2]['body'])
            assert len(inner) == 1 and inner[0]['status'] == 200, inner
            assert json.loads(inner[0]['body']) == [{'nested_answer':73}], inner
            assert int(responses[3]['status']) != 200 and responses[3]['body'], receipts
            equal_rows('FROM dispatch_writes', [{'n':3}])
            return {'sql':sql, 'receipts':receipts}
        check('heterogeneous bodies: SELECT, DDL/DML, nested dispatch, retained failure', mixed_dispatch)

        def declarative(name):
            sql = (HERE / (name + '.sql')).read_text()
            actual = rows(service.call('query', sql))[0]['arr']
            output = service.root / (name + '.json')
            output.write_text(json.dumps(actual, ensure_ascii=False, indent=2))
            assert actual, name
            root = service.root / 'fixtures'
            for row in actual:
                assert '/node_modules' not in row['input_key'] and '/.git' not in row['input_key'], row
            if name == 'declarative_ls':
                assert {row['input_key'] for row in actual} == {str(root), str(root / 'docs')}, actual
                assert all(row['status'] == 200 for row in actual), actual
            elif name == 'declarative_discover':
                expected = {'top.txt', "quote's.txt", 'data.csv', 'data.json', 'broken.json', 'docs/readme.md', 'docs/settings.yaml'}
                assert {str(Path(row['input_key']).relative_to(root)) for row in actual if row['stage'] == 'file'} == expected, actual
            else:
                readers = {str(Path(row['input_key']).relative_to(root)): row for row in actual if row['stage'] == 'reader'}
                assert set(readers) == {'top.txt', "quote's.txt", 'data.csv', 'data.json', 'broken.json', 'docs/readme.md', 'docs/settings.yaml'}, actual
                assert readers['broken.json']['status'] != 200 and readers['broken.json']['body'], readers['broken.json']
                assert all(row['status'] == 200 for path, row in readers.items() if path != 'broken.json'), readers
                assert json.loads(readers['data.csv']['body']) == [{'name':'one','n':1},{'name':'two','n':2}], readers['data.csv']
                assert json.loads(readers["quote's.txt"]['body'])[0]['content'] == 'apostrophe path\n', readers["quote's.txt"]
                lines = {str(Path(row['input_key']).relative_to(root)): row for row in actual if row['stage'] == 'lines'}
                assert set(lines) == set(readers) - {'broken.json'}, lines
                original_lines = json.loads(lines['top.txt']['body'])
                assert ''.join(row['content'] for row in original_lines) == (root / 'top.txt').read_text(), lines['top.txt']
                assert [(row['line_number'], row['byte_offset']) for row in original_lines] == [(1, 0), (2, 6)], original_lines
            return {'receipts': str(output), 'sha256': sha256(output)}
        for name in ('declarative_ls', 'declarative_discover', 'declarative_pipeline'):
            check(name + ': real readers, pruned traversal, retained errors', lambda name=name: declarative(name))

        def wide_dispatch():
            wide = service.root / 'fixtures/wide'
            wide.mkdir()
            for n in range(105):
                (wide / f'bulk-{n:03d}.txt').write_text(f'row {n}\n')
            invalid = wide / 'zz-invalid.json'
            invalid.write_text('{deliberate invalid JSON}\n')
            result = rows(service.call('query', (HERE / 'declarative_pipeline.sql').read_text()))
            assert len(result) == 1 and isinstance(result[0]['arr'], list), result
            receipts = result[0]['arr']
            expected = {str(wide / f'bulk-{n:03d}.txt') for n in range(105)} | {str(invalid)}
            readers = [row for row in receipts if row['stage'] == 'reader' and row['input_key'].startswith(str(wide) + '/')]
            assert {row['input_key'] for row in readers} == expected, readers
            assert readers[-1]['input_key'] == str(invalid) and readers[-1]['status'] != 200 and readers[-1]['body'], readers[-1]
            assert all(row['status'] == 200 for row in readers[:-1]), readers
            lines = [row for row in receipts if row['stage'] == 'lines' and row['input_key'].startswith(str(wide) + '/')]
            assert {row['input_key'] for row in lines} == expected - {str(invalid)}, lines
            output = service.root / 'wide-dispatch.json'
            output.write_text(json.dumps(receipts, ensure_ascii=False, indent=2))
            return {'all_receipts': str(output), 'sha256':sha256(output), 'last_reader_receipt':readers[-1]}
        check('all receipts survive outer cap, including failure after 100', wide_dispatch)

        def conversations():
            actual = rows(service.call('query', (HERE / 'user_messages_by_hour.sql').read_text()))
            assert actual, 'read_conversations returned no user message hours'
            assert all(isinstance(row['messages'], list) for row in actual), 'message arrays were stringified'
            output = service.root / 'private-user-messages.json'
            output.write_text(json.dumps(actual, ensure_ascii=False))
            output.chmod(0o600)
            return {'private_result': str(output), 'sha256':sha256(output), 'first_hour': actual[0]['hour']}
        check('read_conversations user messages grouped by hour', conversations)
        if args.agent_data_extension:
            def providers():
                actual = rows(service.call('query', 'SELECT array_agg(DISTINCT source ORDER BY source) AS sources FROM read_conversations()'))
                assert {'claude', 'codex'} <= set(actual[0]['sources']), actual
                return actual
            check('zero-argument reader includes local Claude and Codex', providers)

        check('SIGTERM restart', lambda: (service.stop(), service.start(), equal_rows('FROM acceptance ORDER BY id', [{'id':1,'value':'after'}]))[-1])
        def forced_recovery():
            service.call('execute', "INSERT INTO acceptance VALUES (3, 'committed immediately before SIGKILL')")
            expected = [{'id':1,'value':'after'}, {'id':3,'value':'committed immediately before SIGKILL'}]
            equal_rows('FROM acceptance ORDER BY id', expected)
            service.stop(force=True)
            service.start()
            return equal_rows('FROM acceptance ORDER BY id', expected)
        check('forced termination preserves newest commit', forced_recovery)
    finally:
        service.stop()
        (service.root / 'verification.json').write_text(json.dumps(evidence, indent=2))
    raise SystemExit(0 if evidence and all(item['ok'] for item in evidence) else 1)


if __name__ == '__main__':
    main()
