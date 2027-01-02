"""Generate and discard private fixtures inside an isolated hosted job."""
import base64
import datetime as dt
import http.server
from pathlib import Path
import os
import re
import socket
import ssl
import sys
import subprocess as sp
import tempfile
import threading
import time

if (os.getenv("GITHUB_ACTIONS") != "true" or os.getenv("RUNNER_ENVIRONMENT") != "github-hosted"
        or sys.platform not in ("darwin", "win32") or not __debug__):
    raise SystemExit("Run the S/MIME certificate workflow on a GitHub-hosted Mac or Windows runner.")

attempts = []


class Monitor(http.server.BaseHTTPRequestHandler):
    def handle(self):
        attempts.append(self.client_address)


def openssl(*args):
    run = sp.run(["openssl", *args], capture_output=True, timeout=30)
    if run.returncode:
        raise RuntimeError(args[0] + " failed: " + run.stderr.decode(errors="replace")[-1400:])
    return run.stdout


def date(days):
    return (dt.datetime.now(dt.timezone.utc) + dt.timedelta(days=days)).strftime("%Y%m%d%H%M%SZ")


def authority(name):
    Path(f"{name}.db").touch()
    Path(f"{name}.serial").write_text("1000\n" if name == "root" else "2000\n")
    Path(f"{name}.number").write_text("01\n")
    Path(f"{name}.cnf").write_text(f"""[ca]
default_ca = here
[here]
database = {name}.db
serial = {name}.serial
crlnumber = {name}.number
certificate = {name}.pem
private_key = {name}.key
default_md = sha256
default_days = 4
default_crl_days = 2
new_certs_dir = .
policy = simple
crl_extensions = crl
[simple]
commonName = supplied
[crl]
authorityKeyIdentifier = keyid:always
""")


def crl(issuer, output, *times):
    openssl("ca", "-batch", "-config", f"{issuer}.cnf", "-gencrl", *times, "-out", "list.pem")
    openssl("crl", "-in", "list.pem", "-outform", "DER", "-out", output)


def request(name):
    key = ["ec", "-pkeyopt", "ec_paramgen_curve:prime256v1"] if name == "ec" else ["rsa:2048"]
    openssl("req", "-new", "-newkey", *key, "-nodes", "-subj", f"/CN=Mail trial {name}",
            "-keyout", f"{name}.key", "-out", f"{name}.csr")


def issue(name, issuer, extensions, *dates):
    if name == "critical":
        extensions += "\n1.3.6.1.4.1.32473.1=critical,DER:05:00"
    request(name)
    Path("issue.cnf").write_text("[cert]\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid:always\n"
                                 + extensions + "\n")
    openssl("ca", "-batch", "-notext", "-config", f"{issuer}.cnf", "-in", f"{name}.csr",
            "-out", f"{name}.pem", "-extfile", "issue.cnf", "-extensions", "cert", *dates)
    openssl("x509", "-in", f"{name}.pem", "-outform", "DER", "-out", f"{name}.der")


