"""gimap.py : Gmail's folder of all mail over IMAP for gmail.py, from RFC 3501 and Google's page on its extensions. GUESSED: the order of the UIDs (as the mail came in) and that a message's BODYSTRUCTURE is as RFC 3501 has it, also for a message inside a message."""
import re, email.message, email.header, time
def fields(h):
    out = []
    for l in re.split(rb"\r\n", h):
        if l[:1] in (b" ", b"\t") and out: out[-1] += b"\r\n" + l
        elif l: out.append(l)
    return out
class Part:
    def __init__(s, raw, digest=False):
        if raw.startswith(b"\r\n"): s.head, s.body = b"", raw[2:]
        else: s.head, _, s.body = raw.partition(b"\r\n\r\n")
        m = s.msg = email.message_from_bytes(s.head + b"\r\n\r\n"); s.kids = []
        if digest and "content-type" not in m: m["Content-Type"] = "message/rfc822"
        s.type = m.get_content_type(); b = m.get_boundary() if s.type.startswith("multipart/") else None
        if b:
            bits = re.split(rb"(?:^|\r\n)--" + re.escape(b.encode()) + rb"(--)?[ \t]*(?:\r\n|$)", s.body)
            for i in range(2, len(bits), 2):
                if bits[i - 1]: break
                s.kids.append(Part(bits[i], s.type == "multipart/digest"))
        elif s.type == "message/rfc822": s.inner = Part(s.body)
    def at(s, path):
        for n in path:
            if s.kids: s = s.kids[n - 1]
            elif s.type == "message/rfc822": s = s.inner.kids[n - 1] if s.inner.kids else s.inner
            elif n != 1: return None
        return s
def qs(v): return "NIL" if v is None else '"' + str(v).replace("\\", "\\\\").replace('"', '\\"').replace("\r\n", "") + '"'
def raw_params(m, name):
    v = str(m.get(name, "")); ps = re.findall(r';\s*([\w*\-]+)\s*=\s*("(?:[^"\\]|\\.)*"|[^\s;]+)', v); return "(" + " ".join(f"{qs(k)} {qs(re.sub(r'\\(.)', r'\1', x[1:-1]) if x[:1] == chr(34) else x)}" for k, x in ps) + ")" if ps else "NIL"
def envelope(p):
    import email.utils
    def who(n):
        a = email.utils.getaddresses(p.msg.get_all(n, [])); return "(" + "".join(f"({qs(x or None)} NIL {qs(y.partition('@')[0])} {qs(y.partition('@')[2])})" for x, y in a) + ")" if a else "NIL"
    return f"({qs(p.msg.get('Date'))} {qs(p.msg.get('Subject'))} {who('From')} {who('From')} {who('From')} {who('To')} {who('Cc')} NIL {qs(p.msg.get('In-Reply-To'))} {qs(p.msg.get('Message-ID'))})"
def structure(p):
    m = p.msg; d = m.get("Content-Disposition"); disp = f"({qs(d.partition(';')[0].strip())} {raw_params(m, 'Content-Disposition')})" if d else "NIL"
    if p.kids: return "(" + "".join(map(structure, p.kids)) + f" {qs(p.type.partition('/')[2].upper())} {raw_params(m, 'Content-Type')} {disp} NIL)"
    a, b = p.type.upper().split("/"); lines = p.body.count(b"\n")
    s = f"({qs(a)} {qs(b)} {raw_params(m, 'Content-Type')} {qs(m.get('Content-ID'))} {qs(m.get('Content-Description'))} {qs(m.get('Content-Transfer-Encoding', '7BIT').strip().upper())} {len(p.body)}"
    if p.type == "message/rfc822": s += f" {envelope(p.inner)} {structure(p.inner)} {lines}"
    elif a == "TEXT": s += f" {lines}"
    return s + f" NIL {disp} NIL)"
def lit(name, b): return f"{name} {{{len(b)}}}\r\n".encode() + b
def some(head, names): names = {n.upper().encode() for n in names.split()}; return b"".join(f + b"\r\n" for f in fields(head) if f.partition(b":")[0].strip().upper() in names) + b"\r\n"
def section(p, s):
    if s == "": return None
    m = re.match(r"^((?:\d+\.?)*)(.*)$", s); at = p.at([int(x) for x in m[1].strip(".").split(".") if x]); what = m[2]
    if at is None: return b""
    if what == "": return at.body
    if what == "MIME": return at.head + b"\r\n\r\n"
    if m[1] and at.type == "message/rfc822": at = at.inner
    if what == "TEXT": return at.body
    if what.startswith("HEADER.FIELDS"): return some(at.head, re.search(r"\((.*?)\)", what)[1])
    return at.head + b"\r\n\r\n"
def fetch(items, seq, uid, m, key, thread, labels):
    p = raw = None; out = [f"UID {uid}".encode()]
    if "X-GM-MSGID" in items: out.append(f"X-GM-MSGID {int(key, 16)}".encode())
    if "X-GM-THRID" in items: out.append(f"X-GM-THRID {int(thread, 16)}".encode())
    if "X-GM-LABELS" in items: out.append(("X-GM-LABELS (" + " ".join(labels) + ")").encode())
    if "FLAGS" in items.replace("X-GM", ""): out.append(("FLAGS (" + " ".join(x for x, f in ((r"\Seen", "S"), (r"\Flagged", "F")) if f in m.flags) + ")").encode())
    if "INTERNALDATE" in items: out.append(time.strftime('INTERNALDATE "%d-%b-%Y %H:%M:%S +0000"', time.gmtime(m.when)).encode())
    if "RFC822.SIZE" in items: out.append(f"RFC822.SIZE {m.size}".encode())
    if "BODY" in items: raw = m.raw(); p = Part(raw)
    if "BODYSTRUCTURE" in items: out.append(("BODYSTRUCTURE " + structure(p)).encode())
    for s in re.findall(r"BODY\.PEEK\[(.*?)\]", items): out.append(lit(f"BODY[{s}]", raw if s == "" else section(p, s)))
    return f"* {seq} FETCH (".encode() + b" ".join(out) + b")\r\n"
def uids(s, top):
    for r in s.split(","): a, _, b = r.partition(":"); b = b or a; yield from range(int(a), (top if b == "*" else int(b)) + 1)
