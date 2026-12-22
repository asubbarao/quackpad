"""Run against an explicitly selected, isolated running Quackpad test profile.
QUACKPAD_DIR=/private/tmp/... PYTHONPATH=integrations/quackpad_mcp python tests/native/test_live.py
"""
import asyncio
import json
import os
from pathlib import Path
import sys
import time
import unittest
from urllib.error import HTTPError
from urllib.request import Request, urlopen
from quackpad_mcp.client import Client

class Live(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        directory = Path(os.environ['QUACKPAD_DIR']).resolve()
        if not str(directory).startswith('/private/tmp/quackpad-'):
            raise RuntimeError('Use an isolated /private/tmp/quackpad-* profile')
        cls.client = Client(directory / 'agent.json', timeout=5)
        assert cls.client.request('GET', '/status')[0]['config_dir'] == str(directory)

    def command(self, path, body, failure=False):
        ack = self.client.request('POST', path, body)[0]
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            row = self.client.request('GET', '/command/' + str(ack['request_id']))[0]
            if row['status'] in ('done', 'failed', 'unknown'):
                if failure:
                    self.assertEqual(row['status'], 'failed', row)
                    return row
                self.assertEqual(row['status'], 'done', row)
                return json.loads(row['response']) if isinstance(row['response'], str) else row['response']
            time.sleep(.03)
        self.fail('command did not complete: ' + path)

    def canvas(self, sql):
        return self.command('/canvas/create', {
            'title':'Native integration', 'sql':sql,
            'client':'native-test', 'session_id':self.id(),
        })

    def id(self):
        return self._testMethodName

    def pad(self, request):
        return self.command('/pad', {'request':request})

    def public(self, url, path=''):
        request=Request(url + path, headers={'Accept':'application/json'})
        with urlopen(request, timeout=5) as response:
            return response.status, dict(response.headers), json.load(response)

    def submit(self, canvas, **kwargs):
        return self.command('/canvas/run', dict(canvas_id=canvas['id'], revision=canvas['revision'],
            content_hash=canvas['content_hash'], target='local', **kwargs))

    def finish(self, run):
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            result = self.client.request('GET', '/run/' + run['id'])[0]
            if result['state'] not in ('pending','running'):
                return result
            time.sleep(.03)
        self.fail('run did not finish')

    def test_session_revision_conflict_error_and_cancel(self):
        c = self.canvas('CREATE OR REPLACE TEMP TABLE native_shared AS SELECT 41 AS n; SELECT n + 1 AS answer FROM native_shared;')
        done = self.finish(self.submit(c))
        self.assertEqual(done['state'],'succeeded',done)
        self.assertEqual(done['requested_by'], 'agent')
        response = json.loads(done['result_json'])
        self.assertEqual(response['result']['rows'], [['42']])
        # A later revision of the same pad sees the same connection state.
        same = self.command('/canvas/save',dict(canvas_id=c['id'],expected_revision=1,sql='SELECT n FROM native_shared;'))
        self.assertEqual(self.finish(self.submit(same))['state'],'succeeded')
        # A different pad gets an independent connection and may reuse the
        # same temporary-table name without seeing or replacing this one.
        second = self.canvas('CREATE TEMP TABLE native_shared AS SELECT 7 AS n; SELECT n FROM native_shared;')
        second_done = self.finish(self.submit(second))
        self.assertEqual(second_done['state'],'succeeded',second_done)
        self.assertEqual(json.loads(second_done['result_json'])['result']['rows'], [['7']])
        self.assertEqual(json.loads(self.finish(self.submit(same))['result_json'])['result']['rows'], [['41']])
        saved = self.command('/canvas/save',dict(canvas_id=c['id'],expected_revision=2,sql='SELECT 99;'))
        self.assertEqual(saved['revision'],3)
        conflict = self.command('/canvas/save',dict(canvas_id=c['id'],expected_revision=2,sql='SELECT 123;'))
        self.assertFalse(conflict['ok'])
        self.assertEqual(conflict['conflict']['sql'],'SELECT 99;')
        fail = self.canvas('SELECT 1; SELECT bad_column FROM native_shared;')
        failed = self.finish(self.submit(fail))
        self.assertEqual(failed['state'],'failed')
        self.assertIn('bad_column',failed['error'])
        self.assertEqual(json.loads(failed['result_json'])['executed'],1)
        long = self.canvas('SELECT sum(sqrt(i::DOUBLE)) FROM range(10000000000) t(i);')
        run = self.submit(long)
        self.command('/cancel',{'run_id':run['id']})
        self.assertEqual(self.finish(run)['state'],'cancelled')
        next_run = self.submit(second)
        self.command('/cancel',{'run_id':run['id']})
        self.assertEqual(self.finish(next_run)['state'],'succeeded')
        # No agent-accessible approval endpoint exists.
        from quackpad_mcp.client import QuackpadError
        with self.assertRaisesRegex(QuackpadError, '404'):
            self.client.request('POST','/approve',{})

    def test_named_pad_link_rename_resolve_results_and_revoke(self):
        sql='\n'.join(f'SELECT {i} AS statement_{i};' for i in range(1,101))
        c=self.canvas(sql)
        renamed=self.pad({'action':'rename','id':c['id'],'title':'Agent 100 statements'})
        self.assertEqual(renamed['id'],c['id'])
        run=self.finish(self.submit(c))
        self.assertEqual(run['state'],'succeeded',run)

        latest=self.pad({'action':'share','id':c['id'],'include_results':False})
        self.assertEqual(self.pad({'action':'resolve','reference':latest['url']})['id'],c['id'])
        status,headers,body=self.public(latest['url'],'/json')
        self.assertEqual(status,200)
        self.assertEqual(headers['Cache-Control'],'no-store')
        self.assertEqual(body['title'],'Agent 100 statements')
        self.assertEqual(body['sql'],sql)
        self.assertNotIn('result',body)
        with self.assertRaises(HTTPError) as missing:
            self.public(latest['url'],'/results')
        self.assertIn(missing.exception.code,(403,404))

        pinned=self.pad({'action':'share','id':c['id'],'revision':1,'include_results':True})
        saved=self.command('/canvas/save',dict(canvas_id=c['id'],expected_revision=1,sql='SELECT 101 AS later;'))
        self.assertEqual(saved['revision'],2)
        self.assertEqual(self.public(pinned['url'],'/json')[2]['revision'],1)
        self.assertIn('result_json',self.public(pinned['url'],'/results')[2])
        self.pad({'action':'revoke_share','token':latest['token']})
        with self.assertRaises(HTTPError) as revoked:
            self.public(latest['url'],'/json')
        self.assertIn(revoked.exception.code,(403,404))

    def test_proposal_keeps_exact_snapshot(self):
        c=self.canvas('SELECT 42;')
        p=self.command('/proposal', {'proposal':dict(canvas_id=c['id'],
            source={'repo':'asubbarao/test','ref':'fixture','path':'old.sql','blob_hash':'fixture','span_start':0,'span_end':10},
            original_sql='SELECT 41;',replacement_revision=1,replacement_hash=c['content_hash'],
            diff_text='-SELECT 41;\n+SELECT 42;',pr_url=None,head_sha=None,proposer='agent')})
        rows=self.client.request('GET',f"/canvas/{c['id']}/proposals")
        self.assertEqual(len(rows),1)
        self.assertEqual(rows[0]['replacement_sql'],'SELECT 42;')
        self.command('/canvas/save',dict(canvas_id=c['id'],expected_revision=1,sql='SELECT 43;'))
        rows=self.client.request('GET',f"/canvas/{c['id']}/proposals")
        self.assertEqual(rows[0]['replacement_sql'],'SELECT 42;')
        self.assertEqual(rows[0]['current_reviews'],0)

    def test_feedback_handoff_preserves_evidence_and_excludes_public_reads(self):
        c=self.canvas('SELECT 42 AS answer;')
        run=self.finish(self.submit(c))
        self.assertEqual(run['state'],'succeeded',run)
        image='data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aX1sAAAAASUVORK5CYII='
        note=self.pad({'action':'feedback_add','feedback':dict(
            canvas_id=c['id'],revision=c['revision'],content_hash=c['content_hash'],
            run_id=run['id'],body='This should have more than one row.',
            images=[{'name':'result.png','data_url':image}],
            cells={'r0':0,'r1':0,'c0':0,'c1':0})})
        self.assertEqual(note['author'],'agent')
        self.assertEqual(note['run']['cells']['rows'],[['42']])
        self.command('/canvas/save',dict(canvas_id=c['id'],expected_revision=1,sql='SELECT 100;'))
        resolved=self.pad({'action':'resolve','reference':c['id']})
        self.assertEqual(resolved['feedback'][0]['sql'],c['sql'])
        self.assertEqual(resolved['feedback'][0]['images'][0]['data_url'],image)
        share=self.pad({'action':'share','id':c['id']})
        self.assertNotIn('feedback',self.public(share['url'],'/json')[2])
        self.assertNotIn('feedback',self.pad({'action':'resolve','reference':share['url']}))
        self.pad({'action':'feedback_resolve','id':c['id'],'feedback_id':note['id'],'resolved':True})
        self.assertTrue(self.pad({'action':'feedback_list','id':c['id']})[0]['resolved'])
        other=self.canvas('SELECT 7;')
        self.command('/pad',{'request':{'action':'feedback_resolve','id':other['id'],
            'feedback_id':note['id'],'resolved':False}},failure=True)


    def test_messages_acknowledgements_and_input_validation(self):
        c=self.canvas('--# Fix this query\nSELECT 42;')
        self.assertEqual(c['author'],'agent')
        body=dict(canvas_id=c['id'], revision=1, content_hash=c['content_hash'],
            start_utf16=0, end_utf16=18, run_id=None, recipient=None, body='Explain the repair')
        message=self.command('/message', {'message':body})
        self.assertEqual(message['author'],'agent')
        self.assertEqual(message['selection_sql'],'--# Fix this query')
        ack=dict(canvas_id=c['id'],revision=1,content_hash=c['content_hash'],
            start_utf16=0,end_utf16=18,message_id=message['id'],note='Checked the saved source')
        acknowledged=self.command('/ack-instruction', {'message':ack})
        self.assertEqual(acknowledged['actor'],'agent')
        self.assertEqual(self.command('/ack-instruction', {'message':ack})['id'], acknowledged['id'])
        self.command('/canvas/run',dict(canvas_id=c['id'],revision=1,
            content_hash=c['content_hash'],target='local',start_utf16=-1,end_utf16=-1),failure=True)
        self.command('/canvas/run',dict(canvas_id=c['id'],revision=1,
            content_hash=c['content_hash'],target='local',start_utf16=0,end_utf16=0),failure=True)
        self.command('/focus',{'canvas_id':'does-not-exist'},failure=True)
        self.command('/canvas/save',dict(canvas_id=c['id'],expected_revision=1,sql='SELECT 99;'))
        self.assertEqual(self.client.request('GET',f"/canvas/{c['id']}/messages")[0]['revision'],1)
        self.assertEqual(self.client.request('GET',f"/canvas/{c['id']}/acknowledgements")[0]['instruction_sql'],'--# Fix this query')

    def test_real_mcp_stdio(self):
        from mcp import ClientSession, StdioServerParameters
        from mcp.client.stdio import stdio_client
        async def run():
            params=StdioServerParameters(command=sys.executable,args=['-m','quackpad_mcp.server'],env=dict(os.environ))
            async with stdio_client(params) as (read,write):
                async with ClientSession(read,write) as session:
                    await session.initialize()
                    names={t.name for t in (await session.list_tools()).tools}
                    self.assertIn('quackpad_run',names)
                    self.assertIn('quackpad_resolve',names)
                    self.assertIn('quackpad_share',names)
                    self.assertIn('quackpad_revoke_share',names)
                    self.assertIn('quackpad_feedback',names)
                    self.assertIn('quackpad_add_feedback',names)
                    self.assertIn('quackpad_resolve_feedback',names)
                    self.assertFalse(any('approve' in n for n in names))
                    result=await session.call_tool('quackpad_status',{})
                    self.assertFalse(result.isError)
                    payload=json.loads(result.content[0].text)
                    self.assertEqual(payload['status'][0]['target'],'local')
        asyncio.run(run())

if __name__=='__main__':
    unittest.main(verbosity=2)
