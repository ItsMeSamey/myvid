"""A valid finite Matroska representation with distant Chapters and Cues.

The network fixture synthesizes the intervening EBML Void in small chunks.
It never creates or allocates the declared 256 MiB representation.
"""
import http.server
import re
import threading
import time

TAIL = 256 * 1024 * 1024


def vint(data, offset, size=False):
    marker = 128
    width = 1
    while not data[offset] & marker:
        marker >>= 1
        width += 1
        assert marker
    value = int.from_bytes(data[offset:offset + width], "big")
    return (value & ((1 << (7 * width)) - 1) if size else value), width


def element(data, offset):
    ident, id_width = vint(data, offset)
    size, size_width = vint(data, offset + id_width, size=True)
    payload = offset + id_width + size_width
    return ident, offset, payload, payload + size


def header(ident, size, width=None):
    if width is None:
        width = next(n for n in range(1, 9) if size < (1 << (7 * n)) - 1)
    return ident.to_bytes((ident.bit_length() + 7) // 8, "big") + (
        (1 << (7 * width)) | size).to_bytes(width, "big")


def encode(ident, payload):
    return header(ident, len(payload)) + payload


def void(size):
    assert size >= 9
    return header(0xEC, size - 9, 8) + bytes(size - 9)


def distant_chapters(data):
    segment = element(data, element(data, 0)[-1])
    assert segment[0] == 0x18538067 and segment[-1] == len(data)
    base = segment[2]
    children = {}
    cursor = base
    while cursor < len(data):
        item = element(data, cursor)
        children.setdefault(item[0], item)
        cursor = item[-1]
    seek = children[0x114D9B74]
    space = children[0xEC]
    cues = children[0x1C53BB6B]
    assert seek[1] == base and seek[-1] == space[1]
    chapter = encode(0x1043A770, encode(0x45B9, encode(0xB6,
        encode(0x73C4, b"\x01") + encode(0x91, b"\x00") +
        encode(0x92, (4_000_000_000).to_bytes(8, "big")) +
        encode(0x80, encode(0x85, b"Fixture chapter") + encode(0x437C, b"eng")))))
    suffix = chapter + data[cues[1]:cues[-1]]
    positions = {i: children[i][1] - base for i in (0x1549A966, 0x1654AE6B, 0x1254C367)}
    positions.update({0x1043A770: TAIL - base, 0x1C53BB6B: TAIL + len(chapter) - base})
    seekhead = encode(0x114D9B74, b"".join(
        encode(0x4DBB, encode(0x53AB, i.to_bytes(4, "big")) +
              encode(0x53AC, pos.to_bytes(8, "big"))) for i, pos in positions.items()))
    prefix = bytearray(data[:base]) + seekhead + void(space[-1] - base - len(seekhead)) + data[space[-1]:]
    prefix[cues[1]:cues[-1]] = void(cues[-1] - cues[1])
    prefix += header(0xEC, TAIL - len(prefix) - 9, 8)
    total = TAIL + len(suffix)
    prefix[segment[1]:base] = header(0x18538067, total - base, base - segment[1] - 4)
    return bytes(prefix), suffix, total


def test_startup(data, run):
    prefix, suffix, total = distant_chapters(data)
    requests = []
    lock = threading.Lock()
    stop = threading.Event()

    class Origin(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"
        def log_message(self, *_):
            pass

        def do_GET(self):
            match = re.fullmatch(r"bytes=(\d+)-(\d*)", self.headers.get("Range", ""))
            lo = int(match[1]) if match else 0
            hi = min(total - 1, int(match[2])) if match and match[2] else total - 1
            strong = self.path.startswith("/verified/")
            with lock:
                requests.append((self.path, lo, hi, self.headers.get("If-Range")))
            if self.path.endswith("/redirect.mkv"):
                self.send_response(302)
                self.send_header("Location", self.path.replace("redirect.mkv", "movie.mkv"))
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            self.send_response(206 if match else 200)
            self.send_header("Content-Type", "application/zip")  # deliberately mislabeled
            self.send_header("Content-Length", str(hi - lo + 1))
            self.send_header("Accept-Ranges", "bytes")
            if strong:
                self.send_header("ETag", '"fixture-identity"')
            if match:
                self.send_header("Content-Range", f"bytes {lo}-{hi}/{total}")
            self.end_headers()
            self.connection.settimeout(2)
            filler_sent = 0
            try:
                while lo <= hi and not stop.is_set():
                    size = min(65536, hi - lo + 1)
                    if lo < len(prefix):
                        chunk = prefix[lo:lo + size]
                    elif lo < TAIL:
                        # Bound transfer bytes, not the requested absolute
                        # offset: a verified range immediately before the
                        # tail legitimately includes one byte of EBML Void.
                        # The initial sequential origin still cannot scan
                        # the virtually huge padding to read Chapters.
                        if filler_sent >= 1024 * 1024:
                            stop.wait(20)
                            return
                        chunk = bytes(min(size, TAIL - lo, 1024 * 1024 - filler_sent))
                        filler_sent += len(chunk)
                        if not (strong and match) and stop.wait(.04):
                            return
                    else:
                        chunk = suffix[lo - TAIL:lo - TAIL + size]
                    self.wfile.write(chunk)
                    lo += len(chunk)
            except OSError:
                pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Origin)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    root = f"http://127.0.0.1:{server.server_port}"
    try:
        # No unverified origin range is mixed into this representation;
        # startup, PCM, pause/resume and a warm seek pass on one admitted GET.
        started = time.monotonic()
        run(root + "/unverified/redirect.mkv")
        elapsed = time.monotonic() - started
        with lock:
            unverified = [r for r in requests if r[0].startswith("/unverified/")]
        assert unverified == [
            ("/unverified/redirect.mkv", 0, total - 1, None),
            ("/unverified/movie.mkv", 0, total - 1, None)], unverified
        assert elapsed < 12, elapsed
        print(f"PASS unvalidated distant Chapters startup: {elapsed:.2f}s end-to-end; one redirected GET")
        # With a strong validator the existing sparse origin path may fetch
        # Chapters/Cues directly, and every nonzero origin range is bound.
        run(root + "/verified/redirect.mkv")
        with lock:
            ranges = [r for r in requests if r[0] == "/verified/movie.mkv" and r[1] > 0]
        assert any(r[1] >= TAIL for r in ranges), ranges
        assert all(r[3] == '"fixture-identity"' for r in ranges), ranges
        print("PASS verified distant Chapters use exact validator-bound ranges")
    finally:
        stop.set()
        server.shutdown()
