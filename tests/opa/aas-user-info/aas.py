#!/usr/bin/env python
# A stand-in for the XFSC AAS Claims Information Point: `GET /cip/claims?sub=<id>&scope=<scope>`
# answers with claims derived from both, so a lookup shows which subject and scope reached it.
import json
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import parse_qs, urlparse


class ClaimsHandler(BaseHTTPRequestHandler):
    def respond(self, status: int, body: dict):
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(json.dumps(body).encode())

    def do_GET(self):
        url = urlparse(self.path)
        if url.path != "/cip/claims":
            self.respond(404, {"error": f"no endpoint {url.path}"})
            return
        query = parse_qs(url.query)
        sub = query.get("sub", [""])[0]
        scope = query.get("scope", [""])[0]
        if not sub or not scope:
            self.respond(400, {"error": "both sub and scope are required"})
            return
        self.respond(
            200, {"sub": sub, "e-mail": f"{sub}@example.com", "company": scope}
        )


if __name__ == "__main__":
    HTTPServer(("", 5000), ClaimsHandler).serve_forever()
