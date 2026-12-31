#!/usr/bin/env python3
"""Mint a one-hour GitHub App installation token for one allowed repository.

One GitHub App plan (item 2002), step 1.  The one App is Batonly Builder
(slug batonly-builder) with Workflows NONE.  This root-owned helper is run as
root through sudo (sudo only for this script).  It accepts exactly one
argument, a repository from the fixed allowlist (rehatch-ai/batonly-public or
rehatch-ai/batonly-relay-ops), requests the fixed rights per repository
(contents, pull_requests and issues write; actions, checks and statuses read;
never workflows or anything else), verifies the token response and scope, and
prints only the one-line token on standard output.  It reads no environment
override, no key path, permission map, App id or installation id from argv or
other config, and it never prints, writes or logs the key, JWT or token.

Fixed key paths (root:root folder 0700; app-id root:root 0600 or 0644;
private-key.pem root:root 0600; no symlinks):

    /etc/batonly/github-apps/batonly-builder/app-id
    /etc/batonly/github-apps/batonly-builder/private-key.pem

The numeric App id is pinned in EXPECTED_APP_ID and must equal the app-id
file once the App exists; None refuses to run until the App id is filled in.
The private key is read only in-process and the RS256 JWT is signed in memory
with no temp files and no child processes.  HTTP(S) calls use in-process TLS
verification with timeouts and no redirects.

Revoke / delete-key paths (manual, root only):
  - Revoke a minted token: DELETE https://api.github.com/installation/token
    with `Authorization: Bearer <token>`; or let it expire after one hour.
  - Delete the key: remove
    /etc/batonly/github-apps/batonly-builder/app-id and
    /etc/batonly/github-apps/batonly-builder/private-key.pem, and
    uninstall/delete the App on GitHub.  This script never deletes or changes
    keys or tokens on its own.
"""

from __future__ import annotations

import base64
import binascii
import hashlib
import json
import os
import re
import ssl
import stat
import sys
import time
import urllib.error
import urllib.request
from datetime import datetime, timezone

PUBLIC_REPO = "rehatch-ai/batonly-public"
OPS_REPO = "rehatch-ai/batonly-relay-ops"
PERMISSIONS = {
    "contents": "write",
    "pull_requests": "write",
    "issues": "write",
    "actions": "read",
    "checks": "read",
    "statuses": "read",
}
REPO_RIGHTS = {
    PUBLIC_REPO: dict(PERMISSIONS),
    OPS_REPO: dict(PERMISSIONS),
}
APP = {
    "name": "Batonly Builder",
    "slug": "batonly-builder",
}
KEY_DIR = "/etc/batonly/github-apps/batonly-builder"
APP_ID_FILE = "app-id"
PRIVATE_KEY_FILE = "private-key.pem"
EXPECTED_APP_ID = "6466667"  # the Batonly Builder GitHub App id from the App page; must equal the root-owned app-id file
GITHUB_API = "https://api.github.com"
API_URL = GITHUB_API
LOOPBACK_API = re.compile(r"^http://(?:127\.0\.0\.1|localhost)(?::[0-9]{2,5})?$")
ALLOW_LOOPBACK = False  # tests switch this on for the loopback stand-in only
TOKEN_LIFETIME = 3600
EXPIRY_SKEW = 30
HTTP_TIMEOUT = 30
REVOKE_TOKEN_PATH = "/installation/token"
# The PKCS#1 v1.5 DigestInfo prefix for SHA-256.
SHA256_DIGEST_INFO = bytes.fromhex("3031300d060960864801650304020105000420")


class TokenError(Exception):
    """A refusal or failure whose text contains no key, JWT or token."""


def parse_repo(value):
    if not isinstance(value, str):
        raise TokenError("the repository must be OWNER/NAME")
    match = re.fullmatch(r"([A-Za-z0-9-]+)/([A-Za-z0-9._-]+)", value)
    if not match:
        raise TokenError("the repository must be OWNER/NAME")
    return match.group(1), match.group(2)


def check_api_url(url):
    """Send credentials only to GitHub's API, or a loopback stand-in in tests."""
    if not isinstance(url, str):
        raise TokenError("api url is not text")
    clean = url.rstrip("/")
    if clean == GITHUB_API:
        return clean
    if ALLOW_LOOPBACK and LOOPBACK_API.match(clean):
        return clean
    raise TokenError("api url must be https://api.github.com")


def permissions_for(repo):
    if repo not in REPO_RIGHTS:
        raise TokenError("repository is not one of the allowed repositories")
    return dict(REPO_RIGHTS[repo])


def _b64u(data):
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode("ascii")