def fixtures(url):
    authority("root")
    openssl("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "6", "-sha256",
            "-subj", "/CN=Mail trial root", "-keyout", "root.key", "-out", "root.pem",
            "-addext", "basicConstraints=critical,CA:TRUE,pathlen:1",
            "-addext", "subjectKeyIdentifier=hash", "-addext", "keyUsage=critical,keyCertSign,cRLSign")
    openssl("x509", "-in", "root.pem", "-outform", "DER", "-out", "root.der")
    issue("issuer", "root", f"""basicConstraints=critical,CA:TRUE,pathlen:0
keyUsage=critical,keyCertSign,cRLSign
nameConstraints=critical,permitted;email:example.test
crlDistributionPoints=URI:{url}/root.crl
authorityInfoAccess=OCSP;URI:{url}/issuer-status""")
    authority("issuer")
    Path("body").write_bytes(
        b"From: Pat <pat@example.test>\r\nTo: Team <team@example.test>\r\nCc: list@example.test\r\n"
        b'Content-Type: text/plain; charset=us-ascii; hp="cipher"; hp-legacy-display="1"\r\n\r\n'
        b"To: team@example.test\r\n\r\nTrial\r\n"
    )
    for name in ("normal", "server", "outside", "expired", "revoked", "commitment", "encryption",
                 "future", "critical", "unbound"):
        address = "pat@other.test" if name == "outside" else "pat@example.test"
        usage = "serverAuth" if name == "server" else "emailProtection"
        bit = "nonRepudiation" if name == "commitment" else "digitalSignature"
        if name == "encryption":
            bit = "keyEncipherment"
        dates = ["-startdate", date(-3), "-enddate", date(-1)] if name == "expired" else []
        if name == "future":
            dates = ["-startdate", date(1), "-enddate", date(3)]
        issue(name, "issuer", f"""basicConstraints=critical,CA:FALSE
keyUsage=critical,{bit}
extendedKeyUsage={usage}
subjectAltName=email:{address}
crlDistributionPoints=URI:{url}/issuer.crl
authorityInfoAccess=caIssuers;URI:{url}/issuer.der,OCSP;URI:{url}/ocsp""", *dates)
        signing = ["cms", "-sign", "-in", "body", "-binary", "-nodetach", "-cades",
                   "-nosmimecap", "-md", "sha256", "-signer", f"{name}.pem",
                   "-inkey", f"{name}.key", "-certfile", "issuer.pem"]
        if name == "unbound":
            signing.remove("-cades")
        # Keep the signed bytes binary on all platforms. Only the outer MIME
        # wrapper is text and its line endings are explicitly CRLF.
        openssl(*signing, "-outform", "DER", "-out", "message.p7m")
        payload = base64.encodebytes(Path("message.p7m").read_bytes()).replace(b"\n", b"\r\n")
        headers = (f"From: Pat <{address}>\r\nMIME-Version: 1.0\r\n"
                   "Content-Type: application/pkcs7-mime; smime-type=signed-data\r\n"
                   "Content-Transfer-Encoding: base64\r\n\r\n").encode()
        Path(f"{name}.eml").write_bytes(headers + payload)
        openssl("cms", "-verify", "-binary", "-inform", "SMIME", "-in", f"{name}.eml",
                "-noverify", "-signer", "selected.pem", "-out", "checked.bin")
        assert Path("checked.bin").read_bytes() == Path("body").read_bytes()
        leaf = openssl("x509", "-in", "selected.pem", "-outform", "DER")
        assert leaf == Path(f"{name}.der").read_bytes()
    issue("ec", "issuer", f"""basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature
extendedKeyUsage=emailProtection
subjectAltName=email:pat@example.test
crlDistributionPoints=URI:{url}/issuer.crl
authorityInfoAccess=caIssuers;URI:{url}/issuer.der,OCSP;URI:{url}/ocsp""")
    crl("root", "root.crl")
    crl("issuer", "stale.crl", "-crl_lastupdate", date(-2), "-crl_nextupdate", date(-1))
    openssl("ca", "-batch", "-config", "issuer.cnf", "-revoke", "revoked.pem")
    crl("issuer", "issuer.crl")
    chain = b"".join(openssl("crl", "-inform", "DER", "-in", f"{issuer}.crl", "-outform", "PEM")
                     for issuer in ("root", "issuer"))
    Path("lists.pem").write_bytes(chain)
    verify = ["verify", "-CAfile", "root.pem", "-untrusted", "issuer.pem", "-purpose", "smimesign",
              "-crl_check_all", "-CRLfile", "lists.pem"]
    for name in ("normal", "ec"):
        assert b": OK" in openssl(*verify, f"{name}.pem")
    bad = sp.run(["openssl", *verify, "revoked.pem"], capture_output=True, timeout=30)
    assert bad.returncode and b"certificate revoked" in bad.stderr, bad.stderr
    print("OpenSSL controls passed for the signed bytes, signer, valid and revoked chains", flush=True)
    if sys.platform == "darwin":
        for name, ca in (("normal", "issuer"), ("ec", "issuer"), ("unbound", "issuer"),
                         ("revoked", "issuer"), ("issuer", "root")):
            openssl("ocsp", "-index", f"{ca}.db", "-CA", f"{ca}.pem", "-rsigner", f"{ca}.pem",
                    "-rkey", f"{ca}.key", "-issuer", f"{ca}.pem", "-cert", f"{name}.pem",
                    "-no_nonce", "-ndays", "1", "-respout", f"{name}.ocsp")
    print("Created the signed fixtures and independent test CRLs in temporary storage", flush=True)


