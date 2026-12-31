"""odd-box.py OUT : a mailbox of messages whose parts are out of the ordinary, for comparing two ways of reading them (item 257). All made up."""
import base64, os, quopri, sys, time
from pathlib import Path
out = Path(sys.argv[1]); [(out / d).mkdir(parents=True, exist_ok=True) for d in ("cur", "new", "tmp")]
for f in ("Sent", "Drafts", "Junk", "Trash", "Archive"): [(out / ("." + f) / d).mkdir(parents=True, exist_ok=True) for d in ("cur", "new", "tmp")]
b64 = lambda b: base64.encodebytes(b).replace(b"\n", b"\r\n"); PNG = base64.b64decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==")
def part(head, body): return head.encode() + b"\r\n\r\n" + (body.encode() if isinstance(body, str) else body)
def multi(kind, *ps, b="b1", more=""): return f'Content-Type: multipart/{kind}; boundary="{b}"{more}'.encode() + b"\r\n\r\npreamble\r\n" + b"".join(f"--{b}\r\n".encode() + p + b"\r\n" for p in ps) + f"--{b}--\r\n".encode()
T = lambda t, cs="utf-8", x="": part(f"Content-Type: text/plain; charset={cs}{x}", t); H = lambda t, cs="utf-8": part(f"Content-Type: text/html; charset={cs}", t)
ICS = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//made up//\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:made-up-1@flectar.test\r\nDTSTAMP:20261201T100000Z\r\nDTSTART:20270105T100000Z\r\nDTEND:20270105T110000Z\r\nSUMMARY:Made-up meeting\r\nORGANIZER:mailto:a@flectar.test\r\nATTENDEE:mailto:testuser@flectar.test\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
INNER = b"From: Inner <inner@flectar.test>\r\nTo: x@flectar.test\r\nSubject: Inside\r\nDate: Tue, 01 Dec 2026 09:00:00 +0000\r\nMessage-ID: <inner@flectar.test>\r\n"
pdf = lambda n: b64(bytes(range(256)) * (n // 256 + 1))[: None]
M = {
    "plain": T("Hello there.\r\n"), "plain without a type": b"\r\nJust text.\r\n", "html alone": H("<p>Hello <b>you</b></p><style>p{color:red}</style>"),
    "both": multi("alternative", T("Plain one"), H("<p>Html one</p>")),
    "flowed": T("A line that flows \r\non to the next.\r\n> quoted \r\n> more\r\n", x="; format=flowed; delsp=no"),
    "flowed delsp": T("A line that flows \r\non.\r\n", x="; format=flowed; delsp=yes"),
    "nested": multi("mixed", multi("related", multi("alternative", T("deep plain"), H('<p>deep <img src="cid:pic1"></p>'), b="b3"), part('Content-Type: image/png; name="pic.png"\r\nContent-ID: <pic1>\r\nContent-Disposition: inline; filename="pic.png"\r\nContent-Transfer-Encoding: base64', b64(PNG)), b="b2"), part('Content-Type: application/pdf; name="report.pdf"\r\nContent-Disposition: attachment; filename="report.pdf"\r\nContent-Transfer-Encoding: base64', pdf(5000))),
    "picture without a name": multi("related", H('<img src="cid:p2">'), part("Content-Type: image/png\r\nContent-ID: <p2>\r\nContent-Transfer-Encoding: base64", b64(PNG))),
    "message inside": multi("mixed", T("See below"), part("Content-Type: message/rfc822", INNER + T("inner text"))),
    "message with files inside": multi("mixed", T("See below"), part('Content-Type: message/rfc822\r\nContent-Disposition: attachment; filename="inside.eml"', INNER + multi("mixed", T("inner text"), part('Content-Type: application/pdf; name="in.pdf"\r\nContent-Transfer-Encoding: base64', pdf(900)), b="bi"))),
    "digest": multi("digest", part("", INNER + T("first"))[2:], b="bd"),
    "all a message": part("Content-Type: message/rfc822", INNER + T("only this")),
    "latin1": part("Content-Type: text/plain; charset=iso-8859-1\r\nContent-Transfer-Encoding: 8bit", "Grüße aus Köln, ça va\r\n".encode("latin1")),
    "windows-1252 qp": part("Content-Type: text/html; charset=windows-1252\r\nContent-Transfer-Encoding: quoted-printable", quopri.encodestring("<p>“Quoted” – 5 €</p>".encode("cp1252"))),
    "iso-2022-jp": part("Content-Type: text/plain; charset=ISO-2022-JP\r\nContent-Transfer-Encoding: 7bit", "こんにちは、世界\r\n".encode("iso2022_jp")),
    "shift_jis b64": part("Content-Type: text/plain; charset=Shift_JIS\r\nContent-Transfer-Encoding: base64", b64("日本語の本文です".encode("shift_jis"))),
    "koi8-r": part("Content-Type: text/plain; charset=koi8-r\r\nContent-Transfer-Encoding: 8bit", "Привет, как дела\r\n".encode("koi8_r")),
    "gb2312": part("Content-Type: text/plain; charset=gb2312\r\nContent-Transfer-Encoding: base64", b64("你好，世界".encode("gb2312"))),
    "utf8 without a name": part("Content-Type: text/plain\r\nContent-Transfer-Encoding: 8bit", "Grüße ohne Angabe\r\n".encode()),
    "latin1 without a name": part("Content-Type: text/plain\r\nContent-Transfer-Encoding: 8bit", "Gr\xfc\xdfe aus K\xf6ln und M\xfcnchen\r\n".encode("latin1")),
    "wrong name of the encoding": part("Content-Type: text/plain; charset=us-ascii\r\nContent-Transfer-Encoding: 8bit", "Größe\r\n".encode()),
    "unknown encoding": part("Content-Type: text/plain; charset=x-made-up", "Plain letters\r\n"),
    "invitation": multi("mixed", multi("alternative", T("Come"), H("<p>Come</p>"), part("Content-Type: text/calendar; charset=utf-8; method=REQUEST", ICS), b="b2"), part('Content-Type: application/ics; name="invite.ics"\r\nContent-Disposition: attachment; filename="invite.ics"\r\nContent-Transfer-Encoding: base64', b64(ICS.encode()))),
    "invitation alone": part("Content-Type: text/calendar; charset=utf-8; method=REQUEST", ICS.replace("made-up-1", "made-up-2")),
    "ticket as octet-stream": multi("mixed", T("Ticket"), part('Content-Type: application/octet-stream; name="ticket.ics"\r\nContent-Transfer-Encoding: base64', b64(ICS.replace("made-up-1", "made-up-3").encode()))),
    "pgp mime": multi("encrypted", part("Content-Type: application/pgp-encrypted", "Version: 1\r\n"), part('Content-Type: application/octet-stream; name="encrypted.asc"\r\nContent-Disposition: inline; filename="encrypted.asc"', "-----BEGIN PGP MESSAGE-----\r\n\r\nbWFkZSB1cA==\r\n-----END PGP MESSAGE-----\r\n"), more='; protocol="application/pgp-encrypted"'),
    "pgp inline": T("-----BEGIN PGP MESSAGE-----\r\n\r\nbWFkZSB1cA==\r\n-----END PGP MESSAGE-----\r\n"),
    "pgp signed": multi("signed", T("Signed text\r\n"), part('Content-Type: application/pgp-signature; name="signature.asc"', "-----BEGIN PGP SIGNATURE-----\r\n\r\nbWFkZSB1cA==\r\n-----END PGP SIGNATURE-----\r\n"), more='; protocol="application/pgp-signature"'),
    "empty": T(""), "empty html": H(""), "only a line break": T("\r\n"), "no text, a file": multi("mixed", part('Content-Type: application/pdf; name="only.pdf"\r\nContent-Transfer-Encoding: base64', pdf(300))),
    "a file alone": part('Content-Type: application/pdf; name="alone.pdf"\r\nContent-Disposition: attachment; filename="alone.pdf"\r\nContent-Transfer-Encoding: base64', pdf(700)),
    "text as a file": multi("mixed", T("Body"), part('Content-Type: text/plain; charset=utf-8; name="notes.txt"\r\nContent-Disposition: attachment; filename="notes.txt"', "notes\r\n")),
    "two texts": multi("mixed", T("First"), T("Second")), "names in rfc 2231": multi("mixed", T("Body"), part("Content-Type: application/pdf\r\nContent-Disposition: attachment; filename*=utf-8''%C3%9Cbersicht%20neu.pdf\r\nContent-Transfer-Encoding: base64", pdf(300))),
    "names in encoded words": multi("mixed", T("Body"), part('Content-Type: application/pdf; name="=?utf-8?B?w5xiZXJzaWNodC5wZGY=?="\r\nContent-Transfer-Encoding: base64', pdf(300))),
    "names with quotes": multi("mixed", T("Body"), part('Content-Type: application/pdf; name="a \\"b\\" c.pdf"\r\nContent-Transfer-Encoding: base64', pdf(300))),
    "an empty file": multi("mixed", T("Body"), part('Content-Type: application/pdf; name="empty.pdf"\r\nContent-Transfer-Encoding: base64', "")),
    "receipt": multi("report", T("Read."), part("Content-Type: message/disposition-notification", "Reporting-UA: made up\r\nFinal-Recipient: rfc822;a@flectar.test\r\nOriginal-Message-ID: <odd-0@flectar.test>\r\nDisposition: manual-action/MDN-sent-manually; displayed\r\n"), more="; report-type=disposition-notification"),
    "broken base64": part("Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: base64", "SGVsbG8gd29ybGQ*\r\n"), "qp says so and isn't": part("Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable", "100% = all, a=b\r\n"),
    "long text": T("A line of a long text that goes on.\r\n" * 4000), "large": multi("mixed", T("With a large file"), part('Content-Type: application/zip; name="large.zip"\r\nContent-Transfer-Encoding: base64', pdf(2_000_000))),
}
now = int(time.time()) - 86400 * 3
for i, (n, body) in enumerate(M.items()):
    raw = f"From: Sender {i} <s{i}@flectar.test>\r\nTo: testuser@flectar.test\r\nSubject: Odd {n}\r\nDate: {time.strftime('%a, %d %b %Y %H:%M:%S +0000', time.gmtime(now - i * 600))}\r\nMessage-ID: <odd-{i}@flectar.test>\r\nMIME-Version: 1.0\r\n".encode() + body
    f = out / "cur" / f"{now - i * 600}.{i:04d}.odd{"!" if os.name == "nt" else ":"}2,{'S' if i % 3 else ''}"; f.write_bytes(raw.replace(b"\r\n", b"\n")); os.utime(f, (now - i * 600,) * 2)
print(len(M), "messages")
