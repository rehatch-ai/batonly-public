#!/usr/bin/env python3
"""Tests for the root GitHub App token helper (one GitHub App plan, item 2002, step 1).

A stand-in GitHub API runs on 127.0.0.1. A throwaway RSA key is made with
openssl, the helper mints a token for the single Batonly Builder App, and the
stand-in verifies the RS256 JWT, the exact one-repo request and the fixed
permissions (Workflows never requested). The helper is tested for root/mode,
symlink, App-id pinning, response/permission/scope checks and clean stdout.
No real App or key is used and neither the key nor the token ever appears in
the helper's output.

Run: python3 -I scripts/ci/test_github_app_token.py (needs openssl; the root
check is patched in the unit tests and the real non-root run is checked too).
"""

from __future__ import annotations

import base64
import contextlib
import copy
import importlib.util
import io
import json
import os
import re
import socketserver
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import urllib.request
from http.server import BaseHTTPRequestHandler
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
SCRIPT = ROOT / "scripts" / "github" / "app_token.py"
spec = importlib.util.spec_from_file_location("github_app_token", SCRIPT)
app_token = importlib.util.module_from_spec(spec)
spec.loader.exec_module(app_token)

FAKE_TOKEN = "ghs_" + "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7"
APP_ID = "424242"
PUBLIC = "rehatch-ai/batonly-public"
OPS = "rehatch-ai/batonly-relay-ops"
OTHER_REPO = "rehatch-ai/osr-practice-public"
BASE_RIGHTS = {
    "contents": "write",
    "pull_requests": "write",
    "issues": "write",
    "actions": "read",
    "checks": "read",
    "statuses": "read",
}


def b64d(text):
    return base64.urlsafe_b64decode(text + "=" * (-len(text) % 4))


class Api(BaseHTTPRequestHandler):
    seen = []
    pub = None
    fail = None
    repo = None
    installation_override = None
    post_override = None
    scope_override = None
    scope_fail = None

    def log_message(self, *args):
        pass

    def _jwt_ok(self):
        auth = self.headers.get("Authorization", "")
        assert auth.startswith("Bearer "), auth
        head, body, sig = auth[7:].split(".")
        assert json.loads(b64d(head)) == {"alg": "RS256", "typ": "JWT"}
        claims = json.loads(b64d(body))
        assert claims["iss"] == APP_ID, claims
        assert 0 < claims["exp"] - claims["iat"] <= 600, claims
        assert claims["iat"] <= int(time.time()) - 59, claims
        assert claims["exp"] <= int(time.time()) + 540, claims
        with tempfile.TemporaryDirectory() as folder:
            signature = Path(folder) / "sig"
            message = Path(folder) / "msg"
            signature.write_bytes(b64d(sig))
            message.write_bytes((head + "." + body).encode("ascii"))
            run = subprocess.run(
                ["openssl", "dgst", "-sha256", "-verify", str(self.pub),
                 "-signature", str(signature), str(message)],
                capture_output=True,
            )
        assert run.returncode == 0, "the JWT signature does not verify"

    def _token_ok(self):
        assert self.headers.get("Authorization") == "Bearer " + FAKE_TOKEN

    def _send(self, code, document):
        raw = json.dumps(document).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_GET(self):
        if self.path == "/installation/repositories":
            self._token_ok()
            Api.seen.append(("GET_TOKEN", self.path))
            if Api.scope_fail is not None:
                return self._send(Api.scope_fail, {"message": "err"})
            if Api.scope_override is not None:
                return self._send(200, Api.scope_override)
            return self._send(200, {"total_count": 1, "repositories": [{"full_name": Api.repo}]})
        match = re.fullmatch(r"/repos/([^/]+)/([^/]+)/installation", self.path)
        if match:
            self._jwt_ok()
            Api.seen.append(("GET", self.path))
            if Api.fail == 404:
                return self._send(404, {"message": "Not Found"})
            Api.repo = "%s/%s" % match.groups()
            body = {"id": 77, "app_id": int(APP_ID), "app_slug": "batonly-builder",
                    "repository_selection": "selected"}
            if Api.installation_override:
                body.update(Api.installation_override)
            return self._send(200, body)
        self._send(404, {"message": "Not Found"})

    def do_DELETE(self):
        self._token_ok()
        Api.seen.append(("DELETE_TOKEN", self.path))
        self.send_response(204)
        self.send_header("Content-Length", "0")
        self.end_headers()

    def do_POST(self):
        self._jwt_ok()
        length = int(self.headers.get("Content-Length", "0"))
        payload = json.loads(self.rfile.read(length))
        Api.seen.append(("POST", self.path, payload))
        if Api.fail == 404:
            return self._send(404, {"message": "Not Found"})
        now = time.time()
        reply = {
            "token": FAKE_TOKEN,
            "expires_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(now + 3600)),
            "permissions": dict(payload["permissions"], metadata="read"),
            "repository_selection": "selected",
            "repositories": [{"full_name": Api.repo}],
        }
        if Api.post_override is not None:
            override = copy.deepcopy(Api.post_override)
            if callable(override):
                override(reply)
            else:
                reply = override
        self._send(201, reply)


