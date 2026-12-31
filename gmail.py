"""gmail.py MAILDIR LOG : Gmail's API with its batch address and Google's sign-in on 443 (of these names), and the IMAP connection the app waits on, on 993. DELAY=ms.
From Google's reference: messages.list (newest first, pageToken), messages.get and threads.get in metadata, full and raw, history.list with historyId, labels, sendAs, vacation, multipart/mixed batches, gzip when asked for.
GUESSED: the 15 labels every account has and what they cost, snippet of 180 characters, no "still here" on the waiting connection, a push within 0.3 s. Conversations follow In-Reply-To alone."""
import asyncio, base64, email, json, os, re, ssl, sys, time, urllib.parse as up
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from box import Box, b64
import httpd, gimap, email.header
box = Box(sys.argv[1]); LOG = open(sys.argv[2] + ".idle", "a", buffering=1); H0 = 5_000_000; BYID, THREAD, OF, LAB = {}, {}, {}, {"INBOX": "INBOX", "Sent": "SENT", "Drafts": "DRAFT", "Junk": "SPAM", "Trash": "TRASH", "Archive": None}
for i, n in enumerate(sorted(set(box.folders) - set(LAB))): LAB[n] = f"Label_{i+1}"
def mid(n): return f"19{n:06x}{(n * 2654435761) % (1 << 32):08x}"
def index():
    now = box.look()
    for m in sorted((m for n, m in box.by.items() if mid(n) not in BYID), key=lambda m: m.when):
        BYID[mid(m.num)] = m; r = m.get("In-Reply-To").strip(); t = THREAD.get(r) or mid(m.num); THREAD[m.get("Message-ID").strip()] = t; OF.setdefault(t, []).append(mid(m.num)); m.key = t
    return now
def labels(m): return [x for x in (LAB[m.folder.name], None if "S" in m.flags else "UNREAD", "STARRED" if "F" in m.flags else None) if x]
def part(q, pid, data):  # q is a gimap.Part: one reading of a message for both ways
    p = q.msg; v = {"partId": pid, "mimeType": q.type, "filename": str(email.header.make_header(email.header.decode_header(p.get_filename() or ""))), "headers": [{"name": k, "value": re.sub(r"\r?\n", "\r\n", str(x))} for k, x in p.items()]}
    kids = q.kids or ([q.inner] if q.type == "message/rfc822" else [])
    if kids: return v | {"body": {"size": 0}, "parts": [part(x, f"{pid}.{i}".lstrip("."), data) for i, x in enumerate(kids)]}
    p.set_payload(q.body.decode("ascii", "surrogateescape")); b = p.get_payload(decode=True) or b""; body = {"size": len(b)}
    text = v["mimeType"].startswith("text/")
    if v["filename"] or not text: body |= {"attachmentId": "ANGjdJ" + b64(pid, len(b), n=180)} if q.body else {}
    elif data and b:  # Google hands text over in UTF-8. GUESSED: text without a name of its encoding goes as it is
        try: b = b.decode(p.get_content_charset() or "utf8", "replace").encode()
        except LookupError: pass
        body["data"] = base64.urlsafe_b64encode(b).decode()
    return v | {"body": body}
def message(m, form, only=()):
    v = {"id": mid(m.num), "threadId": m.key, "labelIds": labels(m), "snippet": "Notes budget sprint update " * 6, "historyId": str(H0 + m.num), "internalDate": str(int(m.when * 1000)), "sizeEstimate": m.size}
    if form == "raw": v["raw"] = base64.urlsafe_b64encode(m.raw()).decode()
    elif form == "full": v["payload"] = part(gimap.Part(m.raw()), "", True)
    elif form == "metadata": hs = [{"name": k, "value": re.sub(r"\r?\n", "\r\n", x)} for k, x in m.headers if not only or k.lower() in only]; v["payload"] = {"partId": "", "mimeType": m.get("Content-Type").partition(";")[0] or "text/plain", "headers": hs}
    return v