def _key_marker():
    # Split so a private-key header is not a literal pattern in this public file.
    begin = "-----BEGIN "
    end = "-----END "
    key = "PRIVATE " + "KEY-----"
    return begin + key, begin + "RSA " + key, end + key, end + "RSA " + key


def looks_like_pem(pem):
    generic_begin, rsa_begin, generic_end, rsa_end = _key_marker()
    if not isinstance(pem, str):
        return False
    lines = [ln.strip() for ln in pem.splitlines() if ln.strip()]
    return (len(lines) >= 3
            and ((lines[0] == generic_begin and lines[-1] == generic_end)
                 or (lines[0] == rsa_begin and lines[-1] == rsa_end)))


def _der_read(data, pos):
    if pos >= len(data):
        raise TokenError("the App private key is not a valid PEM private key")
    tag = data[pos]
    pos += 1
    if pos >= len(data):
        raise TokenError("the App private key is not a valid PEM private key")
    length = data[pos]
    pos += 1
    if length & 0x80:
        count = length & 0x7f
        if count == 0 or count > 4 or pos + count > len(data):
            raise TokenError("the App private key is not a valid PEM private key")
        length = int.from_bytes(data[pos:pos + count], "big")
        pos += count
    end = pos + length
    if end > len(data):
        raise TokenError("the App private key is not a valid PEM private key")
    return tag, data[pos:end], end


def _parse_pkcs1(der):
    tag, seq, end = _der_read(der, 0)
    if tag != 0x30 or end != len(der):
        raise TokenError("the App private key is not a valid PEM private key")
    numbers = []
    pos = 0
    while pos < len(seq):
        tag, body, pos = _der_read(seq, pos)
        if tag != 0x02:
            raise TokenError("the App private key is not a valid PEM private key")
        numbers.append(int.from_bytes(body, "big"))
    if len(numbers) != 9 or numbers[0] not in (0, 1):
        raise TokenError("the App private key is not a valid RSA private key")
    n, e, d = numbers[1], numbers[2], numbers[3]
    if n.bit_length() < 1024 or e <= 1 or d <= 1:
        raise TokenError("the App private key is not a usable RSA private key")
    return n, e, d


def _parse_private_key(pem):
    generic_begin, rsa_begin, generic_end, rsa_end = _key_marker()
    lines = [ln.strip() for ln in pem.splitlines() if ln.strip()]
    if len(lines) < 3:
        raise TokenError("the App private key is not a valid PEM private key")
    if lines[0] == rsa_begin and lines[-1] == rsa_end:
        try:
            der = base64.b64decode("".join(lines[1:-1]), validate=True)
        except (ValueError, binascii.Error):
            raise TokenError("the App private key is not valid base64")
        return _parse_pkcs1(der)
    if lines[0] == generic_begin and lines[-1] == generic_end:
        try:
            der = base64.b64decode("".join(lines[1:-1]), validate=True)
        except (ValueError, binascii.Error):
            raise TokenError("the App private key is not valid base64")
        tag, seq, end_pos = _der_read(der, 0)
        if tag != 0x30 or end_pos != len(der):
            raise TokenError("the App private key is not a valid PKCS#8 PEM private key")
        tag, _version, pos = _der_read(seq, 0)
        if tag != 0x02:
            raise TokenError("the App private key is not a valid PKCS#8 PEM private key")
        tag, alg, pos = _der_read(seq, pos)
        if tag != 0x30:
            raise TokenError("the App private key is not a valid PKCS#8 PEM private key")
        atag, oid, apos = _der_read(alg, 0)
        # rsaEncryption OID 1.2.840.113549.1.1.1
        if atag != 0x06 or oid != bytes.fromhex("2a864886f70d010101"):
            raise TokenError("the App private key is not an RSA private key")
        tag, inner, pos = _der_read(seq, pos)
        if tag != 0x04 or pos != len(seq):
            raise TokenError("the App private key is not a valid PKCS#8 PEM private key")
        return _parse_pkcs1(inner)
    raise TokenError("the App private key is not a supported PEM private key")


def _rsa_sign_sha256(signing_input, n, _e, d):
    size = (n.bit_length() + 7) // 8
    digest_info = SHA256_DIGEST_INFO + hashlib.sha256(signing_input).digest()
    if size < len(digest_info) + 11:
        raise TokenError("the App private key is too small")
    encoded = b"\x00\x01" + b"\xff" * (size - len(digest_info) - 3) + b"\x00" + digest_info
    signature = pow(int.from_bytes(encoded, "big"), d, n)
    return signature.to_bytes(size, "big")