class AppToken(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        base = Path(cls.tmp.name)
        subprocess.run(["openssl", "genrsa", "-out", str(base / "key.pem"), "2048"], check=True, capture_output=True)
        subprocess.run(["openssl", "rsa", "-in", str(base / "key.pem"), "-pubout", "-out", str(base / "pub.pem")],
                       check=True, capture_output=True)
        cls.pem = (base / "key.pem").read_text(encoding="utf-8")
        Api.pub = base / "pub.pem"
        cls.srv = socketserver.TCPServer(("127.0.0.1", 0), Api)
        cls.url = "http://127.0.0.1:%d" % cls.srv.server_address[1]
        threading.Thread(target=cls.srv.serve_forever, daemon=True).start()

    @classmethod
    def tearDownClass(cls):
        cls.srv.shutdown()
        cls.srv.server_close()
        cls.tmp.cleanup()

    def setUp(self):
        Api.seen, Api.fail, Api.repo = [], None, None
        Api.installation_override = None
        Api.post_override = None
        Api.scope_override = None
        Api.scope_fail = None
        self.orig_key_dir = app_token.KEY_DIR
        self.orig_expected = app_token.EXPECTED_APP_ID
        self.orig_api = app_token.API_URL
        self.orig_root = app_token._require_root
        self.orig_check_script = app_token._check_script_file
        self.orig_loopback = app_token.ALLOW_LOOPBACK
        self.addCleanup(setattr, app_token, "KEY_DIR", self.orig_key_dir)
        self.addCleanup(setattr, app_token, "EXPECTED_APP_ID", self.orig_expected)
        self.addCleanup(setattr, app_token, "API_URL", self.orig_api)
        self.addCleanup(setattr, app_token, "_require_root", self.orig_root)
        self.addCleanup(setattr, app_token, "_check_script_file", self.orig_check_script)
        self.addCleanup(setattr, app_token, "ALLOW_LOOPBACK", self.orig_loopback)
        self.keys = tempfile.TemporaryDirectory()
        self.addCleanup(self.keys.cleanup)
        self.key_dir = Path(self.keys.name) / "batonly-builder"
        self.key_dir.mkdir(mode=0o700)
        self.write_key(self.pem)
        self.write_app_id(APP_ID + "\n")
        app_token.KEY_DIR = str(self.key_dir)
        app_token.EXPECTED_APP_ID = APP_ID
        app_token.API_URL = self.url
        app_token._require_root = lambda: None
        app_token._check_script_file = lambda: None
        app_token.ALLOW_LOOPBACK = True

    def write_key(self, text, mode=0o600):
        path = self.key_dir / "private-key.pem"
        if path.exists() or path.is_symlink():
            os.chmod(path, 0o600) if not path.is_symlink() else path.unlink()
        path.write_text(text, encoding="utf-8")
        os.chmod(path, mode)

    def write_app_id(self, text, mode=0o600):
        path = self.key_dir / "app-id"
        if path.exists() or path.is_symlink():
            os.chmod(path, 0o600) if not path.is_symlink() else path.unlink()
        path.write_text(text, encoding="utf-8")
        os.chmod(path, mode)

    def test_the_public_token_names_one_repo_and_only_the_fixed_builder_rights(self):
        token = app_token.mint_installation_token(PUBLIC)
        self.assertEqual(token, FAKE_TOKEN)
        self.assertEqual(Api.seen, [
            ("GET", "/repos/rehatch-ai/batonly-public/installation"),
            ("POST", "/app/installations/77/access_tokens", {
                "repositories": ["batonly-public"],
                "permissions": dict(BASE_RIGHTS),
            }),
            ("GET_TOKEN", "/installation/repositories"),
        ])
        self.assertNotIn("workflows", Api.seen[1][2]["permissions"])
        self.assertFalse({"admin", "secrets", "members", "environments", "packages", "pages"} & set(Api.seen[1][2]["permissions"]))

    def test_ops_token_has_the_same_rights_and_workflows_is_never_requested(self):
        self.assertEqual(app_token.mint_installation_token(OPS), FAKE_TOKEN)
        self.assertEqual(Api.seen[0], ("GET", "/repos/rehatch-ai/batonly-relay-ops/installation"))
        payload = Api.seen[1][2]
        self.assertEqual(payload, {"repositories": ["batonly-relay-ops"], "permissions": dict(BASE_RIGHTS)})
        self.assertNotIn("workflows", payload["permissions"])
        self.assertEqual(Api.seen[2], ("GET_TOKEN", "/installation/repositories"))

    def test_a_repository_outside_the_hardcoded_list_is_refused_before_any_call(self):
        for repo in (OTHER_REPO, "rehatch-ai/batonly-public-fork", "evil/batonly-public",
                     "rehatch-ai/other", "Rehatch-AI/batonly-public", PUBLIC + " "):
            with self.subTest(repo=repo), self.assertRaises(app_token.TokenError):
                app_token.mint_installation_token(repo)
        self.assertEqual(Api.seen, [])

    def test_cli_requires_an_allowed_repo_and_refuses_other_args_flags_and_non_root(self):
        run = subprocess.run([sys.executable, "-I", str(SCRIPT), PUBLIC], capture_output=True, text=True,
                             timeout=60, env={"PATH": "/usr/bin:/bin"})
        self.assertNotEqual(run.returncode, 0)
        self.assertEqual(run.stdout, "")
        self.assertNotIn(FAKE_TOKEN, run.stdout + run.stderr)
        self.assertNotIn("PRIVATE KEY", run.stdout + run.stderr)
        for args in ([], [PUBLIC, OPS], [PUBLIC, "--api-url", self.url], ["--help"], ["-h"],
                     ["--repo", PUBLIC], [OTHER_REPO], ["--key-path", str(self.key_dir), PUBLIC]):
            out, err = io.StringIO(), io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                code = app_token.main(args)
            self.assertNotEqual(code, 0, args)
            self.assertEqual(out.getvalue(), "", args)
            self.assertTrue(err.getvalue(), args)

    def test_cli_success_prints_only_one_token_line_and_no_stderr(self):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = app_token.main([PUBLIC])
        self.assertEqual(code, 0)
        self.assertEqual(out.getvalue(), FAKE_TOKEN + "\n")
        self.assertEqual(err.getvalue(), "")

    def test_non_root_is_refused(self):
        with mock.patch.object(os, "geteuid", return_value=1000):
            with self.assertRaises(app_token.TokenError):
                self.orig_root()
        with mock.patch.object(os, "geteuid", return_value=0):
            self.orig_root()

    def test_untrusted_api_url_and_bad_repo_are_refused_before_any_call(self):
        for url in ("http://api.github.com", "https://api.github.com.evil.example", "http://10.0.0.1:80",
                    "https://api.github.com@evil.example", "file:///etc/passwd", "http://127.0.0.1.evil.example"):
            with self.subTest(url=url):
                app_token.API_URL = url
                with self.assertRaises(app_token.TokenError):
                    app_token.mint_installation_token(PUBLIC)
        app_token.API_URL = self.url
        for repo in ("batonly-public", "a/b/c", "rehatch-ai/batonly-public/../x", "", None):
            with self.subTest(repo=repo), self.assertRaises(app_token.TokenError):
                app_token.mint_installation_token(repo)
        self.assertEqual(Api.seen, [])

    def test_key_folder_modes_are_exactly_0700_and_symlinks_are_refused(self):
        os.chmod(self.key_dir, 0o755)
        with self.assertRaises(app_token.TokenError):
            app_token.mint_installation_token(PUBLIC)
        os.chmod(self.key_dir, 0o770)
        with self.assertRaises(app_token.TokenError):
            app_token.mint_installation_token(PUBLIC)
        os.chmod(self.key_dir, 0o700)
        linked = Path(self.keys.name) / "linked-builder"
        os.symlink(self.key_dir, linked)
        app_token.KEY_DIR = str(linked)
        with self.assertRaises(app_token.TokenError):
            app_token.mint_installation_token(PUBLIC)
        app_token.KEY_DIR = str(self.key_dir)
        self.assertEqual(Api.seen, [])

    def test_key_and_app_id_file_modes_symlinks_and_missing_files_are_refused(self):
        folder = self.key_dir
        for mode in (0o644, 0o640, 0o400):
            with self.subTest(key_mode=oct(mode)):
                self.write_key(self.pem, mode)
                with self.assertRaises(app_token.TokenError):
                    app_token.read_credentials()
        self.write_key(self.pem, 0o600)
        for mode in (0o640, 0o666):
            with self.subTest(app_id_mode=oct(mode)):
                self.write_app_id(APP_ID + "\n", mode)
                with self.assertRaises(app_token.TokenError):
                    app_token.read_credentials()
        self.write_app_id(APP_ID + "\n", 0o644)
        self.assertEqual(app_token.read_credentials()[0], APP_ID)
        self.write_app_id(APP_ID + "\n", 0o600)

        real_key = Path(self.keys.name) / "real-key.pem"
        real_key.write_text(self.pem, encoding="utf-8")
        os.chmod(real_key, 0o600)
        (folder / "private-key.pem").unlink()
        os.symlink(real_key, folder / "private-key.pem")
        with self.assertRaises(app_token.TokenError):
            app_token.read_credentials()
        (folder / "private-key.pem").unlink()

        real_id = Path(self.keys.name) / "real-app-id"
        real_id.write_text(APP_ID + "\n", encoding="utf-8")
        os.chmod(real_id, 0o600)
        (folder / "app-id").unlink()
        os.symlink(real_id, folder / "app-id")
        with self.assertRaises(app_token.TokenError):
            app_token.read_credentials()
        (folder / "app-id").unlink()

        with self.assertRaises(app_token.TokenError):
            app_token.read_credentials()
        self.write_key(self.pem)
        with self.assertRaises(app_token.TokenError):
            app_token.read_credentials()
        self.write_app_id(APP_ID + "\n")
        self.write_key("not a key\n")
        with self.assertRaises(app_token.TokenError):
            app_token.mint_installation_token(PUBLIC)
        self.write_key(self.pem)
        self.assertEqual(Api.seen, [])

    def test_app_id_is_pinned_and_must_match_the_file(self):
        app_token.EXPECTED_APP_ID = None
        with self.assertRaises(app_token.TokenError):
            app_token.mint_installation_token(PUBLIC)
        app_token.EXPECTED_APP_ID = APP_ID
        self.write_app_id("999999\n")
        with self.assertRaises(app_token.TokenError):
            app_token.mint_installation_token(PUBLIC)
        self.write_app_id("abc\n")
        with self.assertRaises(app_token.TokenError):
            app_token.mint_installation_token(PUBLIC)
        self.write_app_id(APP_ID + "\n")
        self.assertEqual(app_token.mint_installation_token(PUBLIC), FAKE_TOKEN)

    def test_make_jwt_supports_pkcs1_and_pkcs8_keys(self):
        def reader(data, pos):
            tag = data[pos]
            pos += 1
            length = data[pos]
            pos += 1
            if length & 0x80:
                count = length & 0x7f
                length = int.from_bytes(data[pos:pos + count], "big")
                pos += count
            return tag, data[pos:pos + length], pos + length

        def as_pkcs1(pem):
            lines = [ln.strip() for ln in pem.splitlines() if ln.strip()]
            if lines[0] == "-----BEGIN RSA " + "PRIVATE KEY-----":
                return pem
            der = base64.b64decode("".join(lines[1:-1]))
            tag, seq, end = reader(der, 0)
            self.assertEqual((tag, end), (0x30, len(der)))
            tag, _version, pos = reader(seq, 0)
            self.assertEqual(tag, 0x02)
            tag, _algorithm, pos = reader(seq, pos)
            self.assertEqual(tag, 0x30)
            tag, inner, pos = reader(seq, pos)
            self.assertEqual(tag, 0x04)
            body = base64.encodebytes(inner).decode("ascii").strip()
            return ("-----BEGIN RSA " + "PRIVATE KEY-----\n" + body
                    + "\n-----END RSA " + "PRIVATE KEY-----\n")

        pkcs8 = self.pem
        pkcs1 = as_pkcs1(pkcs8)
        for pem in (pkcs8, pkcs1):
            with self.subTest(header=pem.splitlines()[0]):
                self.assertTrue(app_token.looks_like_pem(pem))
                jwt = app_token.make_jwt(APP_ID, pem, time.time())
                self.assertEqual(len(jwt.split(".")), 3)
        with self.assertRaises(app_token.TokenError):
            app_token.make_jwt("not-a-number", pkcs8, time.time())

    def test_installation_must_belong_to_the_pinned_app(self):
        for change in ({"app_id": int(APP_ID) + 1}, {"app_slug": "other-app"}, {"id": None},
                       {"id": True}, {"id": 0}, {"id": "77"}):
            with self.subTest(change=change):
                Api.installation_override = change
                Api.seen = []
                with self.assertRaises(app_token.TokenError):
                    app_token.mint_installation_token(PUBLIC)
                self.assertFalse(any(entry[0] == "POST" for entry in Api.seen))

    def test_token_reply_checks_permissions_expiry_token_and_repository(self):
        def override(change):
            def mutate(reply):
                if isinstance(change, dict):
                    reply.update(change)
                else:
                    change(reply)
            return mutate
        cases = [
            override({"permissions": dict(BASE_RIGHTS, workflows="write")}),
            override({"permissions": dict(BASE_RIGHTS, admin="write")}),
            override({"permissions": {"contents": "write"}}),
            override({"permissions": dict(BASE_RIGHTS, contents="read")}),
            override({"permissions": None}),
            override({"repositories": [{"full_name": "rehatch-ai/other"}]}),
            override({"repositories": [{"full_name": PUBLIC}, {"full_name": OPS}]}),
            override({"repositories": None}),
            override({"token": ""}),
            override({"token": None}),
            override({"expires_at": "2026-13-99T99:99:99Z"}),
            override(lambda r: r.update(expires_at=time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() + 7200)))),
            override(lambda r: r.update(expires_at=time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() - 10)))),
        ]
        for case in cases:
            with self.subTest(case=case):
                Api.post_override = case
                Api.seen = []
                with self.assertRaises(app_token.TokenError):
                    app_token.mint_installation_token(PUBLIC)
                self.assertFalse(any(entry[0] == "GET_TOKEN" for entry in Api.seen))
        def drop(reply):
            reply.pop("token")
        Api.post_override = drop
        with self.assertRaises(app_token.TokenError):
            app_token.mint_installation_token(PUBLIC)

    def test_the_minted_token_scope_is_verified_by_an_api_call(self):
        for scope in ({"total_count": 1, "repositories": [{"full_name": "rehatch-ai/other"}]},
                      {"total_count": 2, "repositories": [{"full_name": PUBLIC}, {"full_name": OPS}]},
                      {"total_count": 1}, {"total_count": 0, "repositories": []}, []):
            with self.subTest(scope=scope):
                Api.scope_override = scope
                Api.seen = []
                with self.assertRaises(app_token.TokenError):
                    app_token.mint_installation_token(PUBLIC)
                self.assertEqual(Api.seen[-1], ("GET_TOKEN", "/installation/repositories"))
        Api.scope_override = None
        Api.scope_fail = 500
        with self.assertRaises(app_token.TokenError):
            app_token.mint_installation_token(PUBLIC)

    def test_a_wrong_or_missing_installation_or_token_stops_cleanly(self):
        Api.fail = 404
        with self.assertRaises(app_token.TokenError) as caught:
            app_token.mint_installation_token(PUBLIC)
        self.assertIn("404", str(caught.exception))
        self.assertNotIn(FAKE_TOKEN, str(caught.exception))
        self.assertNotIn("PRIVATE KEY", str(caught.exception))
        Api.fail = None

    def test_script_file_checks_owner_and_mode_separately(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            script = folder / "app_token.py"
            script.write_text("# test script\n", encoding="utf-8")
            os.chmod(script, 0o755)
            with mock.patch.object(app_token, "__file__", str(script)):
                self.orig_check_script()
                os.chmod(script, 0o775)
                with self.assertRaises(app_token.TokenError):
                    self.orig_check_script()
                os.chmod(script, 0o755)
                link = folder / "linked-app-token.py"
                os.symlink(script, link)
                with mock.patch.object(app_token, "__file__", str(link)):
                    with self.assertRaises(app_token.TokenError):
                        self.orig_check_script()

    def test_proxy_environment_is_ignored_and_loopback_needs_the_test_hook(self):
        proxy_handlers = [h for h in app_token._OPENER.handlers if isinstance(h, urllib.request.ProxyHandler)]
        self.assertFalse([h for h in proxy_handlers if getattr(h, "proxies", {})])
        app_token.ALLOW_LOOPBACK = False
        with self.assertRaises(app_token.TokenError):
            app_token.check_api_url(self.url)
        self.assertEqual(app_token.check_api_url(app_token.GITHUB_API), app_token.GITHUB_API)
        app_token.ALLOW_LOOPBACK = True
        self.assertEqual(app_token.check_api_url(self.url), self.url)

    def test_the_plan_constants_paths_and_way_back_are_fixed(self):
        self.assertEqual(app_token.APP["name"], "Batonly Builder")
        self.assertEqual(app_token.APP["slug"], "batonly-builder")
        self.assertEqual(self.orig_key_dir, "/etc/batonly/github-apps/batonly-builder")
        self.assertEqual(set(app_token.REPO_RIGHTS), {PUBLIC, OPS})
        for repo in (PUBLIC, OPS):
            self.assertEqual(app_token.REPO_RIGHTS[repo], BASE_RIGHTS)
            self.assertNotIn("workflows", app_token.REPO_RIGHTS[repo])
        src = SCRIPT.read_text(encoding="utf-8")
        for absent in ("os.environ", "getenv", "import subprocess", "subprocess.", "Popen", "import tempfile",
                       "import logging", "logging.", "shell=True", "curl"):
            self.assertNotIn(absent, src, absent)
        self.assertIn("/installation/token", src)
        self.assertIn("/etc/batonly/github-apps/batonly-builder/private-key.pem", src)
        self.assertIn("ProxyHandler({})", src)
        self.assertIn("app-id root:root 0600 or 0644", src)
        self.assertEqual(app_token.REVOKE_TOKEN_PATH, "/installation/token")
        self.assertEqual(app_token.key_delete_paths(),
                         (str(self.key_dir / "app-id"), str(self.key_dir / "private-key.pem")))
        self.assertTrue(app_token.revoke_token(FAKE_TOKEN))
        self.assertIn(("DELETE_TOKEN", "/installation/token"), Api.seen)


if __name__ == "__main__":
    unittest.main(verbosity=1)
