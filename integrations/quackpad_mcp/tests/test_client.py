import json
from pathlib import Path
import tempfile
import unittest

from quackpad_mcp.client import Client, QuackpadError


class DiscoveryTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.path = Path(self.tmp.name) / "agent.json"
        self.addCleanup(self.tmp.cleanup)

    def write(self, url="http://127.0.0.1:19494", token="private-token"):
        self.path.write_text(json.dumps({"url": url, "token": token}))
        self.path.chmod(0o600)

    def test_refreshes_selected_endpoint_and_credential(self):
        self.write()
        client = Client(self.path)
        self.assertEqual(client._endpoint(), ("http://127.0.0.1:19494", "private-token"))
        self.write("http://127.0.0.1:19495", "rotated-token")
        self.assertEqual(client._endpoint(), ("http://127.0.0.1:19495", "rotated-token"))

    def test_refuses_remote_or_ambiguous_discovery(self):
        for url in ("http://example.com:80", "http://localhost:19494", "http://127.0.0.1",
                    "http://127.0.0.1:19494/?token=x", "http://user@127.0.0.1:19494"):
            with self.subTest(url=url):
                self.write(url)
                with self.assertRaises(QuackpadError):
                    Client(self.path)._endpoint()

    def test_refuses_public_file_and_symlink(self):
        self.write()
        self.path.chmod(0o644)
        with self.assertRaises(QuackpadError):
            Client(self.path)._endpoint()
        self.path.chmod(0o600)
        link = self.path.parent / "linked.json"
        link.symlink_to(self.path)
        with self.assertRaises(QuackpadError):
            Client(link)._endpoint()


if __name__ == "__main__":
    unittest.main()