def ok(v, st=200): return st, {"content-type": "application/json; charset=UTF-8", "vary": "Origin", "cache-control": "private", "server": "ESF"}, json.dumps(v, indent=2, ensure_ascii=False).encode()
def gone(): return ok({"error": {"code": 404, "message": "Requested entity was not found.", "errors": [{"message": "Requested entity was not found.", "domain": "global", "reason": "notFound"}], "status": "NOT_FOUND"}}, 404)
SYSTEM = "CHAT SENT INBOX IMPORTANT TRASH DRAFT SPAM CATEGORY_FORUMS CATEGORY_UPDATES CATEGORY_PERSONAL CATEGORY_PROMOTIONS CATEGORY_SOCIAL YELLOW_STAR STARRED UNREAD".split()
def gmail(method, target, body):
    now = index(); path, _, q = target.partition("?"); p = [up.unquote(x) for x in path.removeprefix("/gmail/v1/users/me/").split("/")]; qs = up.parse_qsl(q); q = dict(qs); only = {v.lower() for k, v in qs if k == "metadataHeaders"}
    if p == ["profile"]: return ok({"emailAddress": "testuser@flectar.test", "messagesTotal": len(BYID), "threadsTotal": len(OF), "historyId": str(H0 + now)})
    if p[0] == "labels":
        if len(p) == 1: return ok({"labels": [{"id": i, "name": i, "messageListVisibility": "hide", "labelListVisibility": "labelShow", "type": "system"} for i in SYSTEM] + [{"id": i, "name": n.replace(".", "/"), "messageListVisibility": "show", "labelListVisibility": "labelShow", "type": "user"} for n, i in LAB.items() if i and i.startswith("Label_")]})
        ms = [m for m in box.by.values() if p[1] in labels(m)]; n = sum("S" not in m.flags for m in ms); return ok({"messagesUnread": n} if q.get("fields") == "messagesUnread" else {"id": p[1], "name": p[1], "messagesTotal": len(ms), "messagesUnread": n})
    if p[0] == "settings":
        if p[1:] == ["sendAs"]: return ok({"sendAs": [{"sendAsEmail": "testuser@flectar.test", "displayName": "Test User", "replyToAddress": "", "signature": "", "isPrimary": True, "isDefault": True}]})
        if p[1:] == ["vacation"]: return ok({"enableAutoReply": False})
        if p[1:] == ["filters"]: return ok({})
    if p[0] == "history":
        since = int(q["startHistoryId"]) - H0; out = []
        for i, (f, what, num) in enumerate(box.log[since:now], since + 1):
            ref = {"id": mid(num), "threadId": BYID[mid(num)].key} | ({"labelIds": labels(box.by[num])} if num in box.by else {}); out.append({"id": str(H0 + i), "messages": [ref]} | ({"messagesAdded": [{"message": ref}]} if what == "new" else {"messagesDeleted": [{"message": ref}]} if what == "gone" else {"labelsRemoved": [{"message": ref, "labelIds": ["UNREAD"]}]}))
        return ok(({"history": out} if out else {}) | {"historyId": str(H0 + now)})
    if p[0] == "messages":
        if len(p) == 1:
            ms = sorted(box.by.values(), key=lambda m: (-m.when, m.num)); w = re.search(r"after:(\d+)", q.get("q", "")); ms = [m for m in ms if not w or m.when > int(w[1])]
            if (r := re.search(r"rfc822msgid:<([^>]*)>", q.get("q", ""))): ms = [m for m in ms if m.get("Message-ID").strip("<> ") == r[1]]
            n = int(q.get("maxResults", 100)); at = int(q.get("pageToken", "0")[-9:]); page = ms[at:at + n]; v = {"messages": [{"id": mid(m.num), "threadId": m.key} for m in page], "resultSizeEstimate": len(ms)}
            if not page: v.pop("messages")
            if at + n < len(ms): v["nextPageToken"] = f"1{at + n:019d}"
            return ok(v)
        if p[1] == "batchModify": m_ = [BYID.get(i) for i in body["ids"]]; [box.change(m, S=False) if "UNREAD" in body.get("addLabelIds", []) else box.change(m, S=True) for m in m_ if m]; return 204, {}, b""
        m = BYID.get(p[1])
        if not m or m.num not in box.by: return gone()
        if p[2:] == ["modify"]: box.change(m, S="UNREAD" not in body.get("addLabelIds", []) and ("UNREAD" in body.get("removeLabelIds", []) or "S" in m.flags)); return ok(message(m, "minimal"))
        if len(p) == 2: return ok(message(m, q.get("format", "full"), only))
        if p[2] == "attachments":
            def walk(q, pid):
                kids = q.kids or ([q.inner] if q.type == "message/rfc822" else [])
                for i, x in enumerate(kids): yield from walk(x, f"{pid}.{i}".lstrip("."))
                if not kids: q.msg.set_payload(q.body.decode("ascii", "surrogateescape")); yield pid, q.msg.get_payload(decode=True) or b""
            for pid, b in walk(gimap.Part(m.raw()), ""):
                if p[3] == "ANGjdJ" + b64(pid, len(b), n=180): return ok({"size": len(b), "data": base64.urlsafe_b64encode(b).decode()})
            return gone()
    if p[0] == "threads" and len(p) == 2 and p[1] in OF: return ok({"id": p[1], "historyId": str(H0 + now), "messages": [message(BYID[i], q.get("format", "full"), only) for i in OF[p[1]] if BYID[i].num in box.by]})
    if p[0] == "drafts": return ok({"resultSizeEstimate": 0})
    print("unknown", method, target[:200], file=sys.stderr, flush=True); return gone()