def make_jwt(app_id, pem, now):
    """RS256 App JWT in memory, valid at most 9 minutes ahead; the key never leaves memory."""
    if not isinstance(app_id, str) or not re.fullmatch(r"[0-9]+", app_id):
        raise TokenError("App id is missing or not a number")
    n, e, d = _parse_private_key(pem)
    head = _b64u(json.dumps({"alg": "RS256", "typ": "JWT"}, separators=(",", ":")).encode("utf-8"))
    body = _b64u(json.dumps(
        {"iat": int(now) - 60, "exp": int(now) + 540, "iss": app_id},
        separators=(",", ":"),
    ).encode("utf-8"))
    signing = (head + "." + body).encode("ascii")
    signature = _rsa_sign_sha256(signing, n, e, d)
    return head + "." + body + "." + _b64u(signature)


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    """A redirect is an error: never forward the Authorization header elsewhere."""

    def redirect_request(self, *args, **kwargs):
        return None


_TLS = ssl.create_default_context()
_OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}), _NoRedirect,
                                      urllib.request.HTTPSHandler(context=_TLS))


def _api(api_url, method, path, bearer, body=None):
    data = None if body is None else json.dumps(body, separators=(",", ":")).encode("utf-8")
    request = urllib.request.Request(
        api_url + path,
        method=method,
        data=data,
        headers={
            "Authorization": "Bearer " + bearer,
            "Accept": "application/vnd.github+json",
            "X-GitHub-Api-Version": "2022-11-28",
            "Content-Type": "application/json",
            "User-Agent": "batonly-github-app-token",
        },
    )
    try:
        with _OPENER.open(request, timeout=HTTP_TIMEOUT) as response:
            raw = response.read()
            return json.loads(raw.decode("utf-8")) if raw else {}
    except urllib.error.HTTPError as exc:
        raise TokenError("GitHub answered %d to %s %s" % (exc.code, method, path))
    except (urllib.error.URLError, OSError, ValueError) as exc:
        raise TokenError("cannot reach GitHub for %s %s: %s" % (method, path, type(exc).__name__))


def _read_private_file(path, what, allowed_modes):
    """Open a root-only file without following a symlink and check owner and exact mode before reading."""
    try:
        flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0)
        fd = os.open(path, flags)
    except OSError as exc:
        raise TokenError("%s is missing or cannot be opened: %s" % (what, exc.strerror))
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode):
            raise TokenError("%s must be a regular file" % what)
        if info.st_uid != os.geteuid():
            raise TokenError("%s must be owned by the user running this helper" % what)
        if stat.S_IMODE(info.st_mode) not in allowed_modes:
            raise TokenError("%s has a mode that is not allowed" % what)
        chunks = []
        while True:
            chunk = os.read(fd, 65536)
            if not chunk:
                break
            chunks.append(chunk)
    finally:
        os.close(fd)
    try:
        return b"".join(chunks).decode("utf-8")
    except UnicodeDecodeError:
        raise TokenError("%s is not UTF-8 text" % what)


def _require_root():
    if os.geteuid() != 0:
        raise TokenError("must be run as root")


def _check_script_file():
    path = os.path.abspath(__file__)
    try:
        info = os.lstat(path)
    except OSError:
        raise TokenError("the script file cannot be read")
    if not stat.S_ISREG(info.st_mode):
        raise TokenError("the script must be a regular file, not a symlink")
    if info.st_uid != os.geteuid():
        raise TokenError("the script must be owned by the user running it")
    if info.st_mode & 0o022:
        raise TokenError("the script must not be writable by group or others")


def check_key_folder():
    folder = os.path.abspath(KEY_DIR)
    try:
        info = os.lstat(folder)
    except OSError:
        raise TokenError("the App key folder is missing or cannot be opened")
    if not stat.S_ISDIR(info.st_mode):
        raise TokenError("the App key folder is not a real directory")
    if info.st_uid != os.geteuid():
        raise TokenError("the App key folder must be owned by the user running this helper")
    if stat.S_IMODE(info.st_mode) != 0o700:
        raise TokenError("the App key folder must have mode 0700")
    return folder


def verify_expected_app_id():
    if not isinstance(EXPECTED_APP_ID, str) or not re.fullmatch(r"[0-9]+", EXPECTED_APP_ID):
        raise TokenError("the expected App id is not pinned yet")
    return EXPECTED_APP_ID


def read_credentials():
    folder = check_key_folder()
    app_id = _read_private_file(os.path.join(folder, APP_ID_FILE), "the App id file", (0o600, 0o644)).strip()
    if not re.fullmatch(r"[0-9]+", app_id):
        raise TokenError("the App id file does not contain only digits")
    expected = verify_expected_app_id()
    if app_id != expected:
        raise TokenError("the App id file does not match the pinned App id")
    pem = _read_private_file(os.path.join(folder, PRIVATE_KEY_FILE), "the App private key file", (0o600,))
    if not looks_like_pem(pem):
        raise TokenError("the App private key file is not a PEM private key")
    return app_id, pem


