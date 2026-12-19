"""Exercise WebDAV and S3 over private HTTPS, with a disposable CA and synthetic data."""
from base64 import b64encode
from hashlib import sha256
from hmac import compare_digest, digest
from urllib.parse import parse_qsl, quote, urlsplit
from xml.sax.saxutils import escape
from io import BytesIO
from zipfile import ZipFile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import os
from pathlib import Path
import shutil
import ssl
import subprocess
import tempfile
import threading
import sys

ROOT = Path(__file__).resolve().parent.parent
OPENSSL = shutil.which("openssl") or r"C:\Program Files\Git\usr\bin\openssl.exe"
EVENTS = []
FILES = {}
COLLECTIONS = set()
OBJECTS = {}
S3_EVENTS = []
REPOSITORY = "--repository" in sys.argv


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def read_request(self):
        EVENTS.append((self.command, self.path))
        assert self.headers["Authorization"] == "Basic " + b64encode(b"fixture:fixture-password").decode()
        return self.rfile.read(int(self.headers.get("Content-Length", 0)))

    def reply(self, status, data=b""):
        self.send_response(status)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(data)

    def do_HEAD(self):
        if self.path.startswith("/sandbox/"):
            name, _ = self.s3_request()
            store, key = OBJECTS, name.path
        else:
            self.read_request()
            store, key = FILES, self.path
        self.reply(200, store[key]) if key in store else self.reply(404)

    def do_MKCOL(self):
        self.read_request()
        assert self.path == "/saves/bmcbl-blocks/"
        if self.path in COLLECTIONS:
            return self.reply(405)
        COLLECTIONS.add(self.path)
        self.reply(201)

    def do_PROPFIND(self):
        self.read_request()
        if self.path == "/redirect/":
            self.send_response(307)
            self.send_header("Location", f"https://localhost:{self.server.server_port}/must-not-follow/")
            self.end_headers()
            return
        assert self.path == "/saves/" and self.headers["Depth"] in ("0", "1")
        children = [p for p in FILES if "/" not in p.removeprefix("/saves/")]
        children.extend(COLLECTIONS)
        files = "".join(f"<D:response><D:href>{p}</D:href></D:response>" for p in children)
        self.reply(207, f'<D:multistatus xmlns:D="DAV:">{files}</D:multistatus>'.encode())

    def do_PUT(self):
        if self.path.startswith("/sandbox/"):
            return self.s3_put()
        data = self.read_request()
        assert self.path.startswith("/saves/bmcbl-")
        assert self.headers["If-None-Match"] == "*"
        if self.path.endswith(".block"):
            assert self.path.startswith("/saves/bmcbl-blocks/bmcbl-")
            if "/saves/bmcbl-blocks/" not in COLLECTIONS:
                return self.reply(409)
        if self.path.endswith((".block", ".snapshot")):
            if self.path in FILES:
                return self.reply(412)
            FILES[self.path] = data
            return self.reply(201)
        assert self.path.endswith(".mcworld")
        assert self.headers["If-None-Match"] == "*" and self.path not in FILES
        assert self.path.endswith(sha256(data).hexdigest() + ".mcworld")
        with ZipFile(BytesIO(data)) as archive:
            assert archive.testzip() is None
            assert {"level.dat", "db/CURRENT"} <= set(archive.namelist())
        FILES[self.path] = data
        self.reply(201)

    def do_GET(self):
        if not self.path.startswith("/saves/"):
            return self.s3_get()
        self.read_request()
        self.reply(200, FILES[self.path]) if self.path in FILES else self.reply(404)


    def s3_request(self):
        body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        path = urlsplit(self.path)
        given = self.headers["Authorization"]
        algo, fields = given.split(" ", 1)
        auth = dict(part.strip().split("=", 1) for part in fields.split(","))
        who, scope = auth["Credential"].split("/", 1)
        stamp = self.headers["x-amz-date"]
        assert who == "BMCBLFIXTURE" and algo == "AWS4-HMAC-SHA256"
        assert scope == f"{stamp[:8]}/us-east-1/s3/aws4_request"
        encode = lambda t: quote(t, safe="-._~", encoding="utf-8")
        query = sorted((encode(k), encode(v)) for k, v in parse_qsl(path.query))
        expected_query = "&".join(f"{k}={v}" for k, v in query)
        assert path.query == expected_query
        assert self.headers["x-amz-content-sha256"] == sha256(body).hexdigest()
        signed = auth["SignedHeaders"].split(";")
        assert signed == (["host"] + (["if-none-match"] if self.command == "PUT" else [])
                          + ["x-amz-content-sha256", "x-amz-date"])
        headers = "".join(f"{key}:{self.headers[key].strip()}\n" for key in signed)
        canonical = "\n".join([self.command, path.path, expected_query, headers,
                              auth["SignedHeaders"], sha256(body).hexdigest()])
        to_sign = "\n".join([algo, stamp, scope, sha256(canonical.encode()).hexdigest()])
        key = b"AWS4fixture-s3-secret"
        for part in scope.split("/"):
            key = digest(key, part.encode(), "sha256")
        assert compare_digest(digest(key, to_sign.encode(), "sha256").hex(), auth["Signature"])
        S3_EVENTS.append((self.command, path.path, dict(parse_qsl(path.query))))
        return path, body

    def s3_put(self):
        path, data = self.s3_request()
        assert self.headers["If-None-Match"] == "*"
        assert path.path.startswith("/sandbox/test/worlds/bmcbl-")
        if path.path.endswith(".block"):
            assert path.path.startswith("/sandbox/test/worlds/bmcbl-blocks/bmcbl-")
        if path.path.endswith((".snapshot", ".block")):
            if path.path in OBJECTS:
                return self.reply(412)
            OBJECTS[path.path] = data
            return self.reply(200)
        assert path.path.endswith(sha256(data).hexdigest() + ".mcworld")
        with ZipFile(BytesIO(data)) as archive:
            assert archive.testzip() is None and {"level.dat", "db/CURRENT"} <= set(archive.namelist())
        if path.path in OBJECTS:
            self.reply(412)
        else:
            OBJECTS[path.path] = data
            self.reply(200)

    def s3_get(self):
        path, _ = self.s3_request()
        name = path.path
        if name == "/s3-redirect":
            self.send_response(307)
            self.send_header("Location", f"https://localhost:{self.server.server_port}/must-not-follow/")
            self.end_headers()
        elif name.startswith("/sandbox/test/worlds/"):
            self.reply(200, OBJECTS[name]) if name in OBJECTS else self.reply(404)
        else:
            args = dict(parse_qsl(path.query))
            assert args["list-type"] == "2" and args["prefix"].startswith("test/worlds/bmcbl-")
            token = "abc+/=def&tail"
            def result(next_token=None, keys=()):
                return (b'<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">'
                        + f"<IsTruncated>{str(bool(next_token)).lower()}</IsTruncated>".encode()
                        + (f"<NextContinuationToken>{escape(next_token)}</NextContinuationToken>".encode()
                           if next_token else b"")
                        + "".join(f"<Contents><Key>{escape(key)}</Key></Contents>" for key in keys).encode()
                        + b"</ListBucketResult>")
            if name == "/repeat":
                self.reply(200, result(token))
            else:
                assert name == "/sandbox"
                if args["max-keys"] == "1":
                    assert "continuation-token" not in args
                    self.reply(200, result())
                elif "continuation-token" not in args:
                    if not OBJECTS and REPOSITORY:
                        return self.reply(200, result())
                    assert OBJECTS
                    self.reply(200, result(token, ["unrelated-key"]))
                else:
                    assert args["continuation-token"] == token
                    self.reply(200, result(keys=[*(
                        key.removeprefix("/sandbox/") for key in OBJECTS
                    ), "test/worlds/foreign/path.mcworld"]))