def handle(req):
    if req.path == "/token": return ok({"access_token": "made-up-" + dict(up.parse_qsl(req.body.decode())).get("refresh_token", "none").removeprefix("made-up-") + "." + b64(time.time(), n=150), "expires_in": 3599, "scope": "https://mail.google.com/", "token_type": "Bearer"})
    if not req.headers.get("authorization", "").startswith("Bearer made-up-"): return ok({"error": {"code": 401, "message": "Invalid Credentials", "status": "UNAUTHENTICATED"}}, 401)
    req.who = req.headers["authorization"].removeprefix("Bearer made-up-").partition(".")[0]
    if req.path == "/batch/gmail/v1":
        b = re.search(r'boundary="?([^";]+)', req.headers["content-type"])[1]; out = []; n = 0
        for x in req.body.decode().split("--" + b)[1:-1]:
            cid = re.search(r"Content-ID: <([^>]+)>", x)[1]; t = re.search(r"\r\n\r\nGET (\S+)", x)[1]; st, _, v = gmail("GET", t, None); n += 1
            out.append(f"--batch_x{b}\r\nContent-Type: application/http\r\nContent-ID: <response-{cid}>\r\n\r\nHTTP/1.1 {st} OK\r\nContent-Type: application/json; charset=UTF-8\r\nVary: Origin\r\nVary: X-Origin\r\nVary: Referer\r\n\r\n".encode() + v + b"\r\n\r\n")
        req.label = f"/batch {n} messages"; return 200, {"content-type": f"multipart/mixed; boundary=batch_x{b}"}, b"".join(out) + f"--batch_x{b}--".encode()
    req.label = re.sub(r"(&metadataHeaders=[^&]*)+", "&headers", req.target.replace("/gmail/v1/users/me", "")); return gmail(req.method, req.target, json.loads(req.body) if req.body[:1] == b"{" else None)
ALL, UIDS, DROPS = [], {}, [0]
def all_mail():
    index()
    for k, m in BYID.items():
        if k not in UIDS and m.folder.name not in ("Junk", "Trash"): ALL.append(k); UIDS[k] = len(ALL)
    return [(u, k) for u, k in enumerate(ALL, 1) if BYID[k].num in box.by]
