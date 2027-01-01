"""Loopback service for the plugin SDK example. No external model or credential."""
import collections
import http.server
import json
import math
import pathlib
import sys


def classify(prompt):
    # Fit a tiny multinomial Naive Bayes model on synthetic swatch descriptions.
    training = {
        "warm": "red orange gold summer flame sun bright red hot",
        "cool": "blue winter ocean blue ice green sea snow cold",
    }
    counts = {k: collections.Counter(v.split()) for k, v in training.items()}
    vocab = set(" ".join(training.values()).split())

    def score(label):
        data = counts[label]
        return sum(
            math.log((1 + data[w]) / (len(vocab) + sum(data.values())))
            for w in prompt.lower().split()
        )

    return max(training, key=score)


class Endpoint(http.server.BaseHTTPRequestHandler):
    def send_result(self, body):
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(json.dumps(body).encode())

    def do_GET(self):
        if self.path == "/news":
            self.send_result({"palette": "lagoon"})
        elif self.path == "/redirect":
            self.send_response(302)
            self.send_header("Location", "/forbidden")
            self.end_headers()
        else:
            self.send_error(400)

    def do_POST(self):
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path != "/v1/chat/completions" or self.headers.get("Authorization"):
            self.send_error(400)
            return
        result = classify(data["messages"][0]["content"])
        self.send_result({"choices": [{"message": {"content": result}}]})


with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Endpoint) as server:
    pathlib.Path(sys.argv[1]).write_text(str(server.server_port))
    server.serve_forever()
