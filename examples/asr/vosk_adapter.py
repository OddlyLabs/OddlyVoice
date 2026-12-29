"""Offline Vosk SDK adapter for OddlyVoice. Stdout is reserved for Wyoming."""
import argparse
import json
import socketserver
import sys
from vosk import KaldiRecognizer, Model, SetLogLevel


def serve(reader, writer, model):
    def emit(event, **data):
        message = {"type": event, "data": data}
        writer.write(json.dumps(message, ensure_ascii=False).encode() + b"\n")
        writer.flush()

    rec = None
    while line := reader.readline(65537):
        if not line.endswith(b"\n") or len(line) > 65536:
            raise ValueError("invalid Wyoming header")
        header = json.loads(line)
        kind = header["type"]
        size = header.get("payload_length", 0)
        extra = header.get("data_length", 0)
        if not (0 <= size <= 1048576 and 0 <= extra <= 65536):
            raise ValueError("invalid Wyoming length")
        data = header.get("data") or {}
        if extra:
            data.update(json.loads(reader.read(extra)))
        pcm = reader.read(size)
        if len(pcm) != size:
            raise EOFError("short PCM payload")
        if kind == "describe":
            emit("info", asr=[{"name": "vosk", "installed": True}])
        elif kind == "audio-start":
            if (data.get("rate"), data.get("width"), data.get("channels")) != (16000, 2, 1):
                emit("error", text="Expected 16 kHz mono PCM16")
                return
            rec = KaldiRecognizer(model, 16000)
            committed = []
            preview = ""
            emit("transcript-start")
        elif kind == "audio-chunk" and rec is not None:
            if rec.AcceptWaveform(pcm):
                committed.append(json.loads(rec.Result())["text"])
                partial = ""
            else:
                partial = json.loads(rec.PartialResult())["partial"]
            text = " ".join([*committed, partial]).strip()
            if text != preview:
                emit("transcript-chunk", text=text)
                preview = text
        elif kind == "audio-stop" and rec is not None:
            committed.append(json.loads(rec.FinalResult())["text"])
            emit("transcript", text=" ".join(committed).strip())
            emit("transcript-stop")
            rec = None


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("model", help="path to an unpacked local Vosk model")
    parser.add_argument("--tcp", type=int, help="serve Wyoming on 127.0.0.1 instead of stdio")
    args = parser.parse_args()
    SetLogLevel(-1)
    sdk = Model(args.model)
    if args.tcp is None:
        serve(sys.stdin.buffer, sys.stdout.buffer, sdk)
    else:
        class Handler(socketserver.StreamRequestHandler):
            disable_nagle_algorithm = True
            def handle(self):
                serve(self.rfile, self.wfile, sdk)

        with socketserver.ThreadingTCPServer(("127.0.0.1", args.tcp), Handler) as server:
            print(server.server_address[1], flush=True)
            server.serve_forever()
