"""A small server of calendars (CalDAV, RFC 4791), contacts (CardDAV, RFC 6352)
and files (WebDAV, RFC 4918) for the demo mailbox: it holds a few of each in
memory and gives them to the app, on this machine alone."""
import base64
import datetime
import hashlib
import http.server
import re
import socketserver
import threading
import urllib.parse
from email.utils import format_datetime
from xml.sax.saxutils import escape

NAMES = ('xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:r="urn:ietf:params:xml:ns:carddav"'
         ' xmlns:s="http://calendarserver.org/ns/" xmlns:a="http://apple.com/ns/ical/"')
RIGHTS = "".join(f"<d:privilege><d:{one}/></d:privilege>" for one in ("read", "write", "read-current-user-privilege-set"))


class Entry:
    """A folder, a calendar, an address book, or what is in one."""

    def __init__(self, kind, name, body=b"", media="", changed=None, **more):
        self.kind, self.name, self.body, self.media, self.changed, self.more = kind, name, body, media, changed, more
        self.tag = '"' + hashlib.sha256(name.encode() + body).hexdigest()[:16] + '"'

    @property
    def folder(self):
        return self.kind != "file"

    def properties(self, user):
        kinds = {"file": "", "folder": "<d:collection/>", "calendar": "<d:collection/><c:calendar/>",
                 "book": "<d:collection/><r:addressbook/>", "user": "<d:collection/><d:principal/>"}
        mine = urllib.parse.quote(f"/{user}/")
        yield "resourcetype", f"<d:resourcetype>{kinds[self.kind]}</d:resourcetype>"
        yield "displayname", f"<d:displayname>{escape(self.name)}</d:displayname>"
        yield "current-user-principal", f"<d:current-user-principal><d:href>{mine}</d:href></d:current-user-principal>"
        yield "current-user-privilege-set", f"<d:current-user-privilege-set>{RIGHTS}</d:current-user-privilege-set>"
        yield "owner", f"<d:owner><d:href>{mine}</d:href></d:owner>"
        yield "getetag", f"<d:getetag>{escape(self.tag)}</d:getetag>"
        if self.changed:
            moment = self.changed.astimezone(datetime.timezone.utc)
            yield "getlastmodified", f"<d:getlastmodified>{format_datetime(moment, usegmt=True)}</d:getlastmodified>"
        if self.kind == "user":
            yield "calendar-home-set", f"<c:calendar-home-set><d:href>{mine}calendars/</d:href></c:calendar-home-set>"
            yield "addressbook-home-set", f"<r:addressbook-home-set><d:href>{mine}contacts/</d:href></r:addressbook-home-set>"
            yield "calendar-user-address-set", (
                f"<c:calendar-user-address-set><d:href>mailto:{user}</d:href></c:calendar-user-address-set>")
        if self.kind == "calendar":
            yield "calendar-color", f"<a:calendar-color>{self.more['color']}</a:calendar-color>"
            yield "supported-calendar-component-set", (
                '<c:supported-calendar-component-set><c:comp name="VEVENT"/></c:supported-calendar-component-set>')
        if self.kind in ("calendar", "book"):
            yield "getctag", "<s:getctag>1</s:getctag>"
        if self.kind == "file":
            yield "getcontentlength", f"<d:getcontentlength>{len(self.body)}</d:getcontentlength>"
            yield "getcontenttype", f"<d:getcontenttype>{self.media}</d:getcontenttype>"
            yield "calendar-data", f"<c:calendar-data>{escape(self.body.decode(errors='replace'))}</c:calendar-data>"
            yield "address-data", f"<r:address-data>{escape(self.body.decode(errors='replace'))}</r:address-data>"
        if "used" in self.more:
            yield "quota-used-bytes", f"<d:quota-used-bytes>{self.more['used']}</d:quota-used-bytes>"
            yield "quota-available-bytes", f"<d:quota-available-bytes>{self.more['free']}</d:quota-available-bytes>"


class Answer(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, words, *rest):
        if self.server.log:
            with open(self.server.log, "a") as file:
                print(self.command, self.path, words % rest, file=file)

    def reply(self, status, body=b"", media="text/plain", **more):
        self.send_response(status)
        for name, value in more.items():
            self.send_header(name.replace("_", "-"), value)
        self.send_header("Content-Type", media)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def answer(self):
        asked = self.rfile.read(int(self.headers.get("Content-Length") or 0)).decode()
        kind, _, given = (self.headers.get("Authorization") or "").partition(" ")
        user, _, password = base64.b64decode(given).decode().partition(":") if kind == "Basic" else ("", "", "")
        if user not in self.server.users or password != self.server.password:
            return self.reply(401, WWW_Authenticate='Basic realm="Demo"')
        path = urllib.parse.unquote(self.path)
        if self.command == "OPTIONS":
            return self.reply(200, DAV="1, 2, access-control, calendar-access, addressbook")
        if path in ("/", "/.well-known/caldav", "/.well-known/carddav"):
            path = f"/{user}/"
        entries = self.server.entries
        path = path if path in entries else path + "/"
        if path not in entries or not path.startswith(f"/{user}/"):
            return self.reply(404)
        if self.command in ("GET", "HEAD"):
            return self.reply(200, entries[path].body, entries[path].media, ETag=entries[path].tag)
        if self.command not in ("PROPFIND", "REPORT"):
            return self.reply(405)
        inside = [one for one in entries if one.startswith(path) and one != path and "/" not in one[len(path):].rstrip("/")]
        if "multiget" in asked:
            hrefs = [urllib.parse.unquote(one) for one in re.findall(r"<\w*:?href>([^<]*)<", asked)]
            paths = [one for one in hrefs if one in entries]
        elif self.command == "REPORT":
            paths = inside
        else:
            paths = [path, *(inside if self.headers.get("Depth") == "1" else [])]
        # As a rule the request names what it wants. `allprop` wants everything
        # but the text of what is in a calendar or a book.
        wanted = set(re.findall(r"<(?:\w+:)?([\w-]+)\s*/>", asked)) - {"allprop"}
        rows = []
        for one in paths:
            shown = "".join(text for name, text in entries[one].properties(user)
                            if name in wanted or ("allprop" in asked and not name.endswith("-data")))
            rows.append(f"<d:response><d:href>{urllib.parse.quote(one)}</d:href><d:propstat><d:prop>{shown}</d:prop>"
                        "<d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>")
        body = f'<?xml version="1.0" encoding="utf-8"?><d:multistatus {NAMES}>{"".join(rows)}</d:multistatus>'
        self.reply(207, body.encode(), "application/xml; charset=utf-8")

    do_OPTIONS = do_GET = do_HEAD = do_PROPFIND = do_REPORT = answer


class Server(http.server.ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self, port, users, entries, password, log=None):
        super().__init__(("127.0.0.1", port), Answer)
        self.users, self.entries, self.password, self.log = users, entries, password, log

    def server_bind(self):
        # Without asking the network for this machine's name, which macOS asks people about.
        socketserver.TCPServer.server_bind(self)
        self.server_name, self.server_port = self.server_address

    def start(self):
        threading.Thread(target=self.serve_forever, daemon=True).start()
