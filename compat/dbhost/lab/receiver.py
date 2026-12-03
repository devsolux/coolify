"""The lab's alert receiver: an https webhook that appends every body it gets to /tmp/alerts.jsonl, one line each.

The agent sends alerts only to https URLs; lab.sh makes the certificate and trusts it inside the lab container.
"""

import http.server
import ssl


class Receiver(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        body = self.rfile.read(length)
        with open("/tmp/alerts.jsonl", "ab") as out:
            out.write(body.replace(b"\n", b" ") + b"\n")
        self.send_response(200)
        self.send_header("Content-Length", "0")
        self.end_headers()

    def log_message(self, *args):
        pass


server = http.server.HTTPServer(("127.0.0.1", 8443), Receiver)
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain("/tmp/receiver/cert.pem", "/tmp/receiver/key.pem")
server.socket = context.wrap_socket(server.socket, server_side=True)
server.serve_forever()