def _parse_expiry(value, now):
    if not isinstance(value, str):
        raise TokenError("GitHub gave no token expiry")
    try:
        when = datetime.strptime(value, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc).timestamp()
    except ValueError:
        raise TokenError("GitHub gave an unreadable token expiry")
    if when <= now or when > now + TOKEN_LIFETIME + EXPIRY_SKEW:
        raise TokenError("GitHub gave a token lifetime outside the one-hour limit")


def _check_token_reply(reply, repo, expected_permissions, now):
    if not isinstance(reply, dict):
        raise TokenError("GitHub gave no installation token record")
    token = reply.get("token")
    if not isinstance(token, str) or not token:
        raise TokenError("GitHub gave no installation token")
    _parse_expiry(reply.get("expires_at"), now)
    granted = reply.get("permissions")
    allowed = dict(expected_permissions, metadata="read")
    if not isinstance(granted, dict) or granted not in (expected_permissions, allowed):
        raise TokenError("GitHub gave token permissions that do not match the fixed rights")
    repositories = reply.get("repositories")
    if not isinstance(repositories, list):
        raise TokenError("GitHub gave no repository list for the token")
    names = [r.get("full_name") for r in repositories if isinstance(r, dict)]
    if len(repositories) != 1 or names != [repo]:
        raise TokenError("GitHub gave a token for a different repository set")
    return token


def mint_installation_token(repo_value):
    _require_root()
    _check_script_file()
    if not isinstance(repo_value, str) or repo_value not in REPO_RIGHTS:
        raise TokenError("repository is not one of the allowed repositories")
    org, name = parse_repo(repo_value)
    permissions = permissions_for(repo_value)
    api = check_api_url(API_URL)
    app_id, pem = read_credentials()
    now = time.time()
    jwt = make_jwt(app_id, pem, now)
    installation = _api(api, "GET", "/repos/%s/%s/installation" % (org, name), jwt)
    if not isinstance(installation, dict):
        raise TokenError("GitHub gave no installation record")
    installation_id = installation.get("id")
    if not isinstance(installation_id, int) or isinstance(installation_id, bool) or installation_id <= 0:
        raise TokenError("the App is not installed on that repository")
    if installation.get("app_id") != int(app_id):
        raise TokenError("the installation does not belong to the pinned App")
    if installation.get("app_slug") not in (None, APP["slug"]):
        raise TokenError("the installation does not belong to this App")
    reply = _api(
        api,
        "POST",
        "/app/installations/%d/access_tokens" % installation_id,
        jwt,
        {"repositories": [name], "permissions": permissions},
    )
    token = _check_token_reply(reply, repo_value, permissions, time.time())
    scope = _api(api, "GET", "/installation/repositories", token)
    if not isinstance(scope, dict) or scope.get("total_count") != 1:
        raise TokenError("the minted token is not limited to the requested repository")
    repos = scope.get("repositories")
    if not isinstance(repos, list) or len(repos) != 1:
        raise TokenError("the minted token is not limited to the requested repository")
    names = [r.get("full_name") for r in repos if isinstance(r, dict)]
    if names != [repo_value]:
        raise TokenError("the minted token is not limited to the requested repository")
    return token


def key_delete_paths():
    """The fixed files to remove when deleting the App key (manual, root only)."""
    folder = os.path.abspath(KEY_DIR)
    return os.path.join(folder, APP_ID_FILE), os.path.join(folder, PRIVATE_KEY_FILE)


def revoke_token(token, api_url=None):
    """Manual way back: DELETE /installation/token with the minted token itself."""
    if not isinstance(token, str) or not token:
        raise TokenError("no token to revoke")
    _require_root()
    api = check_api_url(API_URL if api_url is None else api_url)
    _api(api, "DELETE", REVOKE_TOKEN_PATH, token)
    return True


def main(argv=None):
    args = sys.argv[1:] if argv is None else list(argv)
    if len(args) != 1 or args[0].startswith("-") or args[0] not in REPO_RIGHTS:
        print("app_token: pass exactly one allowed repository name", file=sys.stderr)
        return 2
    try:
        token = mint_installation_token(args[0])
    except TokenError as exc:
        print("app_token: %s" % exc, file=sys.stderr)
        return 1
    print(token)
    return 0


if __name__ == "__main__":
    sys.exit(main())
