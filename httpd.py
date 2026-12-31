"""httpd.py : a small HTTPS server for made-up mail services, HTTP/2 as the real ones offer and HTTP/1.1. With the harness's own certificate for localhost.
serve(handler, ports, log) : handler(req) gives (status, headers, body) with bytes, or an async generator of bytes for an answer that goes on.
Each request is a line in the log: time, method, address without the long tokens, status, bytes in and out, milliseconds. DELAY=ms waits before each answer."""
import asyncio, gzip, os, re, ssl, sys, time
import h2.config, h2.connection, h2.events, h2.exceptions
CERT = os.environ["CERT"] + os.sep
ADDR = os.environ.get("ADDR", "127.0.0.1"); DELAY = float(os.environ.get("DELAY", "0")) / 1000; RATE = float(os.environ.get("RATE_MBIT", "0")) * 125000


class Req:
    def __init__(self, method, host, target, headers, body, conn):
        self.method, self.host, self.target, self.headers, self.body, self.conn = method, host, target, headers, body, conn
        self.path, _, self.query = target.partition("?"); self.label = None; self.who = '-'


def short(t): return re.sub(r"[A-Za-z0-9_\-%=]{40,}", "…", t)[:300]


class Server:
    def __init__(self, handler, log): self.handler, self.log, self.n = handler, open(log, "a", buffering=1), 0

    def note(self, req, status, out, t0): self.log.write(f"{t0:.3f} {req.who} {req.conn} {req.method} {req.host}{short(req.label or req.target)} {status} {len(req.body)} {out} {(time.time()-t0)*1000:.0f}\n")

    async def answer(self, req):
        if DELAY: await asyncio.sleep(DELAY)
        try: status, headers, body = await self.handler(req) if asyncio.iscoroutinefunction(self.handler) else self.handler(req)
        except Exception:
            import traceback; traceback.print_exc(); sys.stderr.flush(); status, headers, body = 500, {}, b"{}"
        headers = {k.lower(): str(v) for k, v in headers.items()}
        if isinstance(body, bytes):
            if len(body) > 400 and not os.environ.get("NOGZIP") and "gzip" in req.headers.get("accept-encoding", "") and "content-encoding" not in headers: body = gzip.compress(body, 5); headers["content-encoding"] = "gzip"
            headers["content-length"] = str(len(body))
        return status, headers, body

    async def client(self, r, w):
        self.n += 1; c = self.n; self.log.write(f"{time.time():.3f} {c} CONNECT\n"); proto = w.get_extra_info("ssl_object").selected_alpn_protocol()
        try: await (self.two(r, w, c) if proto == "h2" else self.one(r, w, c))
        except (ConnectionError, asyncio.IncompleteReadError, ssl.SSLError, h2.exceptions.ProtocolError): pass
        finally: self.log.write(f"{time.time():.3f} {c} CLOSE\n"); w.close()

    async def one(self, r, w, c):
        while True:
            try: head = (await r.readuntil(b"\r\n\r\n")).decode("latin1")
            except asyncio.IncompleteReadError: return
            line, *rest = head.split("\r\n"); method, target, _ = line.split(" ", 2); hs = {k.lower(): v.strip() for k, _, v in (x.partition(":") for x in rest if x)}
            if "chunked" in hs.get("transfer-encoding", ""):
                body = b""
                while n := int((await r.readline()).split(b";")[0], 16): body += (await r.readexactly(n + 2))[:-2]
                await r.readline()
            else: body = await r.readexactly(int(hs.get("content-length", 0)))
            req = Req(method, hs.get("host", ""), target, hs, body, c); t0 = time.time(); status, headers, body = await self.answer(req); stream = not isinstance(body, bytes)
            if stream: headers["transfer-encoding"] = "chunked"
            w.write((f"HTTP/1.1 {status} OK\r\n" + "".join(f"{k}: {v}\r\n" for k, v in headers.items()) + "\r\n").encode("latin1"))
            if not stream:
                w.write(body); await w.drain(); self.note(req, status, len(body), t0); continue
            self.note(req, status, -1, t0); await w.drain(); gone = asyncio.ensure_future(r.read(1)); it = body.__aiter__()
            try:
                while True:
                    nxt = asyncio.ensure_future(it.__anext__()); await asyncio.wait({nxt, gone}, return_when=asyncio.FIRST_COMPLETED)
                    if gone.done(): nxt.cancel(); return
                    try: p = nxt.result()
                    except StopAsyncIteration: break
                    w.write(b"%x\r\n%s\r\n" % (len(p), p)); await w.drain()
                w.write(b"0\r\n\r\n"); await w.drain(); return
            finally: gone.cancel()

    async def two(self, r, w, c):
        conn = h2.connection.H2Connection(h2.config.H2Configuration(client_side=False, header_encoding="utf-8")); conn.initiate_connection()
        conn.increment_flow_control_window(8 << 20); w.write(conn.data_to_send()); reqs, room, tasks = {}, asyncio.Event(), {}

        def flush():
            if d := conn.data_to_send(): w.write(d)

        async def send(sid, data):
            at = 0
            while at < len(data):
                n = min(conn.local_flow_control_window(sid), conn.max_outbound_frame_size, len(data) - at)
                if n <= 0: room.clear(); await room.wait(); continue
                conn.send_data(sid, data[at:at + n]); at += n; flush(); await w.drain()
                if RATE: await asyncio.sleep(n / RATE)

        async def go(sid, hs, body):
            try:
                req = Req(hs[":method"], hs.get(":authority", ""), hs[":path"], hs, body, c); t0 = time.time(); status, headers, out = await self.answer(req)
                conn.send_headers(sid, [(":status", str(status)), *headers.items()]); flush()
                if isinstance(out, bytes): await send(sid, out); self.note(req, status, len(out), t0)
                else:
                    self.note(req, status, -1, t0)
                    async for p in out: await send(sid, p)
                conn.end_stream(sid); flush(); await w.drain()
            except (h2.exceptions.StreamClosedError, h2.exceptions.ProtocolError, ConnectionError): pass
            finally: tasks.pop(sid, None)
        try:
            while data := await r.read(65536):
                for e in conn.receive_data(data):
                    if isinstance(e, h2.events.RequestReceived): reqs[e.stream_id] = [dict(e.headers), b""]
                    elif isinstance(e, h2.events.DataReceived): reqs[e.stream_id][1] += e.data; conn.acknowledge_received_data(e.flow_controlled_length, e.stream_id)
                    elif isinstance(e, h2.events.StreamEnded): tasks[e.stream_id] = asyncio.ensure_future(go(e.stream_id, *reqs.pop(e.stream_id)))
                    elif isinstance(e, h2.events.WindowUpdated): room.set()
                    elif isinstance(e, h2.events.StreamReset) and e.stream_id in tasks: tasks[e.stream_id].cancel()
                    elif isinstance(e, h2.events.PingReceived): self.log.write(f"{time.time():.3f} {c} PING\n")
                flush(); await w.drain()
        finally:
            for t in tasks.values(): t.cancel()


async def serve(handler, ports, log, alpn=("h2", "http/1.1"), idle=None):
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER); ctx.load_cert_chain(CERT + "server.pem", CERT + "server-key.pem"); ctx.set_alpn_protocols(list(alpn)); s = Server(handler, log)
    for p in ports: await asyncio.start_server(s.client, ADDR, p, ssl=ctx, limit=1 << 24)
    print("ready", flush=True); await asyncio.Event().wait()
