"""Authenticated loopback transport. This module never opens a DuckDB connection."""

import json
import os
from pathlib import Path
import stat
from urllib.error import HTTPError, URLError
from urllib.parse import urlsplit
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener


class QuackpadError(RuntimeError):
    pass


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        # A redirect must never forward the live-session credential.
        return None


class Client:
    def __init__(self, discovery: Path | None = None, timeout: float = 30):
        directory = Path(os.environ.get(
            "QUACKPAD_DIR", str(Path.home() / "Library/Application Support/dev.quackpad.app")
        ))
        self.discovery = discovery or directory / "agent.json"
        self.timeout = timeout
        self.opener = build_opener(ProxyHandler({}), NoRedirect())

    def _endpoint(self) -> tuple[str, str]:
        try:
            fd = os.open(self.discovery, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0))
            with os.fdopen(fd, "r") as handle:
                info = os.fstat(handle.fileno())
                if not stat.S_ISREG(info.st_mode) or info.st_mode & 0o077:
                    raise QuackpadError("agent.json must be a private regular file (0600)")
                if hasattr(os, "getuid") and info.st_uid != os.getuid():
                    raise QuackpadError("agent.json must be owned by the current user")
                config = json.load(handle)
            url, token = config["url"], config["token"]
            parsed = urlsplit(url)
            if (parsed.scheme != "http" or parsed.hostname != "127.0.0.1"
                    or not parsed.port or parsed.username or parsed.password
                    or parsed.path not in ("", "/") or parsed.query or parsed.fragment):
                raise QuackpadError("agent.json must select an explicit http://127.0.0.1:PORT endpoint")
            if not isinstance(token, str) or not token or any(c in token for c in "\r\n"):
                raise QuackpadError("Invalid Quackpad credential")
            return url.rstrip("/"), token
        except QuackpadError:
            raise
        except (OSError, ValueError, KeyError, TypeError) as exc:
            raise QuackpadError("Cannot read Quackpad discovery; open the selected app first") from exc

    def request(self, method: str, path: str, payload=None):
        if not path.startswith("/") or path.startswith("//"):
            raise ValueError("Expected an application-relative path")
        # Refresh on every call so restarting the app rotates the endpoint/token.
        url, token = self._endpoint()
        data = None if payload is None else json.dumps(payload).encode("utf-8")
        req = Request(url + path, data=data, method=method, headers={
            "Authorization": "Bearer " + token, "Content-Type": "application/json",
            "Accept": "application/json",
        })
        try:
            with self.opener.open(req, timeout=self.timeout) as response:
                raw = response.read()
            return json.loads(raw) if raw else None
        except HTTPError as exc:
            detail = exc.read(8192).decode("utf-8", errors="replace").replace(token, "[redacted]")
            raise QuackpadError(f"Quackpad HTTP {exc.code}: {detail}") from None
        except (URLError, TimeoutError, ConnectionError) as exc:
            # Retrying a mutation after a lost response could execute it twice.
            raise QuackpadError("Quackpad did not return a response; inspect request/run status before retrying") from exc
        except ValueError as exc:
            raise QuackpadError("Quackpad returned an invalid JSON response") from exc
