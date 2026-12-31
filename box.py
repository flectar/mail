"""box.py : the harness's Maildir as the made-up services see it. Reads the same files as the IMAP server beside them, so both have the same mail, also what comes in during a run.
Box(root).look() reads what is new or gone (the folder's times tell), log is every change in order, from which the change tokens of the services are made."""
import email.header, email.utils, hashlib, os, re, base64
from pathlib import Path
SEP = "!2," if os.name == "nt" else ":2,"
ROLES = {"INBOX": "inbox", "Sent": "sentitems", "Drafts": "drafts", "Junk": "junkemail", "Trash": "deleteditems", "Archive": "archive"}


def b64(*x, n): return base64.urlsafe_b64encode(hashlib.shake_256("\0".join(map(str, x)).encode()).digest(n)).decode().rstrip("=")
def text(v): return re.sub(r"[\r\n]+\s*", " ", str(email.header.make_header(email.header.decode_header(v)))) if "=?" in v else re.sub(r"[\r\n]+\s*", " ", v)
def people(v): return [(text(n), a) for n, a in email.utils.getaddresses([v])] if v else []


class Msg:
    __slots__ = ("key", "file", "folder", "headers", "size", "when", "flags", "files", "seq", "num")

    def __init__(self, key, file, folder, num):
        self.key, self.file, self.folder, self.num = key, file, folder, num; st = file.stat(); self.size = st.st_size
        with open(file, "rb") as f: head = f.read(65536)
        raw = re.split(rb"\r?\n\r?\n", head, maxsplit=1)[0].decode("utf8", "replace"); hs = []
        for l in re.split(r"\r?\n", raw):
            if l[:1] in " \t" and hs: hs[-1][1] += "\n" + l
            elif ":" in l: k, _, v = l.partition(":"); hs.append([k, v.strip()])
        self.headers = hs; self.flags = set(file.name.rpartition(SEP)[2]) if SEP in file.name else set(); self.files = b"ttachment" in head[len(raw):] or b"multipart/mixed" in head
        # When it came in: the date of the file for new mail, that of the letter for the stock, as the IMAP server's list has it by its own files' dates.
        self.when = st.st_mtime

    def get(self, name):
        n = name.lower(); return next((v for k, v in self.headers if k.lower() == n), "")
    def raw(self): b = self.file.read_bytes(); return b if b"\r\n" in b[:2000] else b.replace(b"\n", b"\r\n")


class Folder:
    def __init__(self, name, parent): self.name, self.parent, self.msgs, self.stamp = name, parent, {}, None; self.leaf = name.rpartition(".")[2]


class Box:
    def __init__(self, root):
        self.root = Path(root).resolve(); self.folders = {"INBOX": Folder("INBOX", None)}; self.log = []; self.by = {}; self.count = 0
        for d in sorted(p.name[1:] for p in self.root.iterdir() if p.name.startswith(".") and (p / "cur").is_dir()): self.folders[d] = Folder(d, d.rpartition(".")[0] or None)
        self.look(); self.start = len(self.log)

    def look(self):
        for f in self.folders.values():
            d = self.root if f.name == "INBOX" else self.root / ("." + f.name); stamp = tuple(os.stat(d / s).st_mtime_ns for s in ("cur", "new"))
            if stamp == f.stamp: continue
            here = {e.name.partition(SEP)[0]: Path(e.path) for s in ("cur", "new") for e in os.scandir(d / s)}
            for k in [k for k in f.msgs if k not in here]: m = f.msgs.pop(k); self.by.pop(m.num); self.log.append((f.name, "gone", m.num))
            new = []
            for k, p in sorted(here.items()):  # the same numbers in every run
                if k in f.msgs: f.msgs[k].file = p; continue
                self.count += 1; m = Msg(k, p, f, self.count); f.msgs[k] = m; new.append(m)
            for m in sorted(new, key=lambda m: m.when): self.by[m.num] = m; self.log.append((f.name, "new", m.num))
            f.stamp = stamp
        return len(self.log)

    def change(self, m, **flags):
        for k, on in flags.items(): (m.flags.add if on else m.flags.discard)(k)
        self.log.append((m.folder.name, "flags", m.num))
