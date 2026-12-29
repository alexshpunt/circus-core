import http.server
from pathlib import Path
import socketserver
import sys
import time


class Site(http.server.SimpleHTTPRequestHandler):
    """Serves the files here. Each line of `faults` spoils one request: `silent` gets no answer,
    `half` stops in the middle and `ok` is a good one."""

    def do_GET(self):
        faults = Path("faults")
        lines = faults.read_text().split() if faults.exists() else []
        if lines:
            faults.write_text("\n".join(lines[1:]))
        if not lines or lines[0] == "ok":
            return super().do_GET()
        if lines[0] == "half":
            body = Path(self.translate_path(self.path)).read_bytes()
            self.send_response(200)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body[: len(body) // 2])
        time.sleep(600)


# Static files need no hostname lookup while binding the local test server.
with socketserver.ThreadingTCPServer(("127.0.0.1", 0), Site) as server:
    Path(sys.argv[1]).write_text(str(server.server_address[1]), encoding="ascii")
    server.serve_forever()