def main():
    with tempfile.TemporaryDirectory(prefix="bmcbl-tls-") as d:
        def openssl(*args):
            subprocess.run([OPENSSL, *args], check=True, capture_output=True, cwd=d)

        for name in ["ca", "server"]:
            extra = ["-x509", "-days", "1", "-addext", "basicConstraints=critical,CA:TRUE"] if name == "ca" else []
            openssl("req", "-new", "-newkey", "rsa:2048", "-nodes", "-keyout", name + ".key",
                    "-subj", "/CN=BMCBL-Local-" + name, "-out", name + ".pem", *extra)
        Path(d, "ext").write_text("subjectAltName=IP:127.0.0.1,DNS:localhost\nextendedKeyUsage=serverAuth\n")
        openssl("x509", "-req", "-in", "server.pem", "-CA", "ca.pem", "-CAkey", "ca.key",
                "-CAcreateserial", "-days", "1", "-out", "server.crt", "-extfile", "ext")
        tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        tls.load_cert_chain(Path(d, "server.crt"), Path(d, "server.key"))
        with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as srv:
            srv.socket = tls.wrap_socket(srv.socket, server_side=True)
            thread = threading.Thread(target=srv.serve_forever, daemon=True)
            thread.start()
            try:
                env = dict(os.environ, BMCBL_TEST_DAV_PORT=str(srv.server_port),
                           BMCBL_TEST_DAV_CA=Path(d, "ca.pem").read_text())
                subprocess.run(["cargo", "test", "--locked", "--lib", "--no-default-features",
                                "repository::tests::test_private_tls" if REPOSITORY else "test_private_tls",
                                "--", "--ignored", "--test-threads=1",
                                *([] if REPOSITORY else ["--skip", "repository::tests::test_private_tls"])],
                               cwd=ROOT, env=env, check=True)
            finally:
                srv.shutdown()
                thread.join()
        if REPOSITORY:
            for events in (EVENTS, S3_EVENTS):
                puts = [event[1] for event in events if event[0] == "PUT"]
                blocks = [name for name in puts if name.endswith(".block")]
                manifests = [name for name in puts if name.endswith(".snapshot")]
                assert blocks and len(blocks) == len(set(blocks))
                assert len(manifests) >= 2 and puts[-1].endswith(".snapshot")
                assert all("/bmcbl-blocks/" in name for name in blocks)
                assert all("/bmcbl-blocks/" not in name for name in manifests)
            print("Incremental repositories verified over private HTTPS WebDAV and S3; blocks uploaded once, manifests published last.")
            return
        assert [m for m, _ in EVENTS] == ["PROPFIND", "PROPFIND", "PUT", "PROPFIND", "GET", "HEAD", "MKCOL", "PUT", "PUT", "HEAD", "PROPFIND", "GET", "GET", "PROPFIND"]
        assert EVENTS[-1][1] == "/redirect/"
        assert [m for m, _, _ in S3_EVENTS] == ["GET", "PUT", "PUT", "GET", "GET", "GET", "HEAD", "PUT", "PUT", "HEAD", "GET", "GET", "GET", "GET", "HEAD", "PUT", "HEAD", "GET", "GET", "GET", "GET", "GET", "GET"]
        assert S3_EVENTS[-1][1] == "/s3-redirect" and len(OBJECTS) == 3
        assert S3_EVENTS[4][2]["continuation-token"] == "abc+/=def&tail"
        print("WebDAV and SigV4 S3 verified over HTTPS; 96-chunk archives; S3 pagination and no overwrite; no redirects.")


if __name__ == "__main__":
    main()