def outgoing_mail(workspace):
    test = "smime::signing::hosted::outgoing_mail"
    result = sp.run(["cargo", "test", "--locked", "-p", "flectar-mail-core", "--lib",
                     test, "--", "--ignored", "--exact", "--nocapture"],
                    env={**os.environ, "MAIL_SIGN_DIR": str(Path.cwd())}, cwd=workspace, timeout=240,
                    stdout=sp.PIPE, stderr=sp.STDOUT, text=True, errors="replace")
    print(result.stdout, flush=True)
    result.check_returncode()
    assert "test result: ok. 1 passed" in result.stdout
    for name in ("normal", "ec"):
        path = f"sent-{name}.eml"
        wire = Path(path).read_bytes()
        signed = Path(f"sent-{name}.mime").read_bytes()
        assert b"hidden@example.test" not in wire and b"Bcc:" not in wire
        # In verify mode the output is the content. Select binary file
        # I/O for that output on Windows, keeping S/MIME canonicalization
        # on input. -binary would change how the detached part is read.
        verify = ["cms", "-verify", "-inform", "SMIME", "-CAfile", "root.pem",
                  "-cades", "-outform", "DER", "-out", "checked.bin", "-in"]
        openssl(*verify, path)
        assert Path("checked.bin").read_bytes() == signed
        assert wire.count(signed) == 1 and signed.count(b"Subject: Project notes") == 1
        changed = signed.replace(b"Subject: Project notes", b"Subject: Revised notes")
        Path("changed.eml").write_bytes(wire.replace(signed, changed))
        bad = sp.run(["openssl", *verify, "changed.eml"], timeout=30, capture_output=True)
        assert bad.returncode and b"verification failure" in bad.stderr.lower(), bad.stderr
        print(f"OpenSSL verified the {name} message and refused a changed signed subject", flush=True)


def windows_signing(workspace, url):
    # The runner keeps the CNG keys. Only certificate requests go to
    # the temporary issuer used for the other mail tests.
    Path("cng.cnf").write_text(f"""[cert]
basicConstraints=critical,CA:FALSE
subjectKeyIdentifier=hash
authorityKeyIdentifier=keyid:always
keyUsage=critical,digitalSignature
extendedKeyUsage=emailProtection
subjectAltName=email:pat@example.test,email:alias@example.test
crlDistributionPoints=URI:{url}/issuer.crl
authorityInfoAccess=caIssuers;URI:{url}/issuer.der,OCSP;URI:{url}/ocsp
""")
    before = installed()
    sp.run(["pwsh", "-NoProfile", "-File", "scripts/test-smime-windows-signing.ps1"],
           env={**os.environ, "MAIL_TEST_DIR": str(Path.cwd())}, cwd=workspace, check=True)
    assert installed() == before
    for name in ("rsa", "ec"):
        openssl("cms", "-verify", "-inform", "SMIME", "-in", f"cng-{name}.eml",
                "-CAfile", "root.pem", "-cades", "-outform", "DER", "-out", "checked.bin")
        assert Path("checked.bin").read_bytes() == Path(f"cng-{name}.mime").read_bytes()
        print(f"OpenSSL verified the Windows {name} signature and signed bytes", flush=True)


