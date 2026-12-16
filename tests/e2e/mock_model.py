"""A fake OpenAI-compatible model server for end-to-end tests.

It really looks at the screenshot Swoop sends: it decodes the JPEG, finds the red
button and the yellow field by color, and streams back tool calls with their
coordinates, split into small chunks like a real model would.

Scenarios (pass with --scenario):
  click_and_type  click the red button, click the field, type, press Enter, then done
  long_wait       ask to wait 20 s (used to test Esc Esc)
  takeover        wait 1.5 s, then click the red button (the test moves the mouse meanwhile)
"""

import argparse
import base64
import io
import json
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from PIL import Image

parser = argparse.ArgumentParser()
parser.add_argument("--port", type=int, default=8765)
parser.add_argument("--scenario", default="click_and_type")
parser.add_argument("--log", default="mock_requests.jsonl")
args = parser.parse_args()


def find_color(img: Image.Image, match) -> tuple[float, float] | None:
    small = img.convert("RGB")
    w, h = small.size
    px = small.load()
    xs, ys = [], []
    for y in range(0, h, 2):
        for x in range(0, w, 2):
            if match(px[x, y]):
                xs.append(x)
                ys.append(y)
    if len(xs) < 20:
        return None
    return sum(xs) / len(xs), sum(ys) / len(ys)


def is_red(p):
    return p[0] > 200 and p[1] < 80 and p[2] < 80


def is_yellow(p):
    return p[0] > 220 and p[1] > 200 and p[2] < 90


def last_image(messages):
    for m in reversed(messages):
        content = m.get("content")
        if isinstance(content, list):
            for part in content:
                if part.get("type") == "image_url":
                    url = part["image_url"]["url"]
                    return Image.open(io.BytesIO(base64.b64decode(url.split(",", 1)[1])))
    return None


def plan(messages):
    """Return the tool calls for this turn as (name, args) pairs."""
    tool_turns = sum(1 for m in messages if m.get("role") == "assistant")
    img = last_image(messages)
    if args.scenario == "long_wait":
        if tool_turns == 0:
            return [("wait", {"seconds": 20})]
        return [("done", {"summary": "waited"})]
    if args.scenario == "takeover":
        if tool_turns == 0:
            red = find_color(img, is_red)
            return [("wait", {"seconds": 1.5}), ("click", {"x": round(red[0]), "y": round(red[1])})]
        return [("done", {"summary": "clicked after takeover"})]
    if tool_turns == 0:
        red = find_color(img, is_red)
        yellow = find_color(img, is_yellow)
        if red is None or yellow is None:
            return [("say", {"text": f"I can't find the targets (red={red}, yellow={yellow})"}), ("done", {"summary": "failed"})]
        return [
            ("click", {"x": round(red[0]), "y": round(red[1])}),
            ("click", {"x": round(yellow[0]), "y": round(yellow[1])}),
            ("type_text", {"text": "hola mundo"}),
            ("press_keys", {"keys": "enter"}),
        ]
    # Second turn: the button should have turned green.
    still_red = find_color(img, is_red)
    return [("done", {"summary": "button pressed and text entered" if still_red is None else "button still red"})]


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def do_POST(self):
        received = time.time()
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        messages = body["messages"]
        img = last_image(messages)
        calls = plan(messages)
        with open(args.log, "a") as fh:
            fh.write(json.dumps({
                "t": received,
                "model": body.get("model"),
                "messages": len(messages),
                "images": sum(1 for m in messages if isinstance(m.get("content"), list)
                              for p in m["content"] if p.get("type") == "image_url"),
                "image_size": list(img.size) if img else None,
                "tools": [t["function"]["name"] for t in body.get("tools", [])],
                "calls": calls,
            }) + "\n")

        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()

        def send(obj):
            self.wfile.write(f"data: {json.dumps(obj)}\n\n".encode())
            self.wfile.flush()

        for i, (name, a) in enumerate(calls):
            arg_text = json.dumps(a)
            # Name first, then the arguments in small pieces, with a little latency.
            send({"choices": [{"index": 0, "delta": {"tool_calls": [
                {"index": i, "id": f"call_{received:.0f}_{i}", "type": "function",
                 "function": {"name": name, "arguments": ""}}]}, "finish_reason": None}]})
            for k in range(0, len(arg_text), 7):
                time.sleep(0.01)
                send({"choices": [{"index": 0, "delta": {"tool_calls": [
                    {"index": i, "function": {"arguments": arg_text[k:k + 7]}}]}, "finish_reason": None}]})
            time.sleep(0.05)
        send({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]})
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()


ThreadingHTTPServer(("127.0.0.1", args.port), Handler).serve_forever()