def names(m): return [x for x in ({"INBOX": r'"\\Inbox"', "SENT": r'"\\Sent"', "DRAFT": r'"\\Draft"'}.get(LAB[m.folder.name]) or (LAB[m.folder.name] and '"' + m.folder.name.replace(".", "/") + '"'), r'"\\Starred"' if "F" in m.flags else None) if x]
async def imap(r, w):
    who = "-"; note = lambda t: LOG.write(f"{time.time():.3f} {who} 0 IMAP {t}\n"); say = lambda t: w.write(t.encode() + b"\r\n"); caps = "IMAP4rev1 UNSELECT IDLE NAMESPACE QUOTA ID XLIST CHILDREN X-GM-EXT-1 XYZZY SASL-IR AUTH=XOAUTH2 AUTH=PLAIN AUTH=PLAIN-CLIENTTOKEN AUTH=OAUTHBEARER"
    say("* OK Gimap ready for requests from 127.0.0.1 made-up")
    try:
        while l := await r.readline():
            tag, _, c = l.decode().strip().partition(" "); C = c.upper()
            if httpd.DELAY: await asyncio.sleep(httpd.DELAY)
            if C.startswith("UID FETCH"):
                DROPS[0] += 1
                if str(DROPS[0]) in os.environ.get("DROP", "").split(","): note("CUT"); w.transport.abort(); break  # the connection breaks at this FETCH
                t0 = time.time(); _, _, s, items = c.split(" ", 3); have = all_mail(); at = {u: (i, k) for i, (u, k) in enumerate(have, 1)}; n = b = 0
                for u in gimap.uids(s, len(ALL)):
                    if u in at: i, k = at[u]; m = BYID[k]; x = gimap.fetch(items.upper(), i, u, m, k, m.key, names(m)); w.write(x); n += 1; b += len(x)
                    if n % 20 == 0: await w.drain()
                say(f"{tag} OK Success"); await w.drain(); note(f"FETCH {n} messages {b} bytes {(time.time() - t0) * 1000:.0f} ms {items[:90]}"); continue
            if C.startswith("LIST"):
                [say(x) for x in (r'* LIST (\HasNoChildren) "/" "INBOX"', r'* LIST (\HasChildren \Noselect) "/" "[Gmail]"', r'* LIST (\All \HasNoChildren) "/" "[Gmail]/All Mail"', r'* LIST (\HasNoChildren \Trash) "/" "[Gmail]/Trash"')]; say(f"{tag} OK Success"); await w.drain(); note(c); continue
            if C.startswith("AUTHENTICATE"):
                v = c.split(" ")[2:] or (say("+ ") or [(await r.readline()).decode().strip()]); t = base64.b64decode(v[0]).decode(); m = re.search(r"Bearer made-up-([\w-]+)", t); who = m[1] if m else "-"; say(f"* CAPABILITY {caps} UIDPLUS COMPRESS=DEFLATE ENABLE MOVE CONDSTORE ESEARCH UTF8=ACCEPT LIST-EXTENDED LIST-STATUS LITERAL- SPECIAL-USE APPENDLIMIT=35651584"); say(f"{tag} OK testuser@flectar.test authenticated (Success)"); note("sign-in")
            elif C.startswith("CAPABILITY"): say(f"* CAPABILITY {caps}"); say(f"{tag} OK Thats all she wrote! made-up")
            elif C.startswith(("EXAMINE", "SELECT")): index(); say(f"* {len(all_mail()) if 'ALL MAIL' in C else len(box.folders['INBOX'].msgs)} EXISTS\r\n* 0 RECENT\r\n* FLAGS (\\Answered \\Flagged \\Draft \\Deleted \\Seen)\r\n* OK [UIDVALIDITY 1] UIDs valid.\r\n* OK [UIDNEXT 99999] Predicted next UID.\r\n{tag} OK [READ-ONLY] INBOX selected. (Success)"); note(c)
            elif C == "IDLE":
                say("+ idling"); note("IDLE"); have = len(box.folders["INBOX"].msgs); line = asyncio.ensure_future(r.readline())
                while not line.done():
                    await asyncio.wait({line}, timeout=.3); index(); n = len(box.folders["INBOX"].msgs)
                    if n != have: have = n; say(f"* {n} EXISTS"); note("told of new mail")
                if not line.result(): break
                note("DONE"); say(f"{tag} OK IDLE terminated (Success)")
            elif C == "LOGOUT": say(f"* BYE LOGOUT Requested\r\n{tag} OK 73 good day (Success)"); break
            else: say(f"{tag} OK Success"); note(c[:60])
            await w.drain()
    except (ConnectionError, ssl.SSLError): pass
    finally: w.close()
async def main():
    index(); ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER); ctx.load_cert_chain(httpd.CERT + "server.pem", httpd.CERT + "server-key.pem"); await asyncio.start_server(imap, httpd.ADDR, 993, ssl=ctx); await httpd.serve(handle, [443], sys.argv[2])
if __name__ == "__main__": asyncio.run(main())