def encrypted_mail(workspace):
    # Include two recipients. Only the historical recipient's private key
    # will be available to the decryption test.
    issue("old", "issuer", """basicConstraints=critical,CA:FALSE
keyUsage=critical,keyEncipherment
extendedKeyUsage=emailProtection""", "-startdate", date(-3), "-enddate", date(-1))
    with tempfile.TemporaryDirectory() as folder:
        out = Path(folder)
        # A wrapper inside encryption is still outside the signature.
        original = b"To: wrapper@example.test\r\n" + Path("normal.eml").read_bytes()
        (out / "signed.eml").write_bytes(original)
        (out / "old.der").write_bytes(Path("old.der").read_bytes())
        options = ["-keyopt", "rsa_padding_mode:oaep", "-keyopt", "rsa_oaep_md:sha256",
                   "-keyopt", "rsa_mgf1_md:sha256"]
        for bits in (128, 256):
            for name, mode in (("serial", []), ("identifier", ["-keyid"]), ("stream", ["-stream"])):
                message = str(out / f"{name}-{bits}.eml")
                openssl("cms", "-encrypt", "-binary", "-outform", "SMIME", "-in", str(out / "signed.eml"),
                        "-out", message, f"-aes-{bits}-gcm", *mode,
                        "-recip", "encryption.pem", *options, "-recip", "old.pem", *options)
                openssl("cms", "-decrypt", "-binary", "-inform", "SMIME", "-in", message,
                        "-recip", "old.pem", "-inkey", "old.key", "-out", "checked.bin")
                assert Path("checked.bin").read_bytes() == original
        Path("old.key").replace(out / "old.key")
        print("OpenSSL opened all six messages for the historical recipient", flush=True)
        test = "smime::decrypt::hosted::authenticated_mail"
        result = sp.run(["cargo", "test", "--locked", "-p", "flectar-mail-core", "--lib",
                         test, "--", "--ignored", "--exact", "--nocapture"],
                        env={**os.environ, "MAIL_DECRYPT_DIR": folder}, cwd=workspace, timeout=240,
                        stdout=sp.PIPE, stderr=sp.STDOUT, text=True, errors="replace")
        print(result.stdout, flush=True)
        result.check_returncode()
        assert "test result: ok. 1 passed" in result.stdout


def installed():
    if sys.platform == "win32":
        return {(store, der) for store in ("ROOT", "CA", "MY", "TrustedPeople")
                for der, enc, _ in ssl.enum_certificates(store) if enc == "x509_asn"}
    if sys.platform == "darwin":
        listed = sp.run(["security", "find-certificate", "-a", "-p"], capture_output=True)
        if listed.returncode != 44:  # errSecItemNotFound in an empty search list
            listed.check_returncode()
        data = listed.stdout
        return {("search list", ssl.PEM_cert_to_DER_cert(block.decode()))
                for block in re.findall(b"-----BEGIN CERTIFICATE-----.*?-----END CERTIFICATE-----", data, re.S)}


with tempfile.TemporaryDirectory() as temp, http.server.ThreadingHTTPServer(("127.0.0.1", 0), Monitor) as monitor:
    base = Path(temp)
    workspace = Path.cwd()
    threading.Thread(target=monitor.serve_forever, daemon=True).start()
    try:
        os.chdir(temp)
        print(openssl("version").decode().strip(), flush=True)
        url = f"http://127.0.0.1:{monitor.server_port}"
        fixtures(url)
        outgoing_mail(workspace)
        encrypted_mail(workspace)
        if sys.platform == "win32" and os.getenv("MAIL_TEST_PERSONAL") == "true":
            windows_signing(workspace, url)
    finally:
        os.chdir(workspace)
    # Only public material is needed by the trust tests.
    for path in base.iterdir():
        if path.suffix not in {".eml", ".crl", ".der", ".ocsp"}:
            path.unlink()
    held = {p.read_bytes() for p in base.glob("*.der")}
    prior = installed()
    assert not any(der in held for _, der in prior)
    try:
        assert not attempts, "Unexpected certificate lookup during the signing tests"
        # A control proves this listener can see a connection to the test URLs.
        with socket.create_connection(monitor.server_address, timeout=5) as control:
            assert control.recv(1) == b""
        assert len(attempts) == 1
        attempts.clear()
        print("Policy URL listener received the control connection", flush=True)
        command = ["cargo", "test", "--locked", "-p", "flectar-mail-core", "--lib",
                   "smime::trust::hosted::mail_certificates", "--", "--ignored", "--exact", "--nocapture"]
        result = sp.run(command, env={**os.environ, "MAIL_TEST_DIR": temp},
                        cwd=workspace, timeout=240,
                        stdout=sp.PIPE, stderr=sp.STDOUT, text=True, errors="replace")
        print(result.stdout, flush=True)
        time.sleep(2)
    finally:
        monitor.shutdown()
    final = installed()
    print(f"Policy URL connections: {len(attempts)}. Test certificates found in stores: "
          f"{sum(der in held for _, der in final)}. Overall store delta: {len(final ^ prior)}.", flush=True)
    assert not attempts and final == prior
    result.check_returncode()
    assert "test result: ok. 1 passed" in result.stdout
