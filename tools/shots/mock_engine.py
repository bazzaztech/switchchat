#!/usr/bin/env python3
"""Mock inference engines for the switchchat screenshot harness.

Scratch layout: /tmp/shot/{engines.json, splash-models.json, splash-key,
token} + this file. Run: python3 tools/shots/mock_engine.py

Three listeners, wire shapes per src/mock.rs (the test-only reference):
  GET  /v1/models             canned list (llama.cpp status.value dialect)
  GET  /v1/models/status      oMLX admin report (Resident overlay)
  GET  /tools                 llama.cpp tool plane [{tool, definition}]
  POST /v1/chat/completions   SSE: reasoning → content → timings → usage → [DONE]
  POST /models/load|unload    router control (TUI load op)
"""
import json
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

REASONING = [
    " The user asks about speculative decoding. ",
    "A draft model proposes the next few tokens, ",
    "and the target verifies them in one parallel pass. ",
    "Agreement is accepted; the first disagreement is resampled. ",
    "Rejection sampling keeps the output distribution exact. ",
]
CONTENT = [
    "A draft model proposes the next few tokens, ",
    "and the target model verifies them in a single ",
    "parallel pass. Where the target agrees, the tokens ",
    "are accepted for free; where it doesn't, the first ",
    "disagreement is resampled. The result is identical ",
    "to pure target decoding — the draft only changes ",
    "how fast the work happens, never what comes out. ",
]

ENGINES = {
    18081: {  # LLAMA.CPP — router dialect + a tool plane
        "models": [
            {"id": "qwen3-coder-30b", "status": {"value": "loaded"}},
            {"id": "glm-4.5-air", "status": {"value": "unloaded"}},
        ],
        "status": None,
        "tools": [
            {
                "tool": "web_fetch",
                "definition": {
                    "type": "function",
                    "function": {
                        "name": "web_fetch",
                        "description": "Fetch a URL and return its text content.",
                        "parameters": {
                            "type": "object",
                            "properties": {"url": {"type": "string"}},
                            "required": ["url"],
                        },
                    },
                },
            }
        ],
        "pps": 127.3,
    },
    18082: {  # OMLX — no router status; the admin report makes one Resident
        "models": [{"id": "qwen3-30b-4bit"}, {"id": "gemma-3-12b-it"}],
        "status": {"models": [{"id": "qwen3-30b-4bit", "loaded": True, "is_loading": False}]},
        "tools": None,
        "pps": 143.8,
    },
    18083: {  # SPLASH — registry-driven; models come from the file, this is reachability
        "models": [{"id": "qwen3-32b", "status": {"value": "loaded"}}],
        "status": None,
        "tools": None,
        "pps": 96.2,
    },
}


def sse_chunk(delta=None, finish=None, timings=None, usage=None):
    c = {
        "id": "chatcmpl-shot",
        "object": "chat.completion.chunk",
        "created": 0,
        "model": "mock",
        "choices": [{"index": 0, "delta": delta or {}, "finish_reason": finish}],
    }
    if timings is not None:
        c["timings"] = timings
    if usage is not None:
        c["usage"] = usage
    return "data: " + json.dumps(c) + "\n\n"


class Handler(BaseHTTPRequestHandler):
    port = None

    def log_message(self, *a):
        pass

    def _eng(self):
        return ENGINES[self.port]

    def _send(self, code, ctype, body):
        b = body.encode()
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(b)))
        self.send_header("Connection", "close")
        self.end_headers()
        if b:
            self.wfile.write(b)

    def do_GET(self):
        e = self._eng()
        p = self.path.split("?")[0]
        if p == "/v1/models":
            self._send(200, "application/json",
                       json.dumps({"object": "list", "data": e["models"]}))
        elif p == "/v1/models/status":
            if e["status"] is None:
                self._send(404, "application/json", "")
            else:
                self._send(200, "application/json", json.dumps(e["status"]))
        elif p == "/tools":
            if e["tools"] is None:
                self._send(404, "application/json", "")
            else:
                self._send(200, "application/json", json.dumps(e["tools"]))
        else:
            self._send(404, "application/json", "")

    def do_POST(self):
        n = int(self.headers.get("Content-Length", "0") or 0)
        if n:
            self.rfile.read(n)
        p = self.path.split("?")[0]
        e = self._eng()
        if p in ("/models/load", "/models/unload"):
            self._send(200, "application/json", '{"status":"ok"}')
        elif p == "/v1/chat/completions":
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Cache-Control", "no-cache")
            self.send_header("Connection", "close")
            self.end_headers()
            w = self.wfile

            def ev(s):
                w.write(s.encode())
                w.flush()

            for d in REASONING:
                ev(sse_chunk(delta={"reasoning_content": d}))
                time.sleep(0.06)
            for d in CONTENT:
                ev(sse_chunk(delta={"content": d}))
                time.sleep(0.06)
            ev(sse_chunk(finish="stop",
                         timings={"predicted_per_second": e["pps"]}))
            ev(sse_chunk(usage={"prompt_tokens": 1284, "completion_tokens": 342,
                                "total_tokens": 1626}))
            ev("data: [DONE]\n\n")
        else:
            self._send(404, "application/json", "")


def serve(port):
    cls = type("H", (Handler,), {"port": port})
    ThreadingHTTPServer(("127.0.0.1", port), cls).serve_forever()


for port in ENGINES:
    threading.Thread(target=serve, args=(port,), daemon=True).start()
print("mock engines on", sorted(ENGINES), flush=True)
threading.Event().wait()